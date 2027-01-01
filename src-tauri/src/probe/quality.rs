//! 本地选路模型。每次物理首试计入一个样本，成本单位为毫秒。
//! HTTPS 观测不能证明 UDP 可用。
use super::table::{NodeProbe, RELIABILITY_HALF_LIFE_MS, SPEED_WEIGHT_MAX_AGE_MS};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    #[default]
    Adaptive,
    Legacy,
    Shadow,
    Interactive,
    Download,
    Realtime,
}

#[derive(Clone, Debug, Default)]
pub struct Evidence {
    pub light_ok: Option<i64>,
    pub main_ok: Option<i64>,
    pub application_ok: Option<i64>,
    pub application_failed: Option<i64>,
    pub retries: u64,
    pub rescued: u64,
    pub light_failed: Option<i64>,
    pub endpoint: String,
    pub source: Option<String>,
    pub fingerprint: u64,
    pub measurement: u64,
    pub suspect: u32,
    success: f64,
    failure: f64,
    last: Option<i64>,
    errors: VecDeque<i64>,
    brier: f64,
    trials: u64,
}

const WINDOW_MS: i64 = 600_000;
const TOGETHER_MS: i64 = 10_000;
const PRIOR: f64 = 0.95;
const PRIOR_WEIGHT: f64 = 6.0;
const MIN_EFFECTIVE_TRIALS: f64 = 3.0;
const RECOVERY_MS: f64 = 5_000.0;

impl Evidence {
    fn decay(&self, now: i64) -> f64 {
        0.5_f64.powf(
            now.saturating_sub(self.last.unwrap_or(now)).max(0) as f64
                / RELIABILITY_HALF_LIFE_MS as f64,
        )
    }

    pub fn probability(&self, now: i64) -> f64 {
        let d = self.decay(now);
        (PRIOR * PRIOR_WEIGHT + d * self.success)
            / (PRIOR_WEIGHT + d * (self.success + self.failure))
    }

    pub fn observe(&mut self, ok: bool, now: i64) {
        let d = self.decay(now);
        let outcome = u8::from(ok) as f64;
        self.brier += (self.probability(now) - outcome).powi(2);
        self.trials += 1;
        self.success = self.success * d + outcome;
        self.failure = self.failure * d + (1.0 - outcome);
        self.last = Some(now);
        if !ok {
            if self.errors.len() == 12 {
                self.errors.pop_front();
            }
            self.errors.push_back(now);
        }
    }

    pub fn calibration(&self) -> (u64, f64) {
        (self.trials, self.brier / self.trials.max(1) as f64)
    }

    fn overlap(&self, other: &Self, now: i64) -> u32 {
        self.errors
            .iter()
            .filter(|a| {
                now - **a <= WINDOW_MS
                    && other.errors.iter().any(|b| (**a - *b).abs() <= TOGETHER_MS)
            })
            .count()
            .min(3) as u32
    }

    pub fn shared_risk(&self, other: &Self, now: i64) -> u32 {
        let same_entry = !self.endpoint.is_empty() && self.endpoint == other.endpoint;
        let same_source = self.source.is_some() && self.source == other.source;
        900 * same_entry as u32 + 120 * same_source as u32 + 320 * self.overlap(other, now)
    }
}

impl Profile {
    // 新旧节点使用相同基准，避免因先验失败率引入固定惩罚。
    fn adaptive_cost(n: &NodeProbe, rtt: u16, base: u16, now: i64) -> u16 {
        let e = &n.evidence;
        let decay = e.decay(now);
        let effective = (e.success + e.failure) * decay;
        let extra = effective - MIN_EFFECTIVE_TRIALS;
        if extra <= 0.0 {
            return base;
        }
        let weight = extra / (extra + PRIOR_WEIGHT);
        // 扣除原评分中已有的可靠性惩罚。
        let risk = ((PRIOR - e.probability(now)) * RECOVERY_MS
            - f64::from(n.reliability_penalty_ms(now)))
        .max(0.);
        // 根据衰减后的成功次数缩短采样窗口，不让单次极端延迟主导小样本。
        let count = n.rtt_samples.len().min((e.success * decay).ceil() as usize);
        let tail = if count >= 4 {
            let mut recent = n.rtt_samples[n.rtt_samples.len() - count..].to_vec();
            let i = (count * 95).div_ceil(100).min(count - 1) - 1;
            recent.select_nth_unstable(i).1.saturating_sub(rtt)
        } else {
            0
        };
        base.saturating_add(((risk + f64::from(tail)) * weight).round() as u16)
    }

