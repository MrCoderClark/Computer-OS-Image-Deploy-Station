//! Attach a synthetic NIC to a VM and connect it to a virtual switch.
//!
//!     cargo run -p imaging-hyperv --example attach_nic -- WinPE-Agent-Test "Default Switch"
//!
//! Elevated PowerShell required. VM must be Off. The switch name is the
//! ElementName shown in Hyper-V Manager (and returned by `list_switches`).
//!
//! Verify afterwards from PowerShell:
//!     Get-VMNetworkAdapter -VMName <name>

use imaging_hyperv::HyperV;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=debug,wmi=info")
        .init();

    let mut args = std::env::args().skip(1);
    let vm_name = args
        .next()
        .ok_or("usage: attach_nic <vm-name> <switch-name>")?;
    let switch_name = args
        .next()
        .ok_or("usage: attach_nic <vm-name> <switch-name>")?;

    let hv = HyperV::connect()?;
    hv.attach_nic(&vm_name, &switch_name)?;
    println!("Attached NIC to VM '{vm_name}' on switch '{switch_name}'.");
    Ok(())
}
