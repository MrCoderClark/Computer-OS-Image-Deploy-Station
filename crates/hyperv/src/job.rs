//! Hyper-V async job polling. Methods like RequestStateChange, DefineSystem,
//! DestroySystem and CreateVirtualHardDisk kick off a CIM_ConcreteJob when
//! they can't complete synchronously -- indicated by a method return code of
//! 4096 and a `Job` out-param containing the job's WMI reference path.
//!
//! The pattern is always: method returns 4096, we poll the job's JobState
//! until a terminal state (7=Completed, 8=Terminated, 9=Killed, 10=Exception).

use std::thread::sleep;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tracing::{debug, warn};
use wmi::{Variant, WMIConnection};

use crate::types::{Error, Result};

/// JobState terminal values. All others are transitional.
const JOB_COMPLETED: u16 = 7;
const JOB_TERMINATED: u16 = 8;
const JOB_KILLED: u16 = 9;
const JOB_EXCEPTION: u16 = 10;

/// Method return codes we need to interpret ourselves (rest surface as errors).
pub const RC_COMPLETED_NO_ERROR: u32 = 0;
pub const RC_METHOD_PARAMETERS_CHECKED_JOB_STARTED: u32 = 4096;

#[derive(Deserialize, Debug)]
#[serde(rename_all = "PascalCase")]
#[allow(non_camel_case_types, non_snake_case, dead_code)]
struct Msvm_ConcreteJob {
    // Kept to appear in `Debug`-printed rows when something goes wrong, even
    // though we filter by InstanceID in the query so Rust-side reads are
    // redundant.
    #[serde(rename = "InstanceID")]
    instance_id: Option<String>,
    #[serde(rename = "JobState")]
    job_state: Option<u16>,
    #[serde(rename = "ErrorCode")]
    error_code: Option<u16>,
    #[serde(rename = "ErrorDescription")]
    error_description: Option<String>,
    #[serde(rename = "PercentComplete")]
    percent_complete: Option<u16>,
}

/// Extract the InstanceID from a WMI reference path. A Hyper-V job reference
/// looks like:
///   \\HOST\root\virtualization\v2:Msvm_ConcreteJob.InstanceID="abc-123"
///
/// We only need the InstanceID value for subsequent WHERE-clause polling.
fn instance_id_from_path(path: &str) -> Option<String> {
    let marker = "InstanceID=\"";
    let start = path.find(marker)? + marker.len();
    let end = path[start..].find('"')? + start;
    Some(path[start..end].to_string())
}

/// Invoke Msvm_ConcreteJob.GetErrorEx on a failed job. Returns a flattened
/// string of every Msvm_Error's Message property, newline-separated. This is
/// the *actual* error reason -- the job's ErrorDescription is Hyper-V's
/// canned "'VM-NAME' failed to add resources" for every resource-related
/// failure, which tells us nothing.
///
/// Signature: uint32 GetErrorEx([out] string Errors[]).
/// Each string in Errors is a CIM-XML embedded instance of Msvm_Error with
/// properties including Message, OwningEntity, PerceivedSeverity, etc.
fn fetch_job_error_ex(wmi: &WMIConnection, job_ref_path: &str) -> Result<String> {
    // Marker struct name MUST equal the WMI class (wmi-rs builds the
    // method-class string from it via struct_name_and_fields).
    #[derive(Deserialize)]
    #[allow(non_camel_case_types, non_snake_case, dead_code)]
    struct Msvm_ConcreteJob {
        __Path: Option<String>,
    }

    let out: GetErrorExOut = wmi
        .exec_instance_method::<Msvm_ConcreteJob, _, _>(
            "GetErrorEx",
            job_ref_path,
            (),
        )
        .map_err(Error::Wmi)?;

    // Pull Errors (array of CIM-XML strings). Extract just the <PROPERTY NAME="Message">
    // value from each -- we don't need to parse the whole thing.
    let errors_var = match out.errors {
        Some(arr) => arr,
        None => return Ok(String::new()),
    };

    let mut lines = Vec::new();
    for v in errors_var {
        if let Variant::String(cim_xml) = v {
            // Dumb substring parse -- no need to pull in an XML lib for one field.
            // Look for `<PROPERTY NAME="Message" TYPE="string"><VALUE>...</VALUE></PROPERTY>`.
            let marker = r#"<PROPERTY NAME="Message""#;
            if let Some(pos) = cim_xml.find(marker) {
                if let Some(vstart) = cim_xml[pos..].find("<VALUE>") {
                    let vabs = pos + vstart + "<VALUE>".len();
                    if let Some(vend) = cim_xml[vabs..].find("</VALUE>") {
                        let msg = &cim_xml[vabs..vabs + vend];
                        lines.push(msg.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">"));
                    }
                }
            } else {
                // No Message tag -- dump the raw XML snippet so we can see what we got.
                lines.push(cim_xml);
            }
        }
    }
    Ok(lines.join("\n"))
}

