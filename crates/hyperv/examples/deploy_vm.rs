//! End-to-end: build a Gen2 VM ready for a WinPE deploy (VHDX, WinPE ISO,
//! NIC via switch_name, Secure Boot off) and start it. This is the
//! orchestration Phase 25b's Tauri "Deploy" command will call, exercised
//! here as a plain CLI so the pipeline is verifiable without the UI.
//!
//!     cargo run -p imaging-hyperv --example deploy_vm -- \
//!         WinPE-DeployTest 4096 4 "C:\path\to\winpe.iso" "Default Switch" 40
//!
//! Teardown is manual on purpose -- the VM is left running so you can watch
//! it in Hyper-V Manager (`vmconnect.exe localhost <name>`). Clean up with:
//!     Stop-VM -Name <name> -TurnOff -Force
//!     Remove-VM -Name <name> -Force

use std::path::PathBuf;

use imaging_hyperv::{HyperV, VhdType, VmSpec};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=info,wmi=warn")
        .init();

    let mut args = std::env::args().skip(1);
    let vm_name = args
        .next()
        .ok_or("usage: deploy_vm <name> <memory-mb> <vcpu> <iso-path> <switch> <disk-gb>")?;
    let memory_mb: u64 = args
        .next()
        .ok_or("missing <memory-mb>")?
        .parse()
        .map_err(|e| format!("<memory-mb>: {e}"))?;
    let vcpu: u32 = args
        .next()
        .ok_or("missing <vcpu>")?
        .parse()
        .map_err(|e| format!("<vcpu>: {e}"))?;
    let iso_path = PathBuf::from(args.next().ok_or("missing <iso-path>")?);
    let switch_name = args.next().ok_or("missing <switch>")?;
    let disk_gb: u64 = args
        .next()
        .ok_or("missing <disk-gb>")?
        .parse()
        .map_err(|e| format!("<disk-gb>: {e}"))?;

    if !iso_path.exists() {
        return Err(format!("ISO not found: {}", iso_path.display()).into());
    }

    let hv = HyperV::connect()?;

    let program_data = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    let storage_dir = PathBuf::from(program_data)
        .join("DeployStation")
        .join("VMs")
        .join(&vm_name);
    std::fs::create_dir_all(&storage_dir)?;
    let vhdx_path = storage_dir.join(format!("{vm_name}.vhdx"));

    println!(
        "=== Create VM '{vm_name}' ({memory_mb} MB / {vcpu} vCPU / switch '{switch_name}') ==="
    );
    let spec = VmSpec {
        name: vm_name.clone(),
        memory_bytes: memory_mb * 1024 * 1024,
        vcpu_count: vcpu,
        storage_dir: storage_dir.clone(),
        switch_name: Some(switch_name.clone()),
    };
    hv.create_vm(&spec)?;

    println!("=== Create {disk_gb} GB Dynamic VHDX ===");
    hv.create_vhdx(
        &vhdx_path,
        disk_gb * 1024 * 1024 * 1024,
        VhdType::Dynamic,
    )?;

    println!("=== Attach VHDX ===");
    hv.attach_vhdx(&vm_name, &vhdx_path)?;

    // Pin memory + disable Dynamic Memory so WinPE sees a predictable size.
    // create_vm sets startup memory, but leaves Dynamic Memory enabled with
    // min != max; this collapses that back to a single static value.
    println!("=== Pin memory static ({memory_mb} MB) ===");
    hv.set_memory_mb(&vm_name, memory_mb)?;

    println!("=== Secure Boot off (WinPE is unsigned media) ===");
    hv.set_secure_boot(&vm_name, false)?;

    println!("=== Attach WinPE ISO '{}' ===", iso_path.display());
    hv.attach_iso(&vm_name, &iso_path)?;

    println!("=== Start VM ===");
    hv.start_vm(&vm_name)?;

    println!("\nVM '{vm_name}' is running. Watch it boot with:");
    println!("  vmconnect.exe localhost \"{vm_name}\"");
    println!("\nStorage:  {}", storage_dir.display());
    println!("VHDX:     {}", vhdx_path.display());
    println!("ISO:      {}", iso_path.display());
    Ok(())
}
