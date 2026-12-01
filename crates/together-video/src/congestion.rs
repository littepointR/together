// SPDX-License-Identifier: GPL-3.0-only

//! 基于发送队列深度与接收端确认的 AIMD 视频码率控制器。

use std::time::{Duration, Instant};

use crate::wire::VideoFeedbackSpec;

const RAMP_UP_COOLDOWN: Duration = Duration::from_millis(500);
const HIGH_QUEUE_THRESHOLD: u16 = 4;

/// 视频编码目标码率的 AIMD 控制器。
#[derive(Debug, Clone)]
pub struct BitrateController {
    min_bps: u32,
    max_bps: u32,
    current_bps: u32,
    last_adjustment: Option<Instant>,
}

impl BitrateController {
    /// 构造码率控制器并裁剪初始码率到 `[min_bps, max_bps]`。
    pub fn new(initial_bps: u32, min_bps: u32, max_bps: u32) -> Self {
        let min_bps = min_bps.max(100_000);
        let max_bps = max_bps.max(min_bps);
        let current_bps = initial_bps.clamp(min_bps, max_bps);
        Self {
            min_bps,
            max_bps,
            current_bps,
            last_adjustment: None,
        }
    }

    /// 当前目标编码码率（bps）。
    pub fn current_bps(&self) -> u32 {
        self.current_bps
    }

    /// 重置当前目标码率（例如分辨率切换后）。
    pub fn reset(&mut self, bitrate_bps: u32, now: Instant) {
        self.current_bps = bitrate_bps.clamp(self.min_bps, self.max_bps);
        self.last_adjustment = Some(now);
    }

    /// 消费一条远端 `VideoFeedbackSpec`，当需要更新编码器码率（变化幅度 ≥ 10%）时返回 `Some(new_bps)`。
    pub fn on_feedback(&mut self, feedback: &VideoFeedbackSpec, now: Instant) -> Option<u32> {
        let advised = feedback.target_bitrate_bps.clamp(self.min_bps, self.max_bps);

        let candidate = if feedback.queue_depth >= HIGH_QUEUE_THRESHOLD {
            // 乘性回退：取当前 75% 与对端建议值的较小者，快速排空积压。
            let scaled = (u64::from(self.current_bps) * 3 / 4) as u32;
            scaled.min(advised).clamp(self.min_bps, self.max_bps)
        } else if feedback.queue_depth == 0 {
            let ready = self
                .last_adjustment
                .is_none_or(|prev| now.saturating_duration_since(prev) >= RAMP_UP_COOLDOWN);
            if !ready {
                return None;
            }
            let boosted = (u64::from(self.current_bps) * 115 / 100) as u32;
            boosted.min(advised).clamp(self.min_bps, self.max_bps)
        } else {
            // 轻微队列（1..=3）：若对端显式要求降码率则跟进，否则保持稳态。
            if advised < self.current_bps {
                advised
            } else {
                return None;
            }
        };

        if significant_change(self.current_bps, candidate) {
            self.current_bps = candidate;
            self.last_adjustment = Some(now);
            Some(candidate)
        } else {
            None
        }
    }
}

/// 接收端根据观测队列深度与上次码率估算建议发回发送端的目标码率（bps）。
pub fn recommend_bitrate_bps(queue_depth: u16, min_bps: u32, max_bps: u32, current_bps: u32) -> u32 {
    let min_bps = min_bps.max(100_000);
    let max_bps = max_bps.max(min_bps);
    let current = current_bps.clamp(min_bps, max_bps);
    if queue_depth >= HIGH_QUEUE_THRESHOLD {
        ((u64::from(current) * 3) / 4).clamp(u64::from(min_bps), u64::from(max_bps)) as u32
    } else if queue_depth == 0 {
        ((u64::from(current) * 115) / 100).clamp(u64::from(min_bps), u64::from(max_bps)) as u32
    } else {
        current
    }
}

fn significant_change(old_bps: u32, new_bps: u32) -> bool {
    if old_bps == new_bps {
        return false;
    }
    let delta = old_bps.abs_diff(new_bps);
    u64::from(delta) * 10 >= u64::from(old_bps)
}
