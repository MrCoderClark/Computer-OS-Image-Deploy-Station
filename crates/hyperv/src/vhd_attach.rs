//! Attach a VHDX to a VM via Msvm_VirtualSystemManagementService.AddResourceSettings.
//!
//! Hyper-V models a VHDX-on-SCSI as a three-level resource tree:
//!
//!     SCSI Controller (Msvm_ResourceAllocationSettingData)
//!       └── Disk Drive (Msvm_ResourceAllocationSettingData)
//!             └── VHDX   (Msvm_StorageAllocationSettingData)
//!
//! Each layer is built the way Microsoft's samples and the Hyper-V cmdlets do
//! it: fetch the host's default settings object for the ResourceSubType
//! (Msvm_AllocationCapabilities -> Msvm_SettingsDefineCapabilities with
//! ValueRole=0), set the few fields that differ (Parent, AddressOnParent,
//! HostResource), serialize with WMI's own CIM-XML encoder, and pass the text
//! to AddResourceSettings. Each call returns REF[] paths to the created
//! resources; the new path becomes the next layer's Parent.

use std::time::Duration;

use serde::Deserialize;
use tracing::{debug, info};
use windows::Win32::System::Wmi::IWbemClassObject;
use wmi::Variant;

use crate::conn::HyperV;
use crate::job::{wait_for_job, RC_COMPLETED_NO_ERROR, RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED};
use crate::types::{Error, Result};
use crate::wmi_raw::{
    exec_method_with_string_array_param, get_object, object_to_cim_xml, put_string,
    put_string_array,
};

// Hyper-V ResourceSubType strings. Stable across versions.
const SUBTYPE_SCSI_CONTROLLER: &str = "Microsoft:Hyper-V:Synthetic SCSI Controller";
const SUBTYPE_DISK_DRIVE: &str = "Microsoft:Hyper-V:Synthetic Disk Drive";
const SUBTYPE_VIRTUAL_HARD_DISK: &str = "Microsoft:Hyper-V:Virtual Hard Disk";

// Msvm_SettingsDefineCapabilities.ValueRole: 0 = Default.
const VALUE_ROLE_DEFAULT: u16 = 0;

#[derive(Deserialize, Debug)]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_VirtualSystemSettingData {
    __Path: Option<String>,
    #[serde(rename = "VirtualSystemIdentifier")]
    virtual_system_identifier: Option<String>,
    #[serde(rename = "VirtualSystemType")]
    virtual_system_type: Option<String>,
}

#[derive(Deserialize, Debug)]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_ResourceAllocationSettingData {
    __Path: Option<String>,
    #[serde(rename = "InstanceID")]
    instance_id: Option<String>,
    #[serde(rename = "ResourceSubType")]
    resource_sub_type: Option<String>,
}

#[derive(Deserialize, Debug)]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_AllocationCapabilities {
    __Path: Option<String>,
}

#[derive(Deserialize, Debug)]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_SettingsDefineCapabilities {
    #[serde(rename = "ValueRole")]
    value_role: Option<u16>,
    #[serde(rename = "PartComponent")]
    part_component: Option<String>,
}

