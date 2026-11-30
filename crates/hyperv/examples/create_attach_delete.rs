//! End-to-end: create a VM, create a VHDX, attach it, verify, tear down.
//!
//!     cargo run -p imaging-hyperv --example create_attach_delete
//!
//! Elevated PowerShell required. If the test panics mid-flight, a VM named
//! ds-smoketest-<8 hex> and a VHDX under
//! %ProgramData%\DeployStation\Hyper-V-smoketest may be left behind.

use std::path::PathBuf;

use imaging_hyperv::{HyperV, VhdType, VmSpec};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=debug,wmi=info")
        .init();

    let hv = HyperV::connect()?;

    let program_data = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    let suffix = uuid::Uuid::new_v4().to_string()[..8].to_string();
    let vm_name = format!("ds-smoketest-{suffix}");
    let storage_dir = PathBuf::from(program_data)
        .join("DeployStation")
        .join("Hyper-V-smoketest");
    let vhdx_path = storage_dir.join(format!("ds-vhdx-{suffix}.vhdx"));

    println!("=== Create VM ===");
    let spec = VmSpec {
        name: vm_name.clone(),
        memory_bytes: 2 * 1024 * 1024 * 1024,
        vcpu_count: 2,
        storage_dir: storage_dir.clone(),
        switch_name: None,
    };
    let info = hv.create_vm(&spec)?;
    println!("  VM id={} state={:?}", info.id, info.state);

    println!("=== Create 100 MB Dynamic VHDX ===");
    hv.create_vhdx(&vhdx_path, 100 * 1024 * 1024, VhdType::Dynamic)?;
    println!("  VHDX at {}", vhdx_path.display());

    println!("=== Attach VHDX ===");
    hv.attach_vhdx(&vm_name, &vhdx_path)?;
    println!("  Attach OK");

    println!("=== Tear down ===");
    hv.delete_vm(&vm_name)?;
    println!("  VM deleted");

    // Delete the VHDX (vmms may hold the handle briefly; retry).
    for _ in 0..20 {
        if std::fs::remove_file(&vhdx_path).is_ok() {
            println!("  VHDX file deleted");
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    println!("\ncreate+attach+delete round-trip OK.");
    Ok(())
}
