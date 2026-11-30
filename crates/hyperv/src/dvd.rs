//! DVD drive attach + ISO eject on Gen2 VMs.
//!
//! Gen2 has no IDE, so DVDs live on the synthetic SCSI controller:
//!
//!     SCSI Controller
//!       └── DVD Drive                     (Msvm_ResourceAllocationSettingData)
//!             └── Virtual CD/DVD Disk     (Msvm_StorageAllocationSettingData, optional)
//!
//! Attach is two AddResourceSettings calls, same pipeline as attach_vhdx but
//! with the DVD subtypes. Eject is RemoveResourceSettings on the virtual
//! CD/DVD disk SASD(s): the drive hardware stays attached (so the VM's boot
//! entries aren't invalidated), the backing ISO goes away. This matches
//! what Set-VMDvdDrive -Path $null does internally, which is "delete the
//! media row" not "clear its HostResource" (ModifyResourceSettings rejects
//! the latter with 32773).
//!
//! Boot-order flow (built elsewhere): attach WinPE ISO + a VHDX at build
//! time, set boot entries DVD-then-HD, start VM, let the agent apply the
//! image, then eject the ISO so the next reboot comes up on the VHDX into
//! OOBE.

use std::time::Duration;

use serde::Deserialize;
use tracing::{debug, info};
use wmi::Variant;

use crate::conn::HyperV;
use crate::job::{wait_for_job, RC_COMPLETED_NO_ERROR, RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED};
use crate::types::{Error, Result};
use crate::wmi_raw::{exec_method_with_string_array_param, put_string, put_string_array};

const SUBTYPE_DVD_DRIVE: &str = "Microsoft:Hyper-V:Synthetic DVD Drive";
const SUBTYPE_VIRTUAL_CDDVD_DISK: &str = "Microsoft:Hyper-V:Virtual CD/DVD Disk";

// Hyper-V synthetic SCSI supports 64 addresses (0..=63) per controller.
const SCSI_MAX_ADDRESS: u32 = 64;

#[derive(Deserialize, Debug)]
#[allow(non_camel_case_types, non_snake_case)]
struct DvdChild {
    __Path: Option<String>,
    #[serde(rename = "InstanceID")]
    instance_id: Option<String>,
    #[serde(rename = "ResourceSubType")]
    resource_sub_type: Option<String>,
    #[serde(rename = "AddressOnParent")]
    address_on_parent: Option<String>,
}

impl HyperV {
    /// Attach an ISO file to the VM. Adds a new DVD drive on the SCSI
    /// controller (creating one if the VM has none) and then attaches the
    /// ISO. VM must be off.
    pub fn attach_iso(&self, vm_name: &str, iso_path: &std::path::Path) -> Result<()> {
        let vm = self
            .find_vm_by_name(vm_name)?
            .ok_or_else(|| Error::VmNotFound(vm_name.to_string()))?;
        let vssd_path = self.get_vm_vssd_path(&vm.id)?;
        info!(
            "attach_iso: VM '{vm_name}' ISO={} VSSD={vssd_path}",
            iso_path.display()
        );

        let scsi_path = match self.find_scsi_controller(&vm.id)? {
            Some(p) => p,
            None => {
                info!("attach_iso: no SCSI controller; adding one");
                self.add_scsi_controller(&vssd_path)?
            }
        };
        let addr = self.next_scsi_address(&scsi_path)?;

        let drive = self.default_resource_settings(SUBTYPE_DVD_DRIVE)?;
        put_string(&drive, "Parent", &scsi_path)?;
        put_string(&drive, "AddressOnParent", &addr.to_string())?;
        let drive_path = self.add_single_resource(&vssd_path, &drive, "DVD drive")?;
        info!("attach_iso: added DVD drive at slot {addr} -> {drive_path}");

        let iso_str = iso_path.to_string_lossy().to_string();
        let iso = self.default_resource_settings(SUBTYPE_VIRTUAL_CDDVD_DISK)?;
        put_string(&iso, "Parent", &drive_path)?;
        put_string_array(&iso, "HostResource", &[iso_str.as_str()])?;
        let iso_rasd_path = self.add_single_resource(&vssd_path, &iso, "ISO")?;
        info!("attach_iso: attached ISO {iso_str} -> {iso_rasd_path}");

        Ok(())
    }

