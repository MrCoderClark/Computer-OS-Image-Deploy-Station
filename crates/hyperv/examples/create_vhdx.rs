//! Create a small VHDX, verify it exists on disk, then clean up.
//!
//!     cargo run -p imaging-hyperv --example create_vhdx
//!
//! Elevated PowerShell required. Dynamic VHDX (not Fixed) so the test is
//! instant regardless of host disk speed. 100 MB logical size -- Dynamic only
//! allocates a few KB on disk until written to, so the actual footprint is
//! tiny.

use std::path::PathBuf;

use imaging_hyperv::{HyperV, VhdType};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=debug,wmi=info")
        .init();

    let hv = HyperV::connect()?;

    let program_data = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    let suffix = uuid::Uuid::new_v4().to_string()[..8].to_string();
    let vhdx_path = PathBuf::from(program_data)
        .join("DeployStation")
        .join("Hyper-V-smoketest")
        .join(format!("ds-vhdx-{suffix}.vhdx"));

    println!("Creating 100 MB Dynamic VHDX at: {}", vhdx_path.display());
    hv.create_vhdx(&vhdx_path, 100 * 1024 * 1024, VhdType::Dynamic)?;

    if !vhdx_path.exists() {
        return Err(format!("VHDX not found on disk at {}", vhdx_path.display()).into());
    }
    let size = std::fs::metadata(&vhdx_path)?.len();
    println!("  On disk: {} bytes", size);

    println!("Deleting VHDX");
    // vmms holds the file handle briefly after the method returns, so a
    // bare remove_file races and fails with ERROR_SHARING_VIOLATION (32).
    // Retry up to 2 seconds -- the handle typically drops within 200 ms.
    let mut last_err = None;
    for _ in 0..20 {
        match std::fs::remove_file(&vhdx_path) {
            Ok(()) => { last_err = None; break; }
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
    if let Some(e) = last_err {
        return Err(format!("remove_file failed after retries: {e}").into());
    }
    println!("  Gone.");

    println!("create_vhdx round-trip OK.");
    Ok(())
}
