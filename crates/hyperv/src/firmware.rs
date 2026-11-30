//! Firmware configuration on Gen2 VMs: Secure Boot on/off.
//!
//! Secure Boot is a property of the VM's realized Msvm_VirtualSystemSettingData
//! instance (not a separate resource), so toggling it goes through
//! Msvm_VirtualSystemManagementService.ModifySystemSettings -- not
//! ModifyResourceSettings. Pattern:
//!   1. Fetch the VSSD as an IWbemClassObject by its __Path.
//!   2. Put SecureBootEnabled = <bool>.
//!   3. Serialize with WMI's native CIM-XML encoder (object_to_cim_xml).
//!   4. Call ModifySystemSettings with the resulting string.
//!
//! WinPE (our only guest OS at apply-time) is unsigned media, so this toggles
//! OFF on every DeployStation-provisioned VM before Start-VM.

use std::collections::HashMap;
use std::time::Duration;

use tracing::{debug, info};
use wmi::Variant;

use crate::conn::HyperV;
use crate::job::{wait_for_job, RC_COMPLETED_NO_ERROR, RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED};
use crate::types::{Error, Result};
use crate::wmi_raw::{get_object, object_to_cim_xml, put_bool};

impl HyperV {
    /// Enable or disable Secure Boot on a Gen2 VM. VM must be off.
    pub fn set_secure_boot(&self, vm_name: &str, enabled: bool) -> Result<()> {
        let vm = self
            .find_vm_by_name(vm_name)?
            .ok_or_else(|| Error::VmNotFound(vm_name.to_string()))?;
        let vssd_path = self.get_vm_vssd_path(&vm.id)?;
        info!("set_secure_boot: {vm_name} enabled={enabled} VSSD={vssd_path}");

        // Fetch the existing VSSD, flip the bit, re-serialize. Sending the
        // full modified VSSD back (not a fragment) matches what PowerShell's
        // Set-VMFirmware does internally.
        let vssd = get_object(&self.wmi, &vssd_path)?;
        put_bool(&vssd, "SecureBootEnabled", enabled)?;
        let xml = object_to_cim_xml(&vssd)?;
        debug!("set_secure_boot: ModifySystemSettings CIM-XML:\n{xml}");

        self.modify_system_settings(&xml, "set_secure_boot")
    }

    /// Call Msvm_VirtualSystemManagementService.ModifySystemSettings with a
    /// single CIM-XML string. Wraps the method-return + CIM_Job polling the
    /// same way add_resource_settings does.
    fn modify_system_settings(&self, system_settings_xml: &str, op: &str) -> Result<()> {
        let svc_path = self.vsms_path()?;

        // ModifySystemSettings takes only `SystemSettings: string`, so we can
        // use wmi-rs's own exec_method_native_wrapper -- no string[] involved.
        let mut params: HashMap<String, Variant> = HashMap::new();
        params.insert(
            "SystemSettings".to_string(),
            Variant::String(system_settings_xml.to_string()),
        );
        let out = self
            .wmi
            .exec_method_native_wrapper(
                "Msvm_VirtualSystemManagementService",
                &svc_path,
                "ModifySystemSettings",
                params,
            )
            .map_err(Error::Wmi)?
            .ok_or_else(|| Error::Other(format!("{op}: ModifySystemSettings returned no out object")))?;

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
                "{op}: ModifySystemSettings returned {other}"
            ))),
        }
    }
}
