//! Toggle Secure Boot on a Gen2 VM.
//!
//!     cargo run -p imaging-hyperv --example set_secure_boot -- WinPE-Agent-Test off
//!     cargo run -p imaging-hyperv --example set_secure_boot -- WinPE-Agent-Test on
//!
//! Elevated PowerShell required. VM must be Off.
//!
//! Verify afterwards from PowerShell:
//!     Get-VMFirmware -VMName <name> | Select SecureBoot

use imaging_hyperv::HyperV;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=debug,wmi=info")
        .init();

    let mut args = std::env::args().skip(1);
    let vm_name = args
        .next()
        .ok_or("usage: set_secure_boot <vm-name> <on|off>")?;
    let state = args
        .next()
        .ok_or("usage: set_secure_boot <vm-name> <on|off>")?;
    let enabled = match state.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "enable" | "enabled" => true,
        "off" | "false" | "0" | "disable" | "disabled" => false,
        other => return Err(format!("expected on|off, got {other}").into()),
    };

    let hv = HyperV::connect()?;
    hv.set_secure_boot(&vm_name, enabled)?;
    println!(
        "Set Secure Boot = {} on VM '{vm_name}'. Verify with Get-VMFirmware.",
        if enabled { "On" } else { "Off" }
    );
    Ok(())
}