impl HyperV {
    /// Attach an existing VHDX file to a VM. VM must be off (Hyper-V refuses
    /// resource changes on a running VM through AddResourceSettings).
    pub fn attach_vhdx(&self, vm_name: &str, vhdx_path: &std::path::Path) -> Result<()> {
        let vm = self
            .find_vm_by_name(vm_name)?
            .ok_or_else(|| Error::VmNotFound(vm_name.to_string()))?;

        let vssd_path = self.get_vm_vssd_path(&vm.id)?;
        info!("attach_vhdx: VM '{vm_name}' VSSD={vssd_path}");

        let scsi_path = match self.find_scsi_controller(&vm.id)? {
            Some(p) => {
                info!("attach_vhdx: using existing SCSI controller {p}");
                p
            }
            None => {
                info!("attach_vhdx: no SCSI controller; adding one");
                self.add_scsi_controller(&vssd_path)?
            }
        };

        let drive = self.default_resource_settings(SUBTYPE_DISK_DRIVE)?;
        put_string(&drive, "Parent", &scsi_path)?;
        put_string(&drive, "AddressOnParent", "0")?;
        let drive_path = self.add_single_resource(&vssd_path, &drive, "disk drive")?;
        info!("attach_vhdx: added disk drive {drive_path}");

        let vhdx_str = vhdx_path.to_string_lossy().to_string();
        let vhd = self.default_resource_settings(SUBTYPE_VIRTUAL_HARD_DISK)?;
        put_string(&vhd, "Parent", &drive_path)?;
        put_string_array(&vhd, "HostResource", &[vhdx_str.as_str()])?;
        let vhd_path = self.add_single_resource(&vssd_path, &vhd, "VHDX")?;
        info!("attach_vhdx: attached VHDX {vhd_path}");

        Ok(())
    }

    // --- internals ---

    pub(crate) fn get_vm_vssd_path(&self, vm_guid: &str) -> Result<String> {
        // VirtualSystemType="Microsoft:Hyper-V:System:Realized" filters out
        // snapshot settings.
        let rows: Vec<Msvm_VirtualSystemSettingData> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_VirtualSystemSettingData")
            .map_err(Error::Wmi)?;

        rows.into_iter()
            .find(|r| {
                r.virtual_system_identifier.as_deref() == Some(vm_guid)
                    && r.virtual_system_type.as_deref()
                        == Some("Microsoft:Hyper-V:System:Realized")
            })
            .and_then(|r| r.__Path)
            .ok_or_else(|| Error::Other(format!("No realized VSSD found for VM {vm_guid}")))
    }

    pub(crate) fn find_scsi_controller(&self, vm_guid: &str) -> Result<Option<String>> {
        let rows: Vec<Msvm_ResourceAllocationSettingData> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_ResourceAllocationSettingData")
            .map_err(Error::Wmi)?;

        let prefix = format!("microsoft:{}\\", vm_guid.to_lowercase());
        let vm_rows: Vec<&Msvm_ResourceAllocationSettingData> = rows
            .iter()
            .filter(|r| {
                r.instance_id
                    .as_deref()
                    .map(|s| s.to_lowercase().starts_with(&prefix))
                    .unwrap_or(false)
            })
            .collect();
        debug!("find_scsi_controller: {} RASDs on VM {vm_guid}", vm_rows.len());
        for r in &vm_rows {
            debug!("  InstanceID={:?} ResourceSubType={:?}", r.instance_id, r.resource_sub_type);
        }

        Ok(vm_rows
            .into_iter()
            .find(|r| r.resource_sub_type.as_deref() == Some(SUBTYPE_SCSI_CONTROLLER))
            .and_then(|r| r.__Path.clone()))
    }

    pub(crate) fn add_scsi_controller(&self, vssd_path: &str) -> Result<String> {
        let ctrl = self.default_resource_settings(SUBTYPE_SCSI_CONTROLLER)?;
        self.add_single_resource(vssd_path, &ctrl, "SCSI controller")
    }

    /// Fetch the host's default settings object for a ResourceSubType. The
    /// returned object is a local copy; callers may Put on it freely.
    pub(crate) fn default_resource_settings(&self, subtype: &str) -> Result<IWbemClassObject> {
        let caps: Vec<Msvm_AllocationCapabilities> = self
            .wmi
            .raw_query(format!(
                "SELECT * FROM Msvm_AllocationCapabilities WHERE ResourceSubType = '{subtype}'"
            ))
            .map_err(Error::Wmi)?;
        let caps_path = caps
            .into_iter()
            .find_map(|c| c.__Path)
            .ok_or_else(|| Error::Other(format!("No Msvm_AllocationCapabilities for {subtype}")))?;

        let defines: Vec<Msvm_SettingsDefineCapabilities> = self
            .wmi
            .raw_query(format!(
                "REFERENCES OF {{{caps_path}}} WHERE ResultClass = Msvm_SettingsDefineCapabilities"
            ))
            .map_err(Error::Wmi)?;
        let default_path = defines
            .into_iter()
            .find(|d| d.value_role == Some(VALUE_ROLE_DEFAULT))
            .and_then(|d| d.part_component)
            .ok_or_else(|| Error::Other(format!("No default settings object for {subtype}")))?;
        debug!("default_resource_settings({subtype}): {default_path}");

        get_object(&self.wmi, &default_path)
    }

