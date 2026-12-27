//! Non-blocking host CPU and RAM telemetry sampled on a background thread.

use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use crate::telemetry::HostMetrics;

pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

pub fn ascii_bar(pct: f32, width: usize) -> String {
    let clamped = pct.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * width as f32).round() as usize;
    let filled = filled.min(width);
    format!("[{}{}]", "█".repeat(filled), "░".repeat(width - filled))
}

#[derive(Clone)]
pub struct TelemetrySampler {
    latest: Arc<Mutex<HostMetrics>>,
}

impl Default for TelemetrySampler {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetrySampler {
    pub fn new() -> Self {
        Self {
            latest: Arc::new(Mutex::new(HostMetrics::default())),
        }
    }

    pub fn snapshot(&self) -> HostMetrics {
        self.latest
            .lock()
            .map(|guard| *guard)
            .unwrap_or_default()
    }

    pub fn spawn_background(&self) {
        let target = self.latest.clone();
        let _ = std::thread::Builder::new()
            .name("foundry-telemetry".into())
            .spawn(move || {
                let mut prev_cpu = crate::telemetry::read_proc_cpu();
                loop {
                    let metrics = crate::telemetry::sample_host(&mut prev_cpu);
                    if let Ok(mut guard) = target.lock() {
                        *guard = metrics;
                    }
                    std::thread::sleep(SAMPLE_INTERVAL);
                }
            });
    }
}