#[derive(Deserialize, Debug)]
#[allow(non_snake_case)]
struct GetErrorExOut {
    #[serde(rename = "Errors")]
    errors: Option<Vec<Variant>>,
}

/// Poll a job to terminal state, returning Ok(()) on Completed, Err on any
/// failure terminal. Blocks the current thread; call from spawn_blocking in
/// async contexts. `timeout` bounds total wait, not per-poll.
pub(crate) fn wait_for_job(
    wmi: &WMIConnection,
    job_ref_path: &str,
    op_label: &str,
    timeout: Duration,
) -> Result<()> {
    let id = instance_id_from_path(job_ref_path).ok_or_else(|| {
        Error::Other(format!(
            "Could not parse InstanceID from job path: {job_ref_path}"
        ))
    })?;
    debug!("Polling {op_label} job InstanceID={id}");

    let start = Instant::now();
    let mut last_pct: i32 = -1;

    loop {
        // One-row query by InstanceID. If the job already completed and was
        // reaped we'll get zero rows -- treat that as success (WMI providers
        // clean up fast-finishing jobs sometimes before the first poll).
        let query = format!(
            "SELECT InstanceID, JobState, ErrorCode, ErrorDescription, PercentComplete \
             FROM Msvm_ConcreteJob WHERE InstanceID=\"{}\"",
            id.replace('"', "\\\"")
        );
        let rows: Vec<Msvm_ConcreteJob> = wmi.raw_query(&query)?;

        let Some(job) = rows.into_iter().next() else {
            debug!("{op_label} job {id} not found (likely completed and reaped)");
            return Ok(());
        };

        let state = job.job_state.unwrap_or(0);
        let pct = job.percent_complete.unwrap_or(0) as i32;
        if pct != last_pct {
            debug!("{op_label} job {id}: state={state} {pct}%");
            last_pct = pct;
        }

        match state {
            JOB_COMPLETED => return Ok(()),
            JOB_TERMINATED | JOB_KILLED | JOB_EXCEPTION => {
                let msg = job
                    .error_description
                    .clone()
                    .unwrap_or_else(|| format!("job state {state}"));
                let code = job.error_code.unwrap_or(0);
                // The job's ErrorDescription is Hyper-V's useless generic
                // ("failed to add resources"). The detail lives in Msvm_Error
                // objects reachable via GetErrorEx() -- grab those and surface
                // them, because that's the actual "why".
                let detail = fetch_job_error_ex(wmi, job_ref_path).unwrap_or_default();
                warn!("{op_label} job {id} failed: code={code} state={state} msg={msg}");
                if !detail.is_empty() {
                    warn!("{op_label} job {id} GetErrorEx details:\n{detail}");
                }
                let combined = if detail.is_empty() {
                    msg
                } else {
                    format!("{msg} | {detail}")
                };
                return Err(Error::Other(format!(
                    "{op_label} failed (job state {state}, code {code}): {combined}"
                )));
            }
            _ => { /* transitional -- keep polling */ }
        }

        if start.elapsed() > timeout {
            return Err(Error::Timeout {
                op: op_label.to_string(),
                secs: timeout.as_secs(),
            });
        }
        sleep(Duration::from_millis(500));
    }
}
