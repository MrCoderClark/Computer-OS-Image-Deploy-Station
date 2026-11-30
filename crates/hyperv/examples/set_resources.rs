//! Change memory assignment and vCPU count on an existing VM.
//!
//!     cargo run -p imaging-hyperv --example set_resources -- WinPE-Agent-Test 4096 4
//!     cargo run -p imaging-hyperv --example set_resources -- WinPE-Agent-Test 2048 2
//!
//! Elevated PowerShell required. VM must be Off.
//!
//! Verify afterwards from PowerShell:
//!     Get-VM WinPE-Agent-Test | Select MemoryAssigned, ProcessorCount
//!     Get-VMMemory WinPE-Agent-Test
//!     Get-VMProcessor WinPE-Agent-Test

use imaging_hyperv::HyperV;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=debug,wmi=info")
        .init();

    let mut args = std::env::args().skip(1);
    let vm_name = args
        .next()
        .ok_or("usage: set_resources <vm-name> <memory-mb> <vcpu-count>")?;
    let mb: u64 = args
        .next()
        .ok_or("usage: set_resources <vm-name> <memory-mb> <vcpu-count>")?
        .parse()
        .map_err(|e| format!("memory-mb must be a positive integer: {e}"))?;
    let vcpus: u64 = args
        .next()
        .ok_or("usage: set_resources <vm-name> <memory-mb> <vcpu-count>")?
        .parse()
        .map_err(|e| format!("vcpu-count must be a positive integer: {e}"))?;

    let hv = HyperV::connect()?;
    hv.set_memory_mb(&vm_name, mb)?;
    hv.set_vcpu_count(&vm_name, vcpus)?;
    println!(
        "Set VM '{vm_name}' to {mb} MB / {vcpus} vCPU. Verify with Get-VMMemory / Get-VMProcessor."
    );
    Ok(())
}
