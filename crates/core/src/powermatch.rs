//! Power matching: makes an ERG target hold on the power meter's scale rather than the trainer's.
//!
//! In ERG mode the trainer holds the target by its own measurement, while the ride shows and
//! records the power meter. When the two disagree, a 200 W target reads as, say, 190 W. The
//! matcher learns the line `trainer_w = offset + slope × meter_w` from paired readings, and the
//! target sent to the trainer is that line applied to the target.
//!
//! The offset is learned first. The slope is held near 1 and only moves when readings across a
//! range of powers support it. Learning runs all ride, so the line follows drift as it happens.

use serde::{Deserialize, Serialize};

/// Both readings must be at least this, in watts, to count: coasting and soft-pedalling are noisy.
pub const MIN_W: f64 = 50.0;
/// Below this cadence, when it is known, the rider is coasting or stopping.
pub const MIN_CADENCE: f64 = 40.0;
/// Seconds to ignore after the target changes, while the trainer and the meter catch up at different speeds.
pub const SETTLE_S: f64 = 6.0;
/// A target change of more than this fraction starts a settle.
pub const TARGET_CHANGE: f64 = 0.05;
/// A reading whose trainer / meter ratio falls outside this range is a glitch, not a calibration.
const OUTLIER: (f64, f64) = (0.5, 2.0);
/// Accepted seconds averaged into one observation.
pub const BLOCK: usize = 10;
/// A gap this long between accepted seconds starts the block afresh.
pub const BLOCK_GAP_S: f64 = 3.0;
/// The slope turns about this power, so the offset is the difference here.
pub const PIVOT_W: f64 = 200.0;
/// Slope state is watts of difference per this many watts from the pivot.
const SLOPE_UNIT_W: f64 = 100.0;
/// Starting variance of the level (W²): about 10 W.
const P0_LEVEL: f64 = 100.0;
/// Starting variance of the slope state: about 1 % of slope.
const P0_SLOPE: f64 = 1.0;
/// Starting variance of the level when resuming a saved relation (W²): about 5 W.
const P_RESUME_LEVEL: f64 = 25.0;
/// Starting variance of the slope state when resuming a saved relation: about 0.7 % of slope.
const P_RESUME_SLOPE: f64 = 0.5;
/// Variance the level may drift by per observation (W²). Large enough to follow a warm-up:
/// on a real ride the difference shrank by 2.5 W a minute.
const Q_LEVEL: f64 = 0.5;
/// Variance the slope state may drift by per observation.
const Q_SLOPE: f64 = 0.002;
/// Noise variance of one block's mean difference (W²).
const R_BLOCK: f64 = 9.0;
/// Most the difference at the pivot can be, and so the most the fixed offset can be, in watts.
pub const MAX_LEVEL_W: f64 = 40.0;
/// The slope stays within these limits.
pub const MIN_SLOPE: f64 = 0.85;
pub const MAX_SLOPE: f64 = 1.15;

/// trainer_w = offset + slope × meter_w
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Relation {
    /// Trainer watts above the power meter's, at zero.
    pub offset: f64,
    /// Trainer watts per power-meter watt.
    pub slope: f64,
}

impl Relation {
    pub const IDENTITY: Relation = Relation { offset: 0.0, slope: 1.0 };

    /// The trainer's watts for a power-meter reading (never below 0).
    pub fn trainer_for(&self, meter_w: f64) -> f64 {
        (self.offset + self.slope * meter_w).max(0.0)
    }
}

/// How ERG targets are put on the power meter's scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchMode {
    /// Targets go to the trainer as they are.
    #[default]
    Off,
    /// The learned relation is applied to each target.
    Auto,
    /// A fixed number of watts is added to each target.
    Fixed,
}

impl MatchMode {
    /// The name used in the diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            MatchMode::Off => "off",
            MatchMode::Auto => "auto",
            MatchMode::Fixed => "fixed",
        }
    }
}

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

/// Learns the trainer-to-meter relation from paired readings with a small Kalman filter.
///
/// The state is the level `d` and tilt `e` of `trainer − meter = d + e·x`, where
/// `x = (meter − PIVOT_W) / SLOPE_UNIT_W`. The slope and offset are read back from them.
#[derive(Debug, Clone)]
pub struct PowerMatcher {
    /// Difference at the pivot, in watts.
    level: f64,
    /// Change in difference per `SLOPE_UNIT_W` watts from the pivot.
    tilt: f64,
    /// Covariance of the state: `p00` and `p11` are the variances, `p01` the covariance.
    p00: f64,
    p01: f64,
    p11: f64,
    /// The last second seen, so readings less than a second apart count once.
    last_t: Option<f64>,
    last_target: Option<f64>,
    settle_until: f64,
    /// The block being averaged, and the last second that was used in it.
    block_meter: f64,
    block_trainer: f64,
    block_n: usize,
    last_used_t: Option<f64>,
    observations: u32,
}

