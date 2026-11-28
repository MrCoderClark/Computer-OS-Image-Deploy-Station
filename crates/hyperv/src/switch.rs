use serde::Deserialize;

use crate::conn::HyperV;
use crate::types::Result;

/// A Hyper-V virtual switch the admin app can attach a new VM's NIC to.
/// Serializable so the Tauri command can send the list straight to the UI.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SwitchInfo {
    pub name: String,
}

/// Row shape we read from Msvm_VirtualEthernetSwitch. Kept minimal (name only)
/// for Phase 25a to sidestep wmi-rs array-column quirks -- Notes is a string
/// array in the CIM model, and raw_query() in wmi 0.15 rejects some array
/// shapes with WBEM_E_INVALID_QUERY. If the UI ever needs Notes/SwitchType
/// those come from a second targeted query against the right association class.
///
/// Struct name mirrors the WMI class name for grep-ability; the lint allow is
/// intentional across this module (every Msvm_* class we query becomes one).
#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_VirtualEthernetSwitch {
    #[serde(rename = "ElementName")]
    element_name: Option<String>,
}

impl HyperV {
    /// Enumerate virtual switches present on the host. UI populates its
    /// "Network" dropdown from this; a fresh Hyper-V install always has at
    /// least `"Default Switch"` (NAT).
    pub fn list_switches(&self) -> Result<Vec<SwitchInfo>> {
        // Use the typed query -- wmi-rs generates the SELECT from the struct
        // and handles column-name mapping more conservatively than raw_query,
        // which avoids the 0x80041017 that raw_query hit with array columns.
        let rows: Vec<Msvm_VirtualEthernetSwitch> = self.wmi.query()?;

        Ok(rows
            .into_iter()
            .filter_map(|r| r.element_name.map(|name| SwitchInfo { name }))
            .collect())
    }
}
