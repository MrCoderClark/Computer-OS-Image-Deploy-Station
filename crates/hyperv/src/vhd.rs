//! Create virtual hard disks via Msvm_ImageManagementService.CreateVirtualHardDisk.
//!
//! The input is a CIM-XML embedded instance of Msvm_VirtualHardDiskSettingData.
//! Hyper-V's image service kicks off an async CIM_ConcreteJob -- the same
//! pattern we've already wired up for DefineSystem.
//!
//! DeployStation only produces VHDX (format=3). VHD (format=2) is a legacy
//! format with a 2 TB cap and no dynamic expansion -- pointless for modern
//! Windows images that routinely exceed that.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use tracing::{debug, info};
use wmi::Variant;

use crate::conn::HyperV;
use crate::job::{wait_for_job, RC_COMPLETED_NO_ERROR, RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED};
use crate::types::{Error, Result};
use crate::wmi_raw::build_cim_xml_instance;

/// Msvm_VirtualHardDiskSettingData.Type values. Phase 25a-part2 supports
/// Fixed + Dynamic; Differencing comes with checkpoint work if we ever need
/// it (we probably won't -- DeployStation always deploys to a clean disk).
#[derive(Debug, Clone, Copy)]
pub enum VhdType {
    /// Allocates the full `size_bytes` up front. Slower to create (seconds
    /// per GB on HDD), no I/O overhead at runtime. Right choice for a
    /// benchmark VM where you want to isolate WIM-apply speed from VHDX
    /// allocation growth.
    Fixed,
    /// Grows on demand up to `size_bytes`. Instant to create, 2-3x write
    /// amplification on first touch while block pointers get laid down.
    Dynamic,
}

impl VhdType {
    fn as_cim_u16(&self) -> &'static str {
        match self {
            VhdType::Fixed => "2",
            VhdType::Dynamic => "3",
        }
    }
    fn label(&self) -> &'static str {
        match self {
            VhdType::Fixed => "Fixed",
            VhdType::Dynamic => "Dynamic",
        }
    }
}

/// VHDX format code for Msvm_VirtualHardDiskSettingData.Format. Always 3.
const FORMAT_VHDX: &str = "3";

#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_ImageManagementService {
    #[serde(rename = "__Path")]
    __Path: Option<String>,
}

impl HyperV {
    /// Create a VHDX at `path` of the given type and logical size.
    /// Parent directories are created if they don't exist (Hyper-V's vmms
    /// service account can't always create them itself).
    pub fn create_vhdx(&self, path: &Path, size_bytes: u64, vhd_type: VhdType) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Error::Other(format!(
                    "create_vhdx: couldn't create parent dir {}: {e}",
                    parent.display()
                ))
            })?;
        }

        let svc_path = self.get_image_service_path()?;
        let path_str = path.to_string_lossy().to_string();
        let size_str = size_bytes.to_string();

        let vhd_text = build_cim_xml_instance(
            "Msvm_VirtualHardDiskSettingData",
            &[
                ("Type", "uint16", vhd_type.as_cim_u16()),
                ("Format", "uint16", FORMAT_VHDX),
                ("Path", "string", &path_str),
                ("MaxInternalSize", "uint64", &size_str),
            ],
        );
        debug!("create_vhdx: VirtualDiskSettingData CIM-XML:\n{vhd_text}");

        info!(
            "create_vhdx: {} VHDX {} bytes at {} via {}",
            vhd_type.label(),
            size_bytes,
            path.display(),
            svc_path
        );

        let mut in_params: HashMap<String, Variant> = HashMap::new();
        in_params.insert(
            "VirtualDiskSettingData".to_string(),
            Variant::String(vhd_text),
        );

        let out_obj = self
            .wmi
            .exec_method_native_wrapper(
                "Msvm_ImageManagementService",
                &svc_path,
                "CreateVirtualHardDisk",
                in_params,
            )
            .map_err(Error::Wmi)?
            .ok_or_else(|| Error::Other("CreateVirtualHardDisk returned no out object".into()))?;

        // Reuse the same return-value handler VM create/delete uses --
        // method shape is identical (ReturnValue: uint32, Job: REF).
        let return_value = match out_obj.get_property("ReturnValue").map_err(Error::Wmi)? {
            Variant::UI4(n) => n,
            Variant::I4(n) => n as u32,
            other => {
                return Err(Error::Other(format!(
                    "create_vhdx: unexpected ReturnValue variant: {other:?}"
                )))
            }
        };

        match return_value {
            RC_COMPLETED_NO_ERROR => {
                info!("create_vhdx: completed synchronously");
                Ok(())
            }
            RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED => {
                let job_path = match out_obj.get_property("Job").map_err(Error::Wmi)? {
                    Variant::String(s) => s,
                    other => {
                        return Err(Error::Other(format!(
                            "create_vhdx: method returned 4096 but Job out-param isn't a string: {other:?}"
                        )))
                    }
                };
                // Fixed VHDX creation can take a while on HDDs (seconds per
                // GB). 300s is enough for a ~100 GB fixed VHDX on spinning
                // disk; Dynamic is near-instant.
                wait_for_job(&self.wmi, &job_path, "create_vhdx", Duration::from_secs(300))
            }
            other => Err(Error::Other(format!(
                "create_vhdx: CreateVirtualHardDisk returned {other}"
            ))),
        }
    }

    fn get_image_service_path(&self) -> Result<String> {
        let rows: Vec<Msvm_ImageManagementService> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_ImageManagementService")
            .map_err(Error::Wmi)?;

        rows.into_iter()
            .next()
            .and_then(|r| r.__Path)
            .ok_or_else(|| {
                Error::Other("Msvm_ImageManagementService not found on this host".into())
            })
    }
}
