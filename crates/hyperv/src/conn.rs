use tracing::info;
use wmi::{COMLibrary, WMIConnection};

use crate::types::{Error, Result};

/// Live connection to Hyper-V's WMI namespace. One per thread; the underlying
/// COM apartment is thread-affinity so this type is deliberately !Send.
///
/// The Tauri backend creates a fresh HyperV per worker task via `connect()`.
/// Cheap: COMLibrary caches the per-thread init, so a repeat call just
/// re-opens the WMI service handle.
pub struct HyperV {
    pub(crate) wmi: WMIConnection,
    // Hold the COMLibrary handle so CoUninitialize isn't called while this
    // connection is alive. Marker only; we never touch it directly.
    _com: COMLibrary,
}

impl HyperV {
    /// Connect to `root\virtualization\v2`. Returns `NamespaceUnreachable` if
    /// the Hyper-V role is absent -- the typical bare-metal-installer gotcha,
    /// worth distinguishing from a generic WMI error so the UI can tell the
    /// operator exactly what to install.
    pub fn connect() -> Result<Self> {
        let com = COMLibrary::new().map_err(|e| Error::Com(e.to_string()))?;

        let wmi = WMIConnection::with_namespace_path("ROOT\\Virtualization\\V2", com)
            .map_err(|e| {
                // The exact error code for "namespace not found" on WMI is
                // 0x8004100E (WBEM_E_INVALID_NAMESPACE). Match the message
                // rather than the code -- windows-rs expresses it as a plain
                // string in the wmi::WMIError variant.
                if e.to_string().to_lowercase().contains("invalid namespace") {
                    Error::NamespaceUnreachable
                } else {
                    Error::Wmi(e)
                }
            })?;

        info!("Connected to Hyper-V WMI namespace root\\virtualization\\v2");
        Ok(Self { wmi, _com: com })
    }
}
