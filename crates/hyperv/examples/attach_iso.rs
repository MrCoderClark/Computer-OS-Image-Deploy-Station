//! Attach or eject an ISO on a Gen2 VM.
//!
//!     cargo run -p imaging-hyperv --example attach_iso -- WinPE-Agent-Test attach "C:\iso\WinPE-x64.iso"
//!     cargo run -p imaging-hyperv --example attach_iso -- WinPE-Agent-Test eject
//!
//! Elevated PowerShell required. VM must be Off.
//!
//! Verify afterwards from PowerShell:
//!     Get-VMDvdDrive -VMName <name>

use imaging_hyperv::HyperV;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=debug,wmi=info")
        .init();

    let mut args = std::env::args().skip(1);
    let vm_name = args
        .next()
        .ok_or("usage: attach_iso <vm-name> attach <iso-path> | eject")?;
    let op = args
        .next()
        .ok_or("usage: attach_iso <vm-name> attach <iso-path> | eject")?;

    let hv = HyperV::connect()?;
    match op.to_ascii_lowercase().as_str() {
        "attach" => {
            let iso = args.next().ok_or("attach requires <iso-path>")?;
            hv.attach_iso(&vm_name, std::path::Path::new(&iso))?;
            println!("Attached ISO '{iso}' to VM '{vm_name}'.");
        }
        "eject" => {
            hv.eject_iso(&vm_name)?;
            println!("Ejected ISO(s) from VM '{vm_name}'.");
        }
        other => return Err(format!("expected attach|eject, got {other}").into()),
    }
    Ok(())
}
