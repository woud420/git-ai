use super::command_capture::run_command_capture;
use std::env;
#[cfg(target_os = "linux")]
use std::fs;

#[derive(Default)]
pub(super) struct PlatformInfo {
    pub(super) kernel: Option<String>,
    pub(super) hostname: Option<String>,
}

pub(super) fn collect_platform_info() -> PlatformInfo {
    PlatformInfo {
        kernel: collect_kernel_details(),
        hostname: collect_hostname(),
    }
}

fn collect_kernel_details() -> Option<String> {
    #[cfg(unix)]
    {
        run_command_capture("uname", &["-srm"]).ok()
    }
    #[cfg(windows)]
    {
        run_command_capture("cmd", &["/C", "ver"]).ok()
    }
}

fn collect_hostname() -> Option<String> {
    if let Ok(hostname) = env::var("HOSTNAME")
        && !hostname.trim().is_empty()
    {
        return Some(hostname);
    }

    if let Ok(hostname) = env::var("COMPUTERNAME")
        && !hostname.trim().is_empty()
    {
        return Some(hostname);
    }

    run_command_capture("hostname", &[]).ok()
}

#[derive(Default)]
pub(super) struct HardwareInfo {
    pub(super) cpu_model: Option<String>,
    pub(super) physical_cores: Option<usize>,
    pub(super) logical_cores: Option<usize>,
    pub(super) total_memory_bytes: Option<u64>,
}

pub(super) fn collect_hardware_info() -> HardwareInfo {
    let mut info = HardwareInfo {
        logical_cores: std::thread::available_parallelism()
            .ok()
            .map(std::num::NonZeroUsize::get),
        ..HardwareInfo::default()
    };

    #[cfg(target_os = "macos")]
    {
        info.cpu_model = run_command_capture("sysctl", &["-n", "machdep.cpu.brand_string"]).ok();
        info.physical_cores = run_command_capture("sysctl", &["-n", "hw.physicalcpu"])
            .ok()
            .and_then(|s| s.parse::<usize>().ok());
        info.logical_cores = run_command_capture("sysctl", &["-n", "hw.logicalcpu"])
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .or(info.logical_cores);
        info.total_memory_bytes = run_command_capture("sysctl", &["-n", "hw.memsize"])
            .ok()
            .and_then(|s| s.parse::<u64>().ok());
    }

    #[cfg(target_os = "linux")]
    {
        info.cpu_model = read_linux_cpu_model();
        info.total_memory_bytes = read_linux_total_memory();
    }

    #[cfg(windows)]
    {
        info.cpu_model = run_command_capture(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "(Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name)",
            ],
        )
        .ok()
        .filter(|s| !s.trim().is_empty());

        info.physical_cores = run_command_capture(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "(Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty NumberOfCores)",
            ],
        )
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok());

        info.total_memory_bytes = run_command_capture(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "(Get-CimInstance Win32_ComputerSystem | Select-Object -ExpandProperty TotalPhysicalMemory)",
            ],
        )
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok());
    }

    info
}

#[cfg(target_os = "linux")]
fn read_linux_cpu_model() -> Option<String> {
    let cpuinfo = fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in cpuinfo.lines() {
        if let Some((_, value)) = line.split_once(':')
            && line.starts_with("model name")
        {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn read_linux_total_memory() -> Option<u64> {
    let meminfo = fs::read_to_string("/proc/meminfo").ok()?;
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

pub(super) fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{:.2} {} ({} bytes)", value, UNITS[unit], bytes)
}
