// SPDX-License-Identifier: GPL-3.0-only

use serde::Serialize;

#[derive(Debug, Clone)]
pub struct FrameTimes {
    pub display_ns: u64,
    pub received_ns: u64,
    pub submit_ns: Option<u64>,
    pub encoded_ns: Option<u64>,
    pub decoded_ns: Option<u64>,
    pub rendered_ns: Option<u64>,
    pub bytes: usize,
    pub keyframe: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LatencyStats {
    pub count: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

impl LatencyStats {
    pub fn from_ns(samples: &mut [u64]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        samples.sort_unstable();
        let n = samples.len();
        let to_ms = |v: u64| (v as f64) / 1_000_000.0;
        let pick = |pct: usize| -> f64 {
            let idx = (pct * n).div_ceil(100).saturating_sub(1).min(n - 1);
            to_ms(samples[idx])
        };
        Some(Self {
            count: n,
            p50_ms: pick(50),
            p95_ms: pick(95),
            p99_ms: pick(99),
            max_ms: to_ms(samples[n - 1]),
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LatencyBreakdown {
    pub capture: Option<LatencyStats>,
    pub queue: Option<LatencyStats>,
    pub encode: Option<LatencyStats>,
    pub decode: Option<LatencyStats>,
    pub pipeline: Option<LatencyStats>,
    pub total: Option<LatencyStats>,
    pub render_enqueue: Option<LatencyStats>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoopbackReport {
    pub source: String,
    pub width: u32,
    pub height: u32,
    pub target_fps: u32,
    pub target_bitrate_bps: u32,
    pub duration_secs: u64,
    pub measured_secs: f64,
    pub windowed: bool,
    pub source_frames: u64,
    pub dropped_before_encode: u64,
    pub encoded_frames: u64,
    pub decoded_frames: u64,
    pub rendered_frames: u64,
    pub window_frames_enqueued: u64,
    pub drop_ratio: f64,
    pub effective_fps: f64,
    pub avg_bitrate_mbps: f64,
    pub keyframe_count: u64,
    pub hardware_encoder: bool,
    pub rss_start_mb: Option<f64>,
    pub rss_end_mb: Option<f64>,
    pub rss_growth_mb: Option<f64>,
    pub latency_ms: LatencyBreakdown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_percentiles_match_spec() {
        let mut samples: Vec<u64> = (1..=100).map(|i| i * 1_000_000).collect();
        let stats = LatencyStats::from_ns(&mut samples).expect("non-empty");
        assert_eq!(stats.count, 100);
        assert!((stats.p50_ms - 50.0).abs() < 1e-9);
        assert!((stats.p95_ms - 95.0).abs() < 1e-9);
        assert!((stats.p99_ms - 99.0).abs() < 1e-9);
        assert!((stats.max_ms - 100.0).abs() < 1e-9);
    }
}
