//! Quick runtime check that the WMI layer reaches Hyper-V.
//!
//! Run from the repo root (admin PowerShell required -- Hyper-V WMI needs
//! elevation for full visibility):
//!
//!     cargo run -p imaging-hyperv --example list_switches
//!
//! Expected output on any Win10+ box with Hyper-V enabled: at least one row,
//! usually "Default Switch" plus any custom switches you've made.

use imaging_hyperv::HyperV;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=debug,wmi=info")
        .init();

    let hv = HyperV::connect()?;
    let switches = hv.list_switches()?;

    if switches.is_empty() {
        println!("No virtual switches found. (Create one in Hyper-V Manager or enable the Default Switch.)");
    } else {
        println!("Found {} virtual switch(es):", switches.len());
        for s in switches {
            println!("  - {}", s.name);
        }
    }
    Ok(())
}