    pub fn cost(self, n: &NodeProbe, rtt: u16, base: u16, now: i64) -> u16 {
        if self == Self::Adaptive {
            return Self::adaptive_cost(n, rtt, base, now);
        }
        if matches!(self, Self::Legacy | Self::Shadow) {
            return base;
        }
        let mut samples = n.rtt_samples.clone();
        samples.sort_unstable();
        let p95 = samples
            .get((samples.len() * 95).div_ceil(100).saturating_sub(1))
            .copied()
            .unwrap_or(rtt)
            .max(rtt);
        let jitter = p95.saturating_sub(rtt) as f64;
        let time = match self {
            Self::Download => {
                let age = now.saturating_sub(n.speed_tested_at.unwrap_or(0)).max(0);
                let confidence = (1.0 - age as f64 / SPEED_WEIGHT_MAX_AGE_MS as f64).max(0.);
                // 用 1 MiB 对象估计耗时，过期测速向 10 Mbit/s 收敛。
                let neutral = 1_250_000.0;
                let speed = n
                    .download_bps
                    .filter(|s| *s > 0)
                    .map_or(neutral, |s| s as f64 * 0.8);
                rtt as f64
                    + 1_048_576_000.0 / (neutral + (speed - neutral) * confidence).max(32_000.)
            }
            Self::Realtime => rtt as f64 + 2.0 * jitter,
            _ => p95 as f64,
        };
        let p = n.evidence.probability(now);
        let recovery = if self == Self::Realtime {
            8_000.
        } else {
            RECOVERY_MS
        };
        // 首试失败后仍需通过备用节点完成传输。
        (time + (1.0 - p) * recovery)
            .round()
            .clamp(1., u16::MAX as f64) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adaptive_uses_recent_evidence_without_a_cold_start_penalty() {
        let mut node = NodeProbe::new("A", 0);
        let cost = |n: &NodeProbe, now| Profile::default().cost(n, 50, 75, now);
        assert_eq!(Profile::default(), Profile::Adaptive);
        assert_eq!(cost(&node, 0), 75);
        for _ in 0..3 {
            node.evidence.observe(true, 0);
        }
        node.rtt_samples = vec![50, 900, 50];
        assert_eq!(cost(&node, 0), 75);
        node.evidence.observe(true, 0);
        node.rtt_samples.push(50);
        assert_eq!(cost(&node, 0), 75);
        node.evidence.observe(true, 0);
        node.rtt_samples.push(900);
        assert!(cost(&node, 0) > 150);
        node.rtt_samples.fill(50);
        node.evidence.observe(false, 0);
        assert!(cost(&node, 0) > 150);
        assert_eq!(cost(&node, 2 * RELIABILITY_HALF_LIFE_MS), 75);
    }

    #[test]
    fn decays_and_scores_out_of_sample() {
        let mut e = Evidence::default();
        e.observe(false, 10);
        assert!(e.probability(10) < PRIOR);
        assert!(e.probability(10 + RELIABILITY_HALF_LIFE_MS) > e.probability(10));
        assert_eq!(e.calibration().0, 1);
        assert!((e.calibration().1 - PRIOR * PRIOR).abs() < 1e-12);
        let mut b = Evidence::default();
        b.observe(false, 100);
        assert!(e.shared_risk(&b, 101) > e.shared_risk(&b, WINDOW_MS + 101));
    }

    #[test]
    fn profiles_trade_bandwidth_for_latency_only_on_download() {
        let mut a = NodeProbe::new("a", 100);
        let mut b = NodeProbe::new("b", 100);
        a.download_bps = Some(500_000);
        b.download_bps = Some(10_000_000);
        a.speed_tested_at = Some(100);
        b.speed_tested_at = Some(100);
        let wins = |p: Profile| p.cost(&a, 100, 100, 100) < p.cost(&b, 200, 200, 100);
        assert!(wins(Profile::Interactive));
        assert!(!wins(Profile::Download));
        assert!(wins(Profile::Realtime));
        a.rtt_samples = vec![100, 100, 500];
        assert!(
            Profile::Realtime.cost(&a, 100, 100, 100) > Profile::Realtime.cost(&b, 200, 200, 100)
        );
    }
}
