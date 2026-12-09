//! Resident memory (RSS) and physical footprint sampling.

use crate::error::BenchError;
use std::process::Command;

/// Process memory sample in megabytes (MiB = 1024 * 1024 bytes).
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessMemorySample {
    pub rss_mb: f64,
    pub footprint_mb: Option<f64>,
    pub sampler: String,
}

const MIB: f64 = 1024.0 * 1024.0;

/// Samples the current process's resident memory (RSS) and, on macOS, physical footprint.
pub fn sample_process_memory() -> Result<ProcessMemorySample, BenchError> {
    #[cfg(target_os = "macos")]
    {
        if let Some(sample) = sample_macos_mach_and_rusage() {
            return Ok(sample);
        }
    }

    sample_via_ps()
}

#[cfg(target_os = "macos")]
fn sample_macos_mach_and_rusage() -> Option<ProcessMemorySample> {
    let rss_bytes = mach_resident_size();
    let (rusage_rss, footprint) = proc_rusage_bytes();

    let (rss, sampler) = match (rss_bytes, rusage_rss) {
        (Some(mach_rss), _) => (mach_rss, "mach_task_basic_info"),
        (None, Some(ru_rss)) => (ru_rss, "proc_pid_rusage"),
        (None, None) => return None,
    };

    Some(ProcessMemorySample {
        rss_mb: rss as f64 / MIB,
        footprint_mb: footprint.map(|b| b as f64 / MIB),
        sampler: sampler.to_string(),
    })
}

#[cfg(target_os = "macos")]
fn mach_resident_size() -> Option<u64> {
    use std::mem::{MaybeUninit, size_of};
    let mut info = MaybeUninit::<libc::mach_task_basic_info_data_t>::zeroed();
    let mut count: libc::mach_msg_type_number_t = libc::MACH_TASK_BASIC_INFO_COUNT;
    // SAFETY: `task_info` fills `info` up to `count` natural_t words for `mach_task_self()`.
    #[allow(deprecated)]
    let kr = unsafe {
        libc::task_info(
            libc::mach_task_self(),
            libc::MACH_TASK_BASIC_INFO,
            info.as_mut_ptr().cast::<libc::integer_t>(),
            &mut count,
        )
    };
    if kr != libc::KERN_SUCCESS
        || (count as usize) * size_of::<libc::natural_t>()
            < size_of::<libc::mach_task_basic_info_data_t>()
    {
        return None;
    }
    // SAFETY: `task_info` returned KERN_SUCCESS and populated the full struct.
    let info = unsafe { info.assume_init() };
    Some(info.resident_size)
}

#[cfg(target_os = "macos")]
fn proc_rusage_bytes() -> (Option<u64>, Option<u64>) {
    let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    let pid = std::process::id() as libc::c_int;
    // SAFETY: `proc_pid_rusage` writes `rusage_info_v4` when `RUSAGE_INFO_V4` is passed.
    let rc = unsafe {
        libc::proc_pid_rusage(
            pid,
            libc::RUSAGE_INFO_V4,
            usage.as_mut_ptr().cast::<libc::rusage_info_t>(),
        )
    };
    if rc != 0 {
        return (None, None);
    }
    // SAFETY: `proc_pid_rusage` returned 0.
    let usage = unsafe { usage.assume_init() };
    (Some(usage.ri_resident_size), Some(usage.ri_phys_footprint))
}

fn sample_via_ps() -> Result<ProcessMemorySample, BenchError> {
    let pid = std::process::id().to_string();
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()?;
    if !output.status.success() {
        return Err(BenchError::MemorySample(format!(
            "ps exited with {}",
            output.status
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let kb: f64 = text
        .trim()
        .parse()
        .map_err(|e| BenchError::MemorySample(format!("parse ps rss '{text}': {e}")))?;
    Ok(ProcessMemorySample {
        rss_mb: kb / 1024.0,
        footprint_mb: None,
        sampler: "ps".to_string(),
    })
}
