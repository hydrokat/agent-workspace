//! Host CPU and RAM metrics without shell invocation or unsafe code.

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HostMetrics {
    pub cpu_pct: f32,
    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    pub sampled: bool,
}

impl HostMetrics {
    pub fn ram_pct(&self) -> f32 {
        if self.ram_total_gb <= 0.0 {
            return 0.0;
        }
        ((self.ram_used_gb / self.ram_total_gb) * 100.0).clamp(0.0, 100.0)
    }
}

#[cfg(target_os = "linux")]
pub fn read_proc_cpu() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?.strip_prefix("cpu ")?;
    let vals: Vec<u64> = line
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    if vals.len() < 4 {
        return None;
    }
    let idle = vals[3].saturating_add(vals.get(4).copied().unwrap_or(0));
    let total: u64 = vals.iter().copied().sum();
    Some((idle, total))
}

#[cfg(not(target_os = "linux"))]
pub fn read_proc_cpu() -> Option<(u64, u64)> {
    None
}

#[cfg(target_os = "linux")]
pub fn sample_host(prev_cpu: &mut Option<(u64, u64)>) -> HostMetrics {
    let now_cpu = read_proc_cpu();
    let cpu_pct = match (*prev_cpu, now_cpu) {
        (Some((pi, pt)), Some((ni, nt))) if nt > pt => {
            let d_total = nt - pt;
            let d_idle = ni.saturating_sub(pi);
            (((d_total.saturating_sub(d_idle)) as f32 / d_total as f32) * 100.0).clamp(0.0, 100.0)
        }
        _ => 0.0,
    };
    *prev_cpu = now_cpu;

    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            }
        }
    }
    let gib = 1024.0 * 1024.0;
    let ram_total_gb = total_kb as f32 / gib;
    let ram_used_gb = total_kb.saturating_sub(avail_kb) as f32 / gib;
    HostMetrics {
        cpu_pct,
        ram_used_gb,
        ram_total_gb,
        sampled: total_kb > 0,
    }
}

#[cfg(target_os = "macos")]
pub fn sample_host(_prev_cpu: &mut Option<(u64, u64)>) -> HostMetrics {
    let total_bytes = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);

    let mut page_size = 16384u64;
    let mut used_pages = 0u64;
    if let Ok(out) = std::process::Command::new("vm_stat").output()
        && let Ok(text) = String::from_utf8(out.stdout)
    {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Mach Virtual Memory Statistics:")
                && let Some(num) = rest.split("page size of ").nth(1)
                && let Some(sz) = num.split_whitespace().next()
                && let Ok(parsed) = sz.parse::<u64>()
            {
                page_size = parsed;
            }
            for prefix in [
                "Pages active:",
                "Pages wired down:",
                "Pages occupied by compressor:",
            ] {
                if let Some(rest) = line.strip_prefix(prefix) {
                    let num = rest
                        .trim()
                        .trim_end_matches('.')
                        .parse::<u64>()
                        .unwrap_or(0);
                    used_pages = used_pages.saturating_add(num);
                }
            }
        }
    }

    let cpu_pct = std::process::Command::new("ps")
        .args(["-A", "-o", "%cpu"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|text| {
            let sum: f32 = text
                .lines()
                .skip(1)
                .filter_map(|l| l.trim().parse::<f32>().ok())
                .sum();
            let cores = std::thread::available_parallelism()
                .map(|n| n.get() as f32)
                .unwrap_or(1.0);
            (sum / cores).clamp(0.0, 100.0)
        })
        .unwrap_or(0.0);

    let gib = (1024.0 * 1024.0 * 1024.0) as f32;
    let ram_total_gb = total_bytes as f32 / gib;
    let ram_used_gb = (used_pages.saturating_mul(page_size) as f32 / gib).min(ram_total_gb);
    HostMetrics {
        cpu_pct,
        ram_used_gb,
        ram_total_gb,
        sampled: total_bytes > 0,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn sample_host(_prev_cpu: &mut Option<(u64, u64)>) -> HostMetrics {
    HostMetrics::default()
}
