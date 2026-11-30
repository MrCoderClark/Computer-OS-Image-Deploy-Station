//! Create + delete VMs via Msvm_VirtualSystemManagementService's
//! DefineSystem / DestroySystem methods.
//!
//! This is the hardest WMI call in Hyper-V. DefineSystem takes a CIM-XML
//! string representing a Msvm_VirtualSystemSettingData instance; we build
//! that in `wmi_raw.rs` via SpawnInstance + Put + GetObjectText, then hand
//! the resulting string to wmi-rs's method machinery.
//!
//! This first chunk is intentionally minimal: it creates a bare Gen2 VM with
//! Hyper-V's default resource allocation (512 MB RAM, 1 vCPU, no disks, no
//! NIC). Memory/CPU customization, VHDX attach, DVD attach, NIC attach, and
//! firmware config layer onto this base in later chunks.

use std::collections::HashMap;
use std::time::Duration;

use serde::Deserialize;
use tracing::{debug, info};
use wmi::Variant;

use crate::conn::HyperV;
use crate::job::{wait_for_job, RC_COMPLETED_NO_ERROR, RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED};
use crate::types::{Error, Result, VmSpec};
use crate::vm::VmInfo;
use crate::wmi_raw::build_cim_xml_instance;

/// Hyper-V subtype string for Gen2 VMs (UEFI, no legacy BIOS). The only
/// generation DeployStation supports.
const SUBTYPE_GEN2: &str = "Microsoft:Hyper-V:SubType:2";

/// Row shape for the Msvm_VirtualSystemManagementService singleton query.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_VirtualSystemManagementService {
    #[serde(rename = "__Path")]
    __Path: Option<String>,
}

impl HyperV {
    /// Create a new, blank Gen2 VM with the given name. Memory, vCPU, disks,
    /// and NIC default to whatever Hyper-V hands out (currently 512 MB RAM,
    /// 1 vCPU, no devices); later calls customize.
    pub fn create_vm(&self, spec: &VmSpec) -> Result<VmInfo> {
        // 1. Resolve the management service's __Path (singleton on the host).
        let svc_path = self.get_mgmt_service_path()?;

        // 2. Ensure the on-disk storage directory exists. Hyper-V refuses
        //    DefineSystem if the VM's ConfigurationDataRoot points to a
        //    directory that doesn't exist AND can't be created by the
        //    vmms service account. Creating it ourselves (with the current
        //    elevated identity) sidesteps both problems.
        let storage_dir_str = spec.storage_dir.to_string_lossy().to_string();
        std::fs::create_dir_all(&spec.storage_dir).map_err(|e| {
            Error::Other(format!(
                "create_vm: could not create storage_dir {storage_dir_str}: {e}"
            ))
        })?;

        // 3. Build the Msvm_VirtualSystemSettingData instance as CIM-XML
        //    (DSP0201). MOF -- which is what IWbemClassObject.GetObjectText
        //    produces -- is a different format and DefineSystem rejects it
        //    with "Invalid Parameter". See build_cim_xml_instance for the
        //    reasoning + schema.
        //
        //    Gen2 fields: ElementName + VirtualSystemSubType + path roots.
        //    Hyper-V fills defaults for memory/CPU/firmware.
        let vssd_text = build_cim_xml_instance(
            "Msvm_VirtualSystemSettingData",
            &[
                ("ElementName", "string", &spec.name),
                ("VirtualSystemSubType", "string", SUBTYPE_GEN2),
                ("ConfigurationDataRoot", "string", &storage_dir_str),
                ("SnapshotDataRoot", "string", &storage_dir_str),
            ],
        );
        debug!("create_vm: SystemSettings CIM-XML:\n{vssd_text}");

        info!(
            "create_vm: DefineSystem({}) via {}",
            spec.name, svc_path
        );

        // 3. Call DefineSystem via wmi-rs's native wrapper, which handles the
        //    method-input SpawnInstance + Put dance internally. We pass only
        //    SystemSettings; ResourceSettings and ReferenceConfiguration are
        //    omitted, so Hyper-V uses its defaults.
        let mut in_params: HashMap<String, Variant> = HashMap::new();
        in_params.insert("SystemSettings".to_string(), Variant::String(vssd_text));

        let out_obj = self
            .wmi
            .exec_method_native_wrapper(
                "Msvm_VirtualSystemManagementService",
                &svc_path,
                "DefineSystem",
                in_params,
            )
            .map_err(Error::Wmi)?
            .ok_or_else(|| Error::Other("DefineSystem returned no out object".into()))?;

        // 4. Parse ReturnValue + Job (for async path) from the out object.
        handle_method_return(&out_obj, "create_vm", &self.wmi)?;

        // 5. Look up the created VM by name to return a populated VmInfo.
        //    DefineSystem's out params include ResultingSystem (REF path),
        //    but find_vm_by_name is a cheaper, cleaner way to get the
        //    GUID + state since we already have the name.
        self.find_vm_by_name(&spec.name)?.ok_or_else(|| {
            Error::Other(format!(
                "create_vm: '{}' not found after DefineSystem succeeded",
                spec.name
            ))
        })
    }

