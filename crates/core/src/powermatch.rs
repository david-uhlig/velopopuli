//! Power matching: makes an ERG target hold on the power meter's scale rather than the trainer's.
//!
//! In ERG mode the trainer holds the target by its own measurement, while the ride shows and
//! records the power meter. When the two disagree, a 200 W target reads as, say, 190 W. The
//! matcher learns how many trainer watts make one power-meter watt, from both readings averaged
//! over a window, and the target sent to the trainer is scaled by that ratio.
//!
//! The ratio is a property of the two sensors, not of the target, so scaling the target doesn't
//! feed back into what is learned. It still moves slowly and within limits, so a bad stretch of
//! readings can't swing the trainer far.

use std::collections::VecDeque;

/// Seconds of readings, one a second, averaged into an estimate.
pub const WINDOW: usize = 20;
/// Both readings must be at least this, in watts, to count: coasting and soft-pedalling are noisy.
pub const MIN_W: f64 = 50.0;
/// Below this cadence, when it is known, the rider is coasting or stopping.
pub const MIN_CADENCE: f64 = 40.0;
/// Seconds to ignore after the target changes, while the trainer and the meter catch up at different speeds.
pub const SETTLE_S: f64 = 6.0;
/// A target change of more than this fraction starts a settle.
pub const TARGET_CHANGE: f64 = 0.05;
/// Most the ratio moves per accepted reading.
pub const MAX_STEP: f64 = 0.005;
/// The ratio stays within these limits.
pub const MIN_RATIO: f64 = 0.8;
pub const MAX_RATIO: f64 = 1.25;
/// A single reading further apart than this (trainer / meter) is a glitch, not a calibration.
const OUTLIER: (f64, f64) = (0.5, 2.0);
/// A gap this long without a usable reading starts the window afresh (the ratio is kept).
pub const GAP_S: f64 = 15.0;

/// One second's readings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatchSample {
    /// Seconds since the ride began.
    pub t: f64,
    pub meter: f64,
    pub trainer: f64,
    pub cadence: Option<f64>,
    /// The ERG target before matching; `None` when the trainer follows the gradient.
    pub target: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct PowerMatcher {
    ratio: f64,
    window: VecDeque<(f64, f64)>,
    last_t: Option<f64>,
    last_used_t: Option<f64>,
    last_target: Option<f64>,
    settle_until: f64,
    updates: u32,
}

impl Default for PowerMatcher {
    fn default() -> Self {
        Self { ratio: 1.0, window: VecDeque::with_capacity(WINDOW), last_t: None, last_used_t: None, last_target: None, settle_until: f64::NEG_INFINITY, updates: 0 }
    }
}

impl PowerMatcher {
    /// Takes one second's readings. Readings closer together than a second are ignored.
    pub fn step(&mut self, s: &MatchSample) {
        if self.last_t.is_some_and(|t| s.t - t < 0.9) {
            return;
        }
        self.last_t = Some(s.t);

        if target_changed(self.last_target, s.target) {
            self.settle_until = s.t + SETTLE_S;
        }
        self.last_target = s.target;

        let usable = s.meter.is_finite()
            && s.trainer.is_finite()
            && s.meter >= MIN_W
            && s.trainer >= MIN_W
            && s.cadence.is_none_or(|c| c >= MIN_CADENCE)
            && (OUTLIER.0..=OUTLIER.1).contains(&(s.trainer / s.meter))
            && s.t >= self.settle_until;
        if !usable {
            return;
        }
        if self.last_used_t.is_some_and(|t| s.t - t > GAP_S) {
            self.window.clear();
        }
        self.last_used_t = Some(s.t);

        if self.window.len() == WINDOW {
            self.window.pop_front();
        }
        self.window.push_back((s.meter, s.trainer));
        if self.window.len() < WINDOW {
            return;
        }
        // A ratio of sums, not a mean of ratios: one low reading can't pull it far.
        let (meter, trainer) = self.window.iter().fold((0.0, 0.0), |(m, t), (wm, wt)| (m + wm, t + wt));
        let estimate = (trainer / meter).clamp(MIN_RATIO, MAX_RATIO);
        self.ratio = (self.ratio + (estimate - self.ratio).clamp(-MAX_STEP, MAX_STEP)).clamp(MIN_RATIO, MAX_RATIO);
        self.updates += 1;
    }

    /// Trainer watts per power-meter watt; 1.0 until something is learned.
    pub fn ratio(&self) -> f64 {
        self.ratio
    }

    /// True once a full window has been averaged at least once.
    pub fn learned(&self) -> bool {
        self.updates > 0
    }

    /// The target to send the trainer so the power meter reads `target`.
    pub fn apply(&self, target: f64) -> f64 {
        target * self.ratio
    }
}

fn target_changed(before: Option<f64>, now: Option<f64>) -> bool {
    match (before, now) {
        (Some(a), Some(b)) => (b - a).abs() > TARGET_CHANGE * a.abs().max(1.0),
        (None, None) => false,
        _ => true,
    }
}
