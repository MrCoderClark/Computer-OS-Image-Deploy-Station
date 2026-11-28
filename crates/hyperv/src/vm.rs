use std::thread::sleep;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::conn::HyperV;
use crate::job::{wait_for_job, RC_COMPLETED_NO_ERROR, RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED};
use crate::types::{Error, Result, VmState};

// RequestedState values for Msvm_ComputerSystem.RequestStateChange.
// Spec: https://learn.microsoft.com/en-us/windows/win32/hyperv_v2/requeststatechange-msvm-computersystem
//
// NOTE: These are i32 even though the MOF declares the parameter as uint16.
// wmi-rs serializes u16 to VT_UI2, which Hyper-V's method dispatcher rejects
// with 0x80041005 WBEM_E_TYPE_MISMATCH. The COM/WMI convention from scripting
// clients is to pass all numeric method args as VT_I4; WMI coerces i32 down to
// uint16 cleanly but not the other way. Keep these as i32.
//
// Hyper-V's semantics for the standard CIM values differ from the generic spec:
//   2  = Enabled           -> Running (power on)
//   3  = Disabled          -> Hard power off (== Stop-VM -TurnOff -Force)
//   10 = Reboot            -> Hard reset
//   32768 = Paused
//   32770 = Saved State    -> hibernation-like save-to-disk
//
// For a graceful guest-OS shutdown (what Stop-VM without -Force does), you
// have to go through Msvm_ShutdownComponent.InitiateShutdown instead -- which
// requires integration services, so it's useless for WinPE anyway. Hard off
// (3) is the right default for our use case.
const REQ_STATE_ENABLED: i32 = 2;
const REQ_STATE_DISABLED: i32 = 3;

/// A VM visible to the host. `name` is the user-visible label; `id` is the
/// Hyper-V GUID (Msvm_ComputerSystem.Name) used as the WMI key in all
/// subsequent calls (start/stop/delete/attach).
#[derive(Debug, Clone, serde::Serialize)]
pub struct VmInfo {
    pub id: String,
    pub name: String,
    pub state: VmState,
}

/// Marker struct used both as the row type for `query()` and as the
/// `MethodClass` type parameter for `exec_instance_method`. wmi-rs derives the
/// WMI class name from this struct's Rust name, so it MUST stay literally
/// "Msvm_ComputerSystem".
#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_ComputerSystem {
    // `Name` on Msvm_ComputerSystem is the GUID -- NOT the user-visible name.
    // The user-visible name is `ElementName`.
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "ElementName")]
    element_name: Option<String>,
    #[serde(rename = "EnabledState")]
    enabled_state: Option<u32>,
    // Filters host row ("Hosting Computer System") from VM rows ("Virtual Machine").
    #[serde(rename = "Caption")]
    caption: Option<String>,
    // __Path is WMI's per-instance "object path" that method calls need as
    // their target. Serde field name must stay __Path verbatim; wmi-rs
    // special-cases this.
    #[serde(rename = "__Path")]
    __Path: Option<String>,
}

impl HyperV {
    /// All VMs on the host (excluding the host row itself).
    pub fn list_vms(&self) -> Result<Vec<VmInfo>> {
        // SELECT * (via raw_query) rather than query() because the struct
        // includes __Path, which is a meta-property WMI won't accept in an
        // explicit column list. SELECT * returns everything and wmi-rs
        // populates __Path from the result row's metadata.
        let rows: Vec<Msvm_ComputerSystem> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_ComputerSystem")?;

        Ok(rows
            .into_iter()
            .filter(|r| r.caption.as_deref() == Some("Virtual Machine"))
            .filter_map(|r| {
                let id = r.name?;
                let name = r.element_name.unwrap_or_else(|| id.clone());
                let state = VmState::from_wmi(r.enabled_state.unwrap_or(0));
                Some(VmInfo { id, name, state })
            })
            .collect())
    }

    /// Look up one VM by its user-visible name (case-insensitive).
    pub fn find_vm_by_name(&self, name: &str) -> Result<Option<VmInfo>> {
        Ok(self
            .list_vms()?
            .into_iter()
            .find(|v| v.name.eq_ignore_ascii_case(name)))
    }

