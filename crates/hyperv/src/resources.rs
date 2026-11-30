//! Memory and virtual-processor customization via ModifyResourceSettings.
//!
//! Every Gen2 VM is created with a default Msvm_MemorySettingData row and a
//! default Msvm_ProcessorSettingData row, both identified by an InstanceID
//! that begins with "microsoft:{vm-guid}\\". We locate the row, flip
//! VirtualQuantity (and Reservation/Limit for memory, to keep the UI
//! consistent whether Dynamic Memory is on or off), re-serialize to CIM-XML
//! and send it through Msvm_VirtualSystemManagementService.ModifyResourceSettings.
//! No Add -- the rows already exist.

use std::time::Duration;

use serde::Deserialize;
use tracing::info;
use wmi::Variant;

use crate::conn::HyperV;
use crate::job::{wait_for_job, RC_COMPLETED_NO_ERROR, RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED};
use crate::types::{Error, Result};
use crate::wmi_raw::{
    exec_method_with_string_array_param, get_object, object_to_cim_xml, put_bool, put_u64,
};

#[derive(Deserialize, Debug)]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_MemorySettingData {
    __Path: Option<String>,
    #[serde(rename = "InstanceID")]
    instance_id: Option<String>,
}

#[derive(Deserialize, Debug)]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_ProcessorSettingData {
    __Path: Option<String>,
    #[serde(rename = "InstanceID")]
    instance_id: Option<String>,
}

impl HyperV {
    /// Set memory assignment (in MB) on an existing VM. VM must be off.
    /// Also pins Reservation and Limit to the same value, which is the right
    /// shape when Dynamic Memory is disabled (DeployStation's default).
    pub fn set_memory_mb(&self, vm_name: &str, mb: u64) -> Result<()> {
        if mb < 32 {
            return Err(Error::Other(format!(
                "set_memory_mb: {mb} MB is below Hyper-V's 32 MB floor"
            )));
        }
        let vm = self
            .find_vm_by_name(vm_name)?
            .ok_or_else(|| Error::VmNotFound(vm_name.to_string()))?;

        let path = self.find_memory_rasd_path(&vm.id)?;
        info!("set_memory_mb: {vm_name} -> {mb} MB (RASD {path})");

        let obj = get_object(&self.wmi, &path)?;
        put_bool(&obj, "DynamicMemoryEnabled", false)?;
        put_u64(&obj, "VirtualQuantity", mb)?;
        put_u64(&obj, "Reservation", mb)?;
        put_u64(&obj, "Limit", mb)?;

        let xml = object_to_cim_xml(&obj)?;
        self.modify_resource_settings(&[&xml], "set_memory_mb")
    }

    /// Set virtual-processor count on an existing VM. VM must be off.
    pub fn set_vcpu_count(&self, vm_name: &str, count: u64) -> Result<()> {
        if count == 0 {
            return Err(Error::Other("set_vcpu_count: count must be >= 1".into()));
        }
        let vm = self
            .find_vm_by_name(vm_name)?
            .ok_or_else(|| Error::VmNotFound(vm_name.to_string()))?;

        let path = self.find_processor_rasd_path(&vm.id)?;
        info!("set_vcpu_count: {vm_name} -> {count} (RASD {path})");

        let obj = get_object(&self.wmi, &path)?;
        put_u64(&obj, "VirtualQuantity", count)?;

        let xml = object_to_cim_xml(&obj)?;
        self.modify_resource_settings(&[&xml], "set_vcpu_count")
    }

    // --- internals ---

    fn find_memory_rasd_path(&self, vm_guid: &str) -> Result<String> {
        let rows: Vec<Msvm_MemorySettingData> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_MemorySettingData")
            .map_err(Error::Wmi)?;
        find_vm_rasd(
            rows.into_iter().map(|r| (r.instance_id, r.__Path)),
            vm_guid,
            "memory",
        )
    }

    fn find_processor_rasd_path(&self, vm_guid: &str) -> Result<String> {
        let rows: Vec<Msvm_ProcessorSettingData> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_ProcessorSettingData")
            .map_err(Error::Wmi)?;
        find_vm_rasd(
            rows.into_iter().map(|r| (r.instance_id, r.__Path)),
            vm_guid,
            "processor",
        )
    }

    /// Msvm_VirtualSystemManagementService.ModifyResourceSettings takes
    /// ResourceSettings as string[] (CIM-XML embedded instances), same shape
    /// as AddResourceSettings. Returns ResultingResourceSettings REF[] +
    /// Job + ReturnValue. We don't need the REFs (the row keeps its path),
    /// just the return/job pair.
    pub(crate) fn modify_resource_settings(
        &self,
        resource_xml_strings: &[&str],
        op: &str,
    ) -> Result<()> {
        let svc_path = self.vsms_path()?;

        let out = exec_method_with_string_array_param(
            &self.wmi,
            "Msvm_VirtualSystemManagementService",
            &svc_path,
            "ModifyResourceSettings",
            &[],
            ("ResourceSettings", resource_xml_strings),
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
                "{op}: ModifyResourceSettings returned {other}"
            ))),
        }
    }
}

fn find_vm_rasd(
    it: impl IntoIterator<Item = (Option<String>, Option<String>)>,
    vm_guid: &str,
    kind: &str,
) -> Result<String> {
    let prefix = format!("microsoft:{}\\", vm_guid.to_lowercase());
    it.into_iter()
        .find(|(id, _)| {
            id.as_deref()
                .map(|s| s.to_lowercase().starts_with(&prefix))
                .unwrap_or(false)
        })
        .and_then(|(_, p)| p)
        .ok_or_else(|| Error::Other(format!("No {kind} RASD found for VM {vm_guid}")))
}
