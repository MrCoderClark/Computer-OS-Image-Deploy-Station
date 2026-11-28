//! Lists every VM on the host with its current power state.
//!
//!     cargo run -p imaging-hyperv --example list_vms
//!
//! Elevated PowerShell required.

use imaging_hyperv::HyperV;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=debug,wmi=info")
        .init();

    let hv = HyperV::connect()?;
    let vms = hv.list_vms()?;

    if vms.is_empty() {
        println!("No VMs on this host.");
    } else {
        println!("Found {} VM(s):", vms.len());
        println!("  {:<40}  {:<10}  {}", "ID (GUID)", "State", "Name");
        println!("  {:-<40}  {:-<10}  {:-<40}", "", "", "");
        for v in vms {
            println!("  {:<40}  {:<10?}  {}", v.id, v.state, v.name);
        }
    }
    Ok(())
}