    /// Delete a VM by name. VHDX files on disk are NOT touched -- caller
    /// cleans those up separately so a mis-click doesn't nuke disks.
    pub fn delete_vm(&self, vm_name: &str) -> Result<()> {
        let svc_path = self.get_mgmt_service_path()?;
        let vm_path = self.get_instance_path(vm_name)?;

        info!("delete_vm: DestroySystem({vm_name}) path={vm_path}");

        // AffectedSystem is a CIM REF param. Hyper-V's method marshaler
        // accepts the __Path string and converts it internally -- so we pass
        // Variant::String. If this surfaces a type-mismatch error later we'll
        // drop to raw ExecMethod with a proper IUnknown.
        let mut in_params: HashMap<String, Variant> = HashMap::new();
        in_params.insert("AffectedSystem".to_string(), Variant::String(vm_path));

        let out_obj = self
            .wmi
            .exec_method_native_wrapper(
                "Msvm_VirtualSystemManagementService",
                &svc_path,
                "DestroySystem",
                in_params,
            )
            .map_err(Error::Wmi)?
            .ok_or_else(|| Error::Other("DestroySystem returned no out object".into()))?;

        handle_method_return(&out_obj, "delete_vm", &self.wmi)
    }

    fn get_mgmt_service_path(&self) -> Result<String> {
        let rows: Vec<Msvm_VirtualSystemManagementService> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_VirtualSystemManagementService")
            .map_err(Error::Wmi)?;

        rows.into_iter()
            .next()
            .and_then(|r| r.__Path)
            .ok_or_else(|| {
                Error::Other(
                    "Msvm_VirtualSystemManagementService not found -- Hyper-V service not running?"
                        .into(),
                )
            })
    }
}

/// Shared return-value handler for DefineSystem / DestroySystem / any other
/// Msvm_VirtualSystemManagementService method whose out params are
/// `ReturnValue: uint32` + `Job: Msvm_ConcreteJob REF`.
fn handle_method_return(
    out_obj: &wmi::result_enumerator::IWbemClassWrapper,
    op: &str,
    wmi: &wmi::WMIConnection,
) -> Result<()> {
    let return_value = match out_obj.get_property("ReturnValue").map_err(Error::Wmi)? {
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
            let job_path = match out_obj.get_property("Job").map_err(Error::Wmi)? {
                Variant::String(s) => s,
                other => {
                    return Err(Error::Other(format!(
                        "{op}: method returned 4096 but Job out-param isn't a string: {other:?}"
                    )))
                }
            };
            wait_for_job(wmi, &job_path, op, Duration::from_secs(120))
        }
        other => Err(Error::Other(format!(
            "{op}: method returned {other}"
        ))),
    }
}
