use std::path::PathBuf;

/// Errors from the Hyper-V module. Thin — the caller almost always just wants
/// a human-readable string for a Tauri event; the underlying WMI/COM detail
/// goes into tracing.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("WMI: {0}")]
    Wmi(#[from] wmi::WMIError),

    #[error("COM: {0}")]
    Com(String),

    #[error("Hyper-V WMI namespace root\\virtualization\\v2 not reachable (is the Hyper-V role installed and running?)")]
    NamespaceUnreachable,

    #[error("VM not found: {0}")]
    VmNotFound(String),

    #[error("Timed out waiting for {op} after {secs}s")]
    Timeout { op: String, secs: u64 },

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// The desired configuration for a new VM. Gen2 + UEFI + Secure Boot off is
/// baked in -- we never create Gen1 VMs. Fields the UI doesn't collect (like
/// DVD attachment) are added in later calls, not here.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VmSpec {
    pub name: String,
    pub memory_bytes: u64,
    pub vcpu_count: u32,
    /// Where the VM's config XML + VHDX live. Created if missing.
    pub storage_dir: PathBuf,
    /// Hyper-V virtual switch to attach a NIC to. None = no network.
    pub switch_name: Option<String>,
}

/// Mirrors Msvm_ComputerSystem.EnabledState. Only the values the admin app
/// actually distinguishes between; the exotic ones fold into `Other`.
///
/// Reference values:
///   2  = Enabled (Running)
///   3  = Disabled (Off)
///   10 = Starting
///   32769 = Paused
///   32770 = Suspended / Saved
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum VmState {
    Off,
    Running,
    Starting,
    Stopping,
    Paused,
    Saved,
    Other(u32),
}

impl VmState {
    pub fn from_wmi(code: u32) -> Self {
        match code {
            2  => VmState::Running,
            3  => VmState::Off,
            4  => VmState::Stopping,
            10 => VmState::Starting,
            32768 => VmState::Paused,
            32769 => VmState::Paused,
            32770 => VmState::Saved,
            other => VmState::Other(other),
        }
    }
}
