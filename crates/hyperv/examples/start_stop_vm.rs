//! Drives one VM through Start -> wait Running -> TurnOff -> wait Off.
//!
//! Pick a disposable VM -- WinPE-Agent-Test is ideal since it has no OS to
//! bluescreen when turned off hard.
//!
//!     cargo run -p imaging-hyperv --example start_stop_vm -- WinPE-Agent-Test
//!
//! Watch Hyper-V Manager alongside: the VM's state column should toggle in
//! real time. If this round-trips cleanly, the ExecMethod + CIM_Job machinery
//! works and VM create/delete is next.

use std::time::Duration;

use imaging_hyperv::{HyperV, VmState};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("imaging_hyperv=debug,wmi=info")
        .init();

    let vm_name = std::env::args()
        .nth(1)
        .ok_or("usage: start_stop_vm <vm-name>")?;

    let hv = HyperV::connect()?;

    println!("Initial state: {:?}", hv.get_state(&vm_name)?);

    println!("Starting {vm_name}...");
    hv.start_vm(&vm_name)?;
    let s = hv.wait_for_state(&vm_name, VmState::Running, Duration::from_secs(60))?;
    println!("Reached: {s:?}");

    println!("(holding 10s so you can see it in Hyper-V Manager)");
    std::thread::sleep(Duration::from_secs(10));

    println!("Turning off {vm_name}...");
    hv.turn_off_vm(&vm_name)?;
    let s = hv.wait_for_state(&vm_name, VmState::Off, Duration::from_secs(30))?;
    println!("Reached: {s:?}");

    println!("Round-trip OK.");
    Ok(())
}