    /// Serialize one settings object to CIM-XML, add it to the VM, and return
    /// the path of the created resource.
    pub(crate) fn add_single_resource(
        &self,
        vssd_path: &str,
        settings: &IWbemClassObject,
        label: &str,
    ) -> Result<String> {
        let xml = object_to_cim_xml(settings)?;
        debug!("add {label}: CIM-XML:\n{xml}");
        self.add_resource_settings(vssd_path, &[&xml])?
            .into_iter()
            .next()
            .ok_or_else(|| Error::Other(format!("AddResourceSettings({label}) returned no REF")))
    }

    /// Invoke AddResourceSettings with a list of CIM-XML instance strings.
    /// Returns the __Path of each newly-created resource (one-to-one with
    /// the input array).
    fn add_resource_settings(
        &self,
        vssd_path: &str,
        resource_xml_strings: &[&str],
    ) -> Result<Vec<String>> {
        let svc_path = self.vsms_path()?;

        let out = exec_method_with_string_array_param(
            &self.wmi,
            "Msvm_VirtualSystemManagementService",
            &svc_path,
            "AddResourceSettings",
            &[("AffectedConfiguration", vssd_path)],
            ("ResourceSettings", resource_xml_strings),
        )?;

        let return_value = match out.get_property("ReturnValue").map_err(Error::Wmi)? {
            Variant::UI4(n) => n,
            Variant::I4(n) => n as u32,
            other => {
                return Err(Error::Other(format!(
                    "AddResourceSettings: unexpected ReturnValue variant: {other:?}"
                )))
            }
        };

        match return_value {
            RC_COMPLETED_NO_ERROR => {}
            RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED => {
                let job_path = match out.get_property("Job").map_err(Error::Wmi)? {
                    Variant::String(s) => s,
                    other => {
                        return Err(Error::Other(format!(
                            "AddResourceSettings: method returned 4096 but Job out-param isn't a string: {other:?}"
                        )))
                    }
                };
                wait_for_job(&self.wmi, &job_path, "add_resource_settings", Duration::from_secs(60))?;
            }
            other => {
                return Err(Error::Other(format!(
                    "AddResourceSettings: method returned {other}"
                )))
            }
        }

        let refs = match out.get_property("ResultingResourceSettings").map_err(Error::Wmi)? {
            Variant::Array(vec) => vec,
            Variant::Null | Variant::Empty => Vec::new(),
            other => {
                return Err(Error::Other(format!(
                    "AddResourceSettings: ResultingResourceSettings isn't an array: {other:?}"
                )))
            }
        };

        Ok(refs
            .into_iter()
            .filter_map(|v| match v {
                Variant::String(s) => Some(s),
                _ => None,
            })
            .collect())
    }

    pub(crate) fn vsms_path(&self) -> Result<String> {
        #[derive(Deserialize)]
        #[allow(non_camel_case_types, non_snake_case)]
        struct Msvm_VirtualSystemManagementService {
            __Path: Option<String>,
        }
        let rows: Vec<Msvm_VirtualSystemManagementService> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_VirtualSystemManagementService")
            .map_err(Error::Wmi)?;
        rows.into_iter()
            .next()
            .and_then(|r| r.__Path)
            .ok_or_else(|| Error::Other("Msvm_VirtualSystemManagementService not found".into()))
    }
}
