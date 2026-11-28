//! Create + delete a disposable VM via DefineSystem/DestroySystem.
//!
//!     cargo run -p imaging-hyperv --example create_delete_vm
//!
//! Elevated PowerShell required. The VM is named with a random suffix so this
//! never collides with a user's real VMs, and it's deleted on exit. If the
//! program panics mid-flight, the VM may be left behind -- check Hyper-V
//! Manager for anything starting with "ds-smoketest-".

use std::path::PathBuf;

use imaging_hyperv::{HyperV, VmSpec};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=debug,wmi=info")
        .init();

    let hv = HyperV::connect()?;

    let suffix = uuid::Uuid::new_v4().to_string()[..8].to_string();
    let vm_name = format!("ds-smoketest-{suffix}");

    // Hyper-V's vmms service runs as a restricted account and can't always
    // reach into a user-profile %TEMP%. %ProgramData% is world-accessible
    // and matches where we'll eventually put real VMs.
    let program_data = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    let spec = VmSpec {
        name: vm_name.clone(),
        memory_bytes: 2 * 1024 * 1024 * 1024,   // ignored for now (defaults)
        vcpu_count: 2,                          // ignored for now (defaults)
        storage_dir: PathBuf::from(program_data).join("DeployStation").join("Hyper-V-smoketest"),
        switch_name: None,
    };

    println!("Creating VM: {vm_name}");
    let info = hv.create_vm(&spec)?;
    println!("  Created: id={} state={:?}", info.id, info.state);

    // Confirm it shows up in the list
    let vms = hv.list_vms()?;
    let found = vms.iter().any(|v| v.name == vm_name);
    println!("  In list_vms(): {found}");
    if !found {
        return Err("Created VM did not appear in list_vms()".into());
    }

    println!("Deleting VM: {vm_name}");
    hv.delete_vm(&vm_name)?;

    // Confirm it's gone
    let vms_after = hv.list_vms()?;
    let still_there = vms_after.iter().any(|v| v.name == vm_name);
    println!("  Still in list_vms(): {still_there}");
    if still_there {
        return Err("Deleted VM still appears in list_vms()".into());
    }

    println!("Create/delete round-trip OK.");
    Ok(())
}
