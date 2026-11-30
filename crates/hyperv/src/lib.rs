//! Native Rust client for Hyper-V management via WMI (root\virtualization\v2).
//!
//! Phase 25a scope: connection, switch listing, VM state query, VM
//! create/delete/start/stop. Attach/detach of VHDX and DVD, firmware config,
//! live reboot handoff come in later phases but share this module's types.
//!
//! Non-goals: generation 1 VMs, dynamic memory, checkpoints, replication,
//! live migration. The admin app uses a narrow deploy-focused slice.

#![cfg(target_os = "windows")]

mod conn;
mod dvd;
mod firmware;
mod job;
mod nic;
mod resources;
mod switch;
mod types;
mod vhd;
mod vhd_attach;
mod vm;
mod vm_create;
mod wmi_raw;

pub use conn::HyperV;
pub use switch::SwitchInfo;
pub use types::{Error, Result, VmSpec, VmState};
pub use vhd::VhdType;
pub use vm::VmInfo;
