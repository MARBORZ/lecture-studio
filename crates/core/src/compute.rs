//! Where local models run: "apple" (Metal on Apple Silicon), "cuda" (an NVIDIA GPU, Windows builds with CUDA) or "cpu",
//! with the CPU threads, and why the CPU when it is the CPU. A GPU that fails at runtime is remembered for this session
//! and later plans go straight to the CPU, so a job never fails because of the graphics card.

use std::sync::Mutex;

use serde::Serialize;

use crate::settings::ComputePreference;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Cuda,
    Apple,
    Cpu,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub backend: Backend,
    pub threads: usize,
    pub gpu_name: String,
    /// cpu only: user | no_gpu | gpu_failed
    pub reason: String,
    pub quiet: bool,
}

static FAILED: Mutex<Option<String>> = Mutex::new(None);

pub fn cores() -> usize {
    num_cpus::get_physical().max(1)
}

pub fn logical_cores() -> usize {
    num_cpus::get().max(1)
}

/// The GPU this build can use, if any.
pub fn gpu() -> Option<(Backend, String)> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Some((Backend::Apple, "Apple GPU (Metal)".into()));
    }
    if cfg!(feature = "cuda") {
        let out = std::process::Command::new("nvidia-smi").args(["--query-gpu=name", "--format=csv,noheader"]).output().ok()?;
        let name = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().to_string();
        return (out.status.success() && !name.is_empty()).then_some((Backend::Cuda, name));
    }
    None
}

pub fn plan(preference: ComputePreference, cpu_threads: i64, quiet: bool) -> Plan {
    let default = if quiet { (cores() / 2).max(1) } else { cores() }; // 0 = every physical core, half when quiet
    let threads = (if cpu_threads > 0 { cpu_threads as usize } else { default }).clamp(1, logical_cores());
    let gpu = gpu();
    let failed = FAILED.lock().unwrap().is_some();
    let reason = match (&gpu, preference, failed) {
        (_, ComputePreference::Cpu, _) => "user",
        (None, _, _) => "no_gpu",
        (Some(_), _, true) => "gpu_failed",
        (Some((backend, name)), _, false) => return Plan { backend: *backend, threads, gpu_name: name.clone(), reason: String::new(), quiet },
    };
    Plan { backend: Backend::Cpu, threads, gpu_name: gpu.map(|g| g.1).unwrap_or_default(), reason: reason.into(), quiet }
}

pub fn mark_failed(error: &str) {
    tracing::warn!("GPU failed, the CPU takes over: {error}");
    *FAILED.lock().unwrap() = Some(error.chars().take(300).collect());
}

pub fn failure() -> String {
    FAILED.lock().unwrap().clone().unwrap_or_default()
}
