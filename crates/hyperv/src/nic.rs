//! Attach a synthetic NIC to a VM and connect it to a virtual switch.
//!
//! A functioning NIC in Hyper-V is two resources, in strict order:
//!
//!     Msvm_SyntheticEthernetPortSettingData          "Synthetic Ethernet Port"
//!       └── Msvm_EthernetPortAllocationSettingData   "Ethernet Connection"
//!             HostResource -> Msvm_VirtualEthernetSwitch REF
//!
//! The NIC RASD attaches directly to the VSSD (no controller in between);
//! the Ethernet Connection is its child and carries the vSwitch reference.
//! Both RASDs need VirtualSystemIdentifiers = [{fresh-GUID}] -- same
//! requirement that bit us on SCSI controllers. Hyper-V-generated NICs ship
//! with this set; our hand-built RASD has to supply it too or
//! AddResourceSettings returns 32773.

use serde::Deserialize;
use tracing::info;
use uuid::Uuid;

use crate::conn::HyperV;
use crate::types::{Error, Result};
use crate::wmi_raw::{put_string, put_string_array};

const SUBTYPE_SYNTHETIC_NIC: &str = "Microsoft:Hyper-V:Synthetic Ethernet Port";
const SUBTYPE_ETHERNET_CONN: &str = "Microsoft:Hyper-V:Ethernet Connection";

// Switch row used only inside find_switch_path. We can't fetch __Path
// directly (raw_query SELECT * on Msvm_VirtualEthernetSwitch fails on the
// Notes string[] column; a selective SELECT drops system properties), so
// we read the Name key via typed query and reconstruct the REF ourselves.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
#[allow(non_camel_case_types, non_snake_case)]
struct Msvm_VirtualEthernetSwitch {
    name: Option<String>,
    element_name: Option<String>,
}

impl HyperV {
    /// Attach a new synthetic NIC to the VM, connected to the named virtual
    /// switch. VM must be off. `switch_name` is the ElementName as surfaced
    /// by `list_switches` (e.g. "Default Switch").
    pub fn attach_nic(&self, vm_name: &str, switch_name: &str) -> Result<()> {
        let vm = self
            .find_vm_by_name(vm_name)?
            .ok_or_else(|| Error::VmNotFound(vm_name.to_string()))?;
        let vssd_path = self.get_vm_vssd_path(&vm.id)?;
        info!("attach_nic: VM '{vm_name}' switch='{switch_name}' VSSD={vssd_path}");

        let switch_path = self.find_switch_path(switch_name)?;
        info!("attach_nic: switch path {switch_path}");

        // NIC RASD. VirtualSystemIdentifiers is a braced GUID -- Hyper-V
        // uses it internally to pair the NIC settings row with the runtime
        // device; ours just needs to be unique.
        let nic = self.default_resource_settings(SUBTYPE_SYNTHETIC_NIC)?;
        let vsi = format!("{{{}}}", Uuid::new_v4());
        put_string(&nic, "ElementName", "Network Adapter")?;
        put_string_array(&nic, "VirtualSystemIdentifiers", &[vsi.as_str()])?;
        let nic_path = self.add_single_resource(&vssd_path, &nic, "synthetic NIC")?;
        info!("attach_nic: added NIC {nic_path}");

        // Ethernet Connection: links the NIC to the vSwitch. Parent is the
        // NIC RASD; HostResource is the switch's __Path.
        let conn = self.default_resource_settings(SUBTYPE_ETHERNET_CONN)?;
        put_string(&conn, "Parent", &nic_path)?;
        put_string_array(&conn, "HostResource", &[switch_path.as_str()])?;
        self.add_single_resource(&vssd_path, &conn, "Ethernet connection")?;
        info!("attach_nic: connected to switch '{switch_name}'");

        Ok(())
    }

    /// Look up a vSwitch's object path by ElementName. Uses typed query()
    /// (which works on this class; the raw_query path fails on Notes) and
    /// rebuilds the full REF from the Name key and COMPUTERNAME. WMI
    /// accepts the hand-built path form here because the server (our WMI
    /// connection) is the same one that will resolve it.
    fn find_switch_path(&self, name: &str) -> Result<String> {
        let rows: Vec<Msvm_VirtualEthernetSwitch> =
            self.wmi.query().map_err(Error::Wmi)?;
        let switch_name = rows
            .into_iter()
            .find(|r| r.element_name.as_deref() == Some(name))
            .ok_or_else(|| Error::Other(format!("Virtual switch '{name}' not found")))?
            .name
            .ok_or_else(|| {
                Error::Other(format!("Switch '{name}' has no Name key -- can't build REF"))
            })?;
        let computer = std::env::var("COMPUTERNAME").unwrap_or_else(|_| ".".to_string());
        Ok(format!(
            "\\\\{computer}\\ROOT\\Virtualization\\V2:Msvm_VirtualEthernetSwitch.CreationClassName=\"Msvm_VirtualEthernetSwitch\",Name=\"{switch_name}\""
        ))
    }
}