impl Default for PowerMatcher {
    fn default() -> Self {
        Self {
            level: 0.0,
            tilt: 0.0,
            p00: P0_LEVEL,
            p01: 0.0,
            p11: P0_SLOPE,
            last_t: None,
            last_target: None,
            settle_until: f64::NEG_INFINITY,
            block_meter: 0.0,
            block_trainer: 0.0,
            block_n: 0,
            last_used_t: None,
            observations: 0,
        }
    }
}

impl PowerMatcher {
    /// A matcher that starts from a saved relation, trusted more than the default prior.
    /// A relation with non-finite values starts from the identity.
    pub fn resume(r: Relation) -> Self {
        let r = if r.offset.is_finite() && r.slope.is_finite() { r } else { Relation::IDENTITY };
        let tilt = (r.slope - 1.0) * SLOPE_UNIT_W;
        let level = r.offset + tilt * PIVOT_W / SLOPE_UNIT_W;
        let mut m = Self { level, tilt, p00: P_RESUME_LEVEL, p11: P_RESUME_SLOPE, ..Self::default() };
        m.clamp();
        m
    }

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
        if self.last_used_t.is_some_and(|t| s.t - t > BLOCK_GAP_S) {
            self.block_meter = 0.0;
            self.block_trainer = 0.0;
            self.block_n = 0;
        }
        self.last_used_t = Some(s.t);

        self.block_meter += s.meter;
        self.block_trainer += s.trainer;
        self.block_n += 1;
        if self.block_n == BLOCK {
            let (meter, trainer) = (self.block_meter / BLOCK as f64, self.block_trainer / BLOCK as f64);
            self.block_meter = 0.0;
            self.block_trainer = 0.0;
            self.block_n = 0;
            self.observe(meter, trainer);
        }
    }

    /// Kalman update from one block's mean readings.
    fn observe(&mut self, meter: f64, trainer: f64) {
        let x = (meter - PIVOT_W) / SLOPE_UNIT_W;
        let y = trainer - meter;
        // Predict: the relation drifts as a random walk.
        self.p00 += Q_LEVEL;
        self.p11 += Q_SLOPE;
        // Update: `h` is the row (1, x), so these are P·hᵀ and the innovation variance.
        let h0 = self.p00 + x * self.p01;
        let h1 = self.p01 + x * self.p11;
        let s = h0 + x * h1 + R_BLOCK;
        let (k0, k1) = (h0 / s, h1 / s);
        let r = y - (self.level + self.tilt * x);
        self.level += k0 * r;
        self.tilt += k1 * r;
        self.p00 -= k0 * h0;
        self.p01 -= k0 * h1;
        self.p11 -= k1 * h1;
        self.clamp();
        self.observations += 1;
    }

    fn clamp(&mut self) {
        self.level = self.level.clamp(-MAX_LEVEL_W, MAX_LEVEL_W);
        self.tilt = self.tilt.clamp((MIN_SLOPE - 1.0) * SLOPE_UNIT_W, (MAX_SLOPE - 1.0) * SLOPE_UNIT_W);
    }

    /// The learned line; the identity until something is learned.
    pub fn relation(&self) -> Relation {
        Relation { offset: self.level - self.tilt * PIVOT_W / SLOPE_UNIT_W, slope: 1.0 + self.tilt / SLOPE_UNIT_W }
    }

    /// How many blocks have been learned from.
    pub fn observations(&self) -> u32 {
        self.observations
    }

    /// True once a block has been learned from.
    pub fn learned(&self) -> bool {
        self.observations > 0
    }
}

/// The watts to send the trainer so the power meter reads `target`. Unchanged when the meter
/// isn't reporting (the ride then shows the trainer's power) or matching is off.
pub fn erg_to_send(mode: MatchMode, fixed_w: f64, learned: Relation, meter_reporting: bool, target: f64) -> f64 {
    if !meter_reporting {
        return target;
    }
    match mode {
        MatchMode::Off => target,
        MatchMode::Auto => learned.trainer_for(target),
        MatchMode::Fixed => {
            let fixed = if fixed_w.is_finite() { fixed_w.clamp(-MAX_LEVEL_W, MAX_LEVEL_W) } else { 0.0 };
            (target + fixed).max(0.0)
        }
    }
}

fn target_changed(before: Option<f64>, now: Option<f64>) -> bool {
    match (before, now) {
        (Some(a), Some(b)) => (b - a).abs() > TARGET_CHANGE * a.abs().max(1.0),
        (None, None) => false,
        _ => true,
    }
}