    /// Remove every virtual CD/DVD disk SASD attached to this VM, leaving
    /// the DVD drive hardware in place. Idempotent: silently no-ops if
    /// nothing is mounted.
    pub fn eject_iso(&self, vm_name: &str) -> Result<()> {
        let vm = self
            .find_vm_by_name(vm_name)?
            .ok_or_else(|| Error::VmNotFound(vm_name.to_string()))?;
        info!("eject_iso: VM '{vm_name}'");

        let rows: Vec<DvdChild> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_StorageAllocationSettingData")
            .map_err(Error::Wmi)?;
        let prefix = format!("microsoft:{}\\", vm.id.to_lowercase());
        let paths: Vec<String> = rows
            .iter()
            .filter(|r| {
                r.resource_sub_type.as_deref() == Some(SUBTYPE_VIRTUAL_CDDVD_DISK)
                    && r.instance_id
                        .as_deref()
                        .map(|s| s.to_lowercase().starts_with(&prefix))
                        .unwrap_or(false)
            })
            .filter_map(|r| r.__Path.clone())
            .collect();

        if paths.is_empty() {
            info!("eject_iso: nothing mounted");
            return Ok(());
        }
        info!("eject_iso: removing {} ISO SASD(s)", paths.len());

        let path_refs: Vec<&str> = paths.iter().map(|s| s.as_str()).collect();
        self.remove_resource_settings(&path_refs, "eject_iso")
    }

    /// Call Msvm_VirtualSystemManagementService.RemoveResourceSettings with
    /// a list of RASD/SASD paths. The method parameter is declared
    /// `CIM_ResourceAllocationSettingData REF[]`, which over DCOM takes the
    /// same VT_ARRAY|VT_BSTR SAFEARRAY shape as AddResourceSettings's
    /// string[] -- WMI accepts object paths as BSTRs for REF parameters.
    fn remove_resource_settings(&self, resource_paths: &[&str], op: &str) -> Result<()> {
        let svc_path = self.vsms_path()?;

        let out = exec_method_with_string_array_param(
            &self.wmi,
            "Msvm_VirtualSystemManagementService",
            &svc_path,
            "RemoveResourceSettings",
            &[],
            ("ResourceSettings", resource_paths),
        )?;

        let return_value = match out.get_property("ReturnValue").map_err(Error::Wmi)? {
            Variant::UI4(n) => n,
            Variant::I4(n) => n as u32,
            other => {
                return Err(Error::Other(format!(
                    "{op}: unexpected ReturnValue variant: {other:?}"
                )))
            }
        };

        match return_value {
            RC_COMPLETED_NO_ERROR => {
                info!("{op}: completed synchronously");
                Ok(())
            }
            RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED => {
                let job_path = match out.get_property("Job").map_err(Error::Wmi)? {
                    Variant::String(s) => s,
                    other => {
                        return Err(Error::Other(format!(
                            "{op}: method returned 4096 but Job out-param isn't a string: {other:?}"
                        )))
                    }
                };
                wait_for_job(&self.wmi, &job_path, op, Duration::from_secs(60))
            }
            other => Err(Error::Other(format!(
                "{op}: RemoveResourceSettings returned {other}"
            ))),
        }
    }

    /// Lowest free AddressOnParent under `scsi_path`. SCSI controllers
    /// accept 0..=63, and Hyper-V Manager assigns the lowest unused slot
    /// when a user adds a device; matching that keeps the layout
    /// predictable.
    ///
    /// Children are identified by InstanceID prefix rather than by the
    /// `Parent` REF: WMI's REF formatting (doubled backslashes, computer-name
    /// casing) diverges from the __Path we got from `find_scsi_controller`,
    /// so direct string comparison misses the children. InstanceIDs follow a
    /// strict `Microsoft:<VM>\<SCSI>\<slot>\...` scheme, which is exactly
    /// what we need.
    fn next_scsi_address(&self, scsi_path: &str) -> Result<u32> {
        let rows: Vec<DvdChild> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_ResourceAllocationSettingData")
            .map_err(Error::Wmi)?;

        let scsi_path_lower = scsi_path.to_lowercase();
        let scsi_instance_id = rows
            .iter()
            .find(|r| {
                r.__Path
                    .as_deref()
                    .map(|p| p.to_lowercase() == scsi_path_lower)
                    .unwrap_or(false)
            })
            .and_then(|r| r.instance_id.clone())
            .ok_or_else(|| {
                Error::Other(format!("SCSI controller RASD not found for path {scsi_path}"))
            })?;
        let prefix_lower = format!("{}\\", scsi_instance_id.to_lowercase());

        let mut used: std::collections::HashSet<u32> = std::collections::HashSet::new();
        for r in &rows {
            let id = match r.instance_id.as_deref() {
                Some(s) => s,
                None => continue,
            };
            if !id.to_lowercase().starts_with(&prefix_lower) {
                continue;
            }
            // Children with no explicit AddressOnParent occupy slot 0 by
            // Hyper-V default; treat missing/unparsable the same as 0 so we
            // never hand out a colliding slot.
            let addr = r
                .address_on_parent
                .as_deref()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(0);
            used.insert(addr);
        }
        debug!(
            "next_scsi_address: SCSI {scsi_instance_id} has {} children, slots used: {:?}",
            used.len(),
            used
        );

        (0..SCSI_MAX_ADDRESS)
            .find(|a| !used.contains(a))
            .ok_or_else(|| Error::Other("SCSI controller is full (64 slots used)".into()))
    }
}