    /// Current `EnabledState` of a VM, resolved by user-visible name.
    pub fn get_state(&self, vm_name: &str) -> Result<VmState> {
        self.find_vm_by_name(vm_name)?
            .map(|v| v.state)
            .ok_or_else(|| Error::VmNotFound(vm_name.to_string()))
    }

    /// Start a VM (RequestedState=Enabled). Idempotent -- no-op if the VM is
    /// already Running. Returns once the method/job returns; caller uses
    /// `wait_for_state(Running)` for actual power-on confirmation.
    pub fn start_vm(&self, vm_name: &str) -> Result<()> {
        if self.get_state(vm_name)? == VmState::Running {
            info!("start_vm: {vm_name} already Running, skipping RequestStateChange");
            return Ok(());
        }
        self.request_state(vm_name, REQ_STATE_ENABLED, "start_vm")
    }

    /// Hard power-off (equivalent to Stop-VM -TurnOff -Force). Idempotent --
    /// no-op if the VM is already Off.
    /// Graceful shutdown via integration services would need
    /// Msvm_ShutdownComponent.InitiateShutdown -- not implemented, since WinPE
    /// (our only guest OS at apply-time) has no integration services.
    pub fn turn_off_vm(&self, vm_name: &str) -> Result<()> {
        if self.get_state(vm_name)? == VmState::Off {
            info!("turn_off_vm: {vm_name} already Off, skipping RequestStateChange");
            return Ok(());
        }
        self.request_state(vm_name, REQ_STATE_DISABLED, "turn_off_vm")
    }

    /// Block until the VM's EnabledState matches `target`, or timeout.
    pub fn wait_for_state(
        &self,
        vm_name: &str,
        target: VmState,
        timeout: Duration,
    ) -> Result<VmState> {
        let start = Instant::now();
        loop {
            let current = self.get_state(vm_name)?;
            if current == target {
                return Ok(current);
            }
            if start.elapsed() > timeout {
                return Err(Error::Timeout {
                    op: format!("wait_for_state({target:?}) on {vm_name}"),
                    secs: timeout.as_secs(),
                });
            }
            sleep(Duration::from_secs(1));
        }
    }

    // --- internals ---

    /// Resolve a VM name to its WMI `__Path` string. Methods invoked via
    /// `exec_instance_method` need this as their target.
    pub(crate) fn get_instance_path(&self, vm_name: &str) -> Result<String> {
        let rows: Vec<Msvm_ComputerSystem> = self
            .wmi
            .raw_query("SELECT * FROM Msvm_ComputerSystem")?;
        rows.into_iter()
            .find(|r| {
                r.caption.as_deref() == Some("Virtual Machine")
                    && r.element_name
                        .as_deref()
                        .map(|n| n.eq_ignore_ascii_case(vm_name))
                        .unwrap_or(false)
            })
            .and_then(|r| r.__Path)
            .ok_or_else(|| Error::VmNotFound(vm_name.to_string()))
    }

    fn request_state(&self, vm_name: &str, requested: i32, op: &str) -> Result<()> {
        let path = self.get_instance_path(vm_name)?;

        info!("{op}: RequestStateChange({requested}) on {vm_name} path={path}");
        let out: RequestStateChangeOut = self
            .wmi
            .exec_instance_method::<Msvm_ComputerSystem, _, _>(
                "RequestStateChange",
                &path,
                RequestStateChangeIn {
                    RequestedState: requested,
                },
            )
            .map_err(Error::Wmi)?;

        match out.ReturnValue {
            RC_COMPLETED_NO_ERROR => {
                info!("{op}: completed synchronously");
                Ok(())
            }
            RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED => {
                let job_path = out.Job.ok_or_else(|| {
                    Error::Other(format!("{op}: method returned 4096 but no Job reference"))
                })?;
                wait_for_job(&self.wmi, &job_path, op, Duration::from_secs(120))
            }
            other => {
                warn!("{op}: method returned {other}");
                Err(Error::Other(format!(
                    "{op}: RequestStateChange returned {other}"
                )))
            }
        }
    }
}

#[derive(Serialize, Debug)]
#[allow(non_snake_case)]
struct RequestStateChangeIn {
    // See the REQ_STATE_* constants for why this is i32 and not u16.
    RequestedState: i32,
}

#[derive(Deserialize, Debug)]
#[allow(non_snake_case)]
struct RequestStateChangeOut {
    ReturnValue: u32,
    Job: Option<String>,
}
