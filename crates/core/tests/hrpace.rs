//! Heart-rate pacing against a simulated heart and rider.

use std::collections::VecDeque;

use velopopuli_core::fit::FitSample;
use velopopuli_core::hrpace::{summarize, HrPacer, PaceConfig, PaceInput, PaceOutput, PaceSample, PaceState, PaceWarning};

fn cfg() -> PaceConfig {
    PaceConfig { low: 135.0, high: 145.0, min_w: 100.0, max_w: 262.5, warmup_s: 600.0, ftp: 250.0, max_hr: 190.0 }
}

/// A heart that answers power after a dead time with a first-order lag, plus optional slow drift.
struct Heart {
    rest: f64,
    k: f64,
    tau: f64,
    dead_s: usize,
    drift_per_min: f64,
    drift_from: f64,
    hr: f64,
    queue: VecDeque<f64>,
}

impl Heart {
    fn new(tau: f64) -> Self {
        Heart { rest: 60.0, k: 0.4, tau, dead_s: 15, drift_per_min: 0.0, drift_from: 600.0, hr: 65.0, queue: VecDeque::new() }
    }

    /// One second with the rider producing `power`; returns the true heart rate.
    fn tick(&mut self, t: f64, power: f64) -> f64 {
        self.queue.push_back(power);
        if self.queue.len() > self.dead_s + 1 {
            self.queue.pop_front();
        }
        let target = self.rest + self.k * self.queue[0] + self.drift_per_min * (t - self.drift_from).max(0.0) / 60.0;
        self.hr += (target - self.hr) * (1.0 - (-1.0 / self.tau).exp());
        self.hr
    }
}

/// Repeatable strap noise of up to ±1 bpm.
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

enum HrSignal {
    Heart,
    Missing,
    Value(f64),
}

/// What the rider and strap do in one second; scripts change the defaults.
struct Tick {
    power: f64,
    cadence: Option<f64>,
    paused: bool,
    hr: HrSignal,
    /// Added to the strap reading only, so the true heart rate is unchanged.
    hr_offset: f64,
}

struct Sample {
    t: f64,
    hr: f64,
    out: PaceOutput,
}

/// Rides `secs` seconds at 1 Hz. By default the rider holds the commanded watts at 90 rpm.
fn ride(mut cfg: PaceConfig, mut heart: Heart, warm_up: bool, start_w: f64, secs: usize, mut script: impl FnMut(f64, &mut PaceConfig, &mut Tick)) -> Vec<Sample> {
    let mut pacer = HrPacer::new(&cfg, start_w, warm_up);
    let mut watts = if warm_up { 0.5 * cfg.ftp } else { start_w.min(cfg.max_w).max(cfg.min_w) };
    let mut noise = Noise(12345);
    let mut log = Vec::with_capacity(secs);
    for i in 0..secs {
        let t = i as f64;
        let mut tick = Tick { power: watts, cadence: Some(90.0), paused: false, hr: HrSignal::Heart, hr_offset: 0.0 };
        script(t, &mut cfg, &mut tick);
        let true_hr = heart.tick(t, tick.power);
        let n = noise.next();
        let hr = match tick.hr {
            HrSignal::Heart => Some(true_hr + n + tick.hr_offset),
            HrSignal::Missing => None,
            HrSignal::Value(v) => Some(v),
        };
        let out = pacer.step(&cfg, PaceInput { t, hr, power: tick.power, cadence: tick.cadence, paused: tick.paused });
        watts = out.watts;
        log.push(Sample { t, hr: true_hr, out });
    }
    log
}

fn settled(_: f64, _: &mut PaceConfig, _: &mut Tick) {}

/// Sample summary for assertion messages.
fn at(s: &Sample) -> String {
    format!("t={} hr={:.1} watts={:.1} state={:?} warning={:?}", s.t, s.hr, s.out.watts, s.out.state, s.out.warning)
}

/// Asserts that watts never rise between consecutive samples in `log[a..b]`.
fn no_increase(log: &[Sample], a: usize, b: usize) {
    for w in log[a..b].windows(2) {
        assert!(w[1].out.watts <= w[0].out.watts + 1e-9, "watts rose: {}", at(&w[1]));
    }
}

/// Largest minus smallest watts in `log`.
fn watts_span(log: &[Sample]) -> f64 {
    let hi = log.iter().map(|s| s.out.watts).fold(f64::NEG_INFINITY, f64::max);
    let lo = log.iter().map(|s| s.out.watts).fold(f64::INFINITY, f64::min);
    hi - lo
}

#[test]
fn warm_up_reaches_the_band_without_overshooting() {
    for tau in [30.0, 60.0, 90.0] {
        let log = ride(cfg(), Heart::new(tau), true, 0.0, 1800, settled);
        assert_eq!(log[0].out.watts, 125.0, "tau {tau}: {}", at(&log[0]));
        assert_eq!(log[0].out.state, PaceState::WarmUp, "tau {tau}: {}", at(&log[0]));
        for s in log.iter().filter(|s| s.out.state == PaceState::WarmUp) {
            assert!(s.out.watts <= 0.775 * 250.0 + 1e-9, "tau {tau}: warm-up overshot: {}", at(s));
        }
        let first = log.iter().find(|s| s.out.state != PaceState::WarmUp).unwrap();
        assert!(first.t <= 601.0, "tau {tau}: still warming up: {}", at(first));
        assert!(log[..=900].iter().any(|s| s.hr >= 135.0), "tau {tau}: no hr >= 135 by t=900: {}", at(&log[900]));
        let hottest = log.iter().max_by(|a, b| a.hr.total_cmp(&b.hr)).unwrap();
        assert!(hottest.hr <= 148.0, "tau {tau}: overshoot: {}", at(hottest));
    }
}

#[test]
fn holds_the_band_once_settled() {
    for tau in [30.0, 60.0, 90.0] {
        let log = ride(cfg(), Heart::new(tau), true, 0.0, 2700, settled);
        for s in &log[1500..2700] {
            assert!((135.0..=145.0).contains(&s.hr), "tau {tau}: out of band: {}", at(s));
            assert_eq!(s.out.warning, None, "tau {tau}: {}", at(s));
            assert!(matches!(s.out.state, PaceState::Holding | PaceState::Raising | PaceState::Easing), "tau {tau}: {}", at(s));
        }
        let span = watts_span(&log[1500..2700]);
        assert!(span <= 10.0 + 1e-9, "tau {tau}: watts span {span:.1} over 1500..2700: {}", at(&log[2699]));
    }
}

#[test]
fn cardiac_drift_lowers_power_not_heart_rate() {
    for tau in [30.0, 60.0, 90.0] {
        let log = ride(cfg(), Heart { drift_per_min: 0.25, ..Heart::new(tau) }, true, 0.0, 5100, settled);
        for s in &log[1500..] {
            assert!((135.0..=145.0).contains(&s.hr), "tau {tau}: drift left the band: {}", at(s));
        }
        assert!(log[5099].out.watts <= log[1500].out.watts - 20.0, "tau {tau}: power did not fall with drift: {} (start {})", at(&log[5099]), at(&log[1500]));
    }
}

#[test]
fn stops_at_the_floor_and_warns() {
    let heart = Heart { rest: 150.0, k: 0.1, hr: 150.0, ..Heart::new(60.0) };
    let log = ride(cfg(), heart, false, 200.0, 1000, |t, _, tick| {
        if (900.0..930.0).contains(&t) {
            tick.hr = HrSignal::Value(150.0);
        } else if (930.0..1000.0).contains(&t) {
            tick.hr = HrSignal::Value(135.0);
        }
    });
    for s in &log {
        assert!(s.out.watts >= 100.0 - 1e-9, "below the floor: {}", at(s));
    }
    let tf = log.iter().position(|s| s.out.watts <= 100.0 + 1e-9).expect("never reached the floor");
    assert!(tf < 300, "reached the floor too late: {}", at(&log[tf]));
    assert_ne!(log[tf + 170].out.warning, Some(PaceWarning::HighAtFloor), "warned too early: {}", at(&log[tf + 170]));
    assert_eq!(log[tf + 190].out.warning, Some(PaceWarning::HighAtFloor), "no floor warning: {}", at(&log[tf + 190]));
    assert_eq!(log[999].out.warning, None, "{}", at(&log[999]));
}

#[test]
fn stops_at_the_ceiling_and_warns() {
    let log = ride(cfg(), Heart { k: 0.2, ..Heart::new(60.0) }, false, 150.0, 1000, settled);
    for s in &log {
        assert!(s.out.watts <= 262.5 + 1e-9, "above the ceiling: {}", at(s));
    }
    let tc = log.iter().position(|s| s.out.watts >= 262.5 - 1e-9).expect("never reached the ceiling");
    assert!(tc < 600, "reached the ceiling too late: {}", at(&log[tc]));
    assert_eq!(log[tc + 170].out.warning, None, "warned too early: {}", at(&log[tc + 170]));
    assert_eq!(log[tc + 190].out.warning, Some(PaceWarning::LowAtCeiling), "no ceiling warning: {}", at(&log[tc + 190]));
}

#[test]
fn cadence_collapse_stops_raises_and_backs_off() {
    let log = ride(cfg(), Heart::new(60.0), true, 0.0, 1800, |t, _, tick| {
        if (1500.0..1620.0).contains(&t) {
            tick.cadence = Some(50.0);
        }
    });
    no_increase(&log, 1505, 1620);
    for s in &log[1505..1620] {
        assert_eq!(s.out.state, PaceState::Struggling, "{}", at(s));
    }
    assert!(log[1619].out.watts <= 0.8 * log[1499].out.watts, "did not back off: {} (before {})", at(&log[1619]), at(&log[1499]));
    for s in &log {
        assert!(s.out.watts >= 100.0 - 1e-9, "below the floor: {}", at(s));
    }
    assert_ne!(log[1621].out.state, PaceState::Struggling, "{}", at(&log[1621]));
}

/// Total watts taken off over `log`, summing every decrease between consecutive samples.
fn total_cut(log: &[Sample]) -> f64 {
    log.windows(2).map(|w| (w[0].out.watts - w[1].out.watts).max(0.0)).sum()
}

#[test]
fn struggle_pauses_the_warm_up_instead_of_ending_it() {
    // A heart that stays under the band, so the warm-up clock (not the band floor) ends the warm-up.
    let heart = Heart { k: 0.2, ..Heart::new(60.0) };
    let log = ride(cfg(), heart, true, 0.0, 700, |t, _, tick| {
        if t < 15.0 {
            tick.cadence = Some(40.0);
            tick.power = 40.0;
        }
    });
    for s in &log[6..15] {
        assert_eq!(s.out.state, PaceState::Struggling, "{}", at(s));
    }
    // The 4 s before the struggle is detected (t=1..4) and 596 s after recovery (t=15..610) make the 600 s.
    let ended = log.iter().position(|s| s.t >= 15.0 && s.out.state != PaceState::WarmUp).expect("warm-up never ended");
    assert_eq!(ended, 610, "warm-up ended at the wrong time: {}", at(&log[ended]));
    for s in &log[15..ended] {
        assert!(s.out.watts <= 0.775 * cfg().ftp + 1e-9, "warm-up overshot: {}", at(s));
    }
}

#[test]
fn warm_up_ramp_takes_three_minutes_then_holds() {
    let heart = Heart { k: 0.1, ..Heart::new(60.0) };
    let log = ride(PaceConfig { warmup_s: 840.0, ..cfg() }, heart, true, 0.0, 300, settled);
    let target = 0.775 * 250.0;
    assert!((log[0].out.watts - 125.0).abs() < 1e-9, "{}", at(&log[0]));
    assert!((log[90].out.watts - 0.5 * (125.0 + target)).abs() < 1e-6, "halfway up the ramp: {}", at(&log[90]));
    for s in &log[180..300] {
        assert_eq!(s.out.state, PaceState::WarmUp, "{}", at(s));
        assert!((s.out.watts - target).abs() < 1e-9, "not held at 0.775 FTP: {}", at(s));
    }
}

#[test]
fn short_warm_up_completes_its_ramp_in_its_own_length() {
    let heart = Heart { k: 0.1, ..Heart::new(60.0) };
    let log = ride(PaceConfig { warmup_s: 120.0, ..cfg() }, heart, true, 0.0, 125, settled);
    assert!((log[60].out.watts - 0.5 * (125.0 + 193.75)).abs() < 1e-6, "{}", at(&log[60]));
    let expected = 250.0 * (0.5 + 0.275 * 119.0 / 120.0);
    assert!((log[119].out.watts - expected).abs() < 1e-9, "{}", at(&log[119]));
    assert!(log[119].out.watts > 193.0 && log[119].out.watts < 193.75, "{}", at(&log[119]));
}

#[test]
fn warm_up_ends_at_the_band_floor_not_below_it() {
    let below = ride(cfg(), Heart::new(60.0), true, 0.0, 300, |_, _, tick| tick.hr = HrSignal::Value(134.0));
    assert!(below.iter().all(|s| s.out.state == PaceState::WarmUp), "ended 1 bpm under the floor: {}", at(&below[299]));
    let at_floor = ride(cfg(), Heart::new(60.0), true, 0.0, 300, |_, _, tick| tick.hr = HrSignal::Value(135.0));
    assert_ne!(at_floor[0].out.state, PaceState::WarmUp, "{}", at(&at_floor[0]));
}

#[test]
fn raise_waits_while_a_rising_heart_rate_is_about_to_reach_the_band() {
    let heart_at = |t: f64| 126.0 + t * 2.0 / 60.0;
    let rising = ride(cfg(), Heart::new(60.0), false, 200.0, 100, |t, _, tick| tick.hr = HrSignal::Value(heart_at(t)));
    assert_eq!(rising[50].out.state, PaceState::Holding, "{}", at(&rising[50]));
    assert!(rising[50].out.trend_bpm_min > 1.5, "{}", at(&rising[50]));
    no_increase(&rising, 20, 100);

    let flat = ride(cfg(), Heart::new(60.0), false, 200.0, 100, |_, _, tick| tick.hr = HrSignal::Value(126.0));
    assert!(flat[20..100].windows(2).any(|w| w[1].out.watts > w[0].out.watts + 1e-9), "no raise with a flat heart rate: {}", at(&flat[99]));
}

#[test]
fn a_wiggle_in_mid_band_does_not_move_the_target() {
    // Heart rate at the middle of the band, then a ±1.5 bpm wiggle every two minutes: its trend
    // projects past both edges of the inner band, but the heart rate itself stays well inside.
    let wiggle = |pacer: HrPacer| {
        let mut p = pacer;
        (0..1200)
            .map(|i| {
                let t = i as f64;
                let hr = 140.0 + if t >= 300.0 { 1.5 * (2.0 * std::f64::consts::PI * (t - 300.0) / 120.0).sin() } else { 0.0 };
                p.step(&cfg(), PaceInput { t, hr: Some(hr), power: 180.0, cadence: Some(90.0), paused: false }).watts
            })
            .collect::<Vec<f64>>()
    };
    let gated = wiggle(HrPacer::new(&cfg(), 180.0, false));
    assert!(gated.iter().all(|w| *w == 180.0), "the target moved: {:?}", gated.iter().find(|w| **w != 180.0));
    // Without the gate the same wiggle moves the target back and forth.
    let ungated = wiggle(HrPacer::new(&cfg(), 180.0, false).with_edge_gate(f64::INFINITY));
    assert!(ungated.windows(2).filter(|w| w[1] != w[0]).count() >= 4, "the wiggle should have moved an ungated pacer");
}

#[test]
fn short_heart_rate_spike_does_not_double_the_easing() {
    let log = ride(cfg(), Heart::new(60.0), true, 0.0, 2000, |t, _, tick| {
        if (1500.0..1515.0).contains(&t) {
            tick.hr_offset = 12.0;
        }
    });
    for s in &log[1400..1500] {
        assert!((135.0..=145.0).contains(&s.hr), "not settled before the spike: {}", at(s));
    }
    let cut = total_cut(&log[1499..1560]);
    assert!(cut <= 2.0 * 0.04 * cfg().ftp * 2.0 + 1e-9, "cut {cut:.1} W over the minute after the spike: {}", at(&log[1559]));
    for w in log[1499..1560].windows(2) {
        assert!(w[0].out.watts - w[1].out.watts <= 0.04 * cfg().ftp + 1e-9, "doubled step: {}", at(&w[1]));
    }
    let back = log[1680].out.hr_smooth.expect("no heart rate");
    assert!((135.0..=145.0).contains(&back), "heart rate not back in the band within 3 min: {}", at(&log[1680]));
}

#[test]
fn power_shortfall_counts_as_struggling_without_cadence() {
    let log = ride(cfg(), Heart::new(60.0), true, 0.0, 1700, |t, _, tick| {
        tick.cadence = None;
        if (1500.0..1545.0).contains(&t) {
            tick.power = tick.power.min(120.0);
        }
    });
    for s in &log[1512..=1540] {
        assert_eq!(s.out.state, PaceState::Struggling, "{}", at(s));
    }
    no_increase(&log, 1510, 1545);
    assert!(log[1540].out.watts < 0.8 * log[1499].out.watts, "did not back off: {} (before {})", at(&log[1540]), at(&log[1499]));
}

#[test]
fn heart_rate_dropout_holds_then_hands_over() {
    let log = ride(cfg(), Heart::new(60.0), true, 0.0, 2100, |t, _, tick| {
        if (1500.0..1560.0).contains(&t) {
            tick.hr = HrSignal::Missing;
        }
    });
    let w = log[1499].out.watts;
    for s in &log[1500..1569] {
        assert_eq!(s.out.watts, w, "watts moved during dropout: {}", at(s));
    }
    assert_ne!(log[1520].out.state, PaceState::NoHr, "{}", at(&log[1520]));
    assert_eq!(log[1520].out.warning, None, "{}", at(&log[1520]));
    for s in &log[1531..=1565] {
        assert_eq!(s.out.state, PaceState::NoHr, "{}", at(s));
        assert_eq!(s.out.warning, Some(PaceWarning::NoHr), "{}", at(s));
    }
    for s in &log[1572..] {
        assert_ne!(s.out.state, PaceState::NoHr, "{}", at(s));
        assert_ne!(s.out.warning, Some(PaceWarning::NoHr), "{}", at(s));
    }
    assert!((135.0..=145.0).contains(&log[2099].hr), "{}", at(&log[2099]));
}

#[test]
fn implausible_readings_are_ignored() {
    let log = ride(cfg(), Heart::new(60.0), true, 0.0, 1700, |t, _, tick| {
        tick.hr = match t as usize {
            1500 => HrSignal::Value(220.0),
            1501 => HrSignal::Value(0.0),
            1502 => HrSignal::Value(f64::NAN),
            1510 => HrSignal::Value(175.0),
            _ => HrSignal::Heart,
        };
    });
    for i in [1500, 1501, 1502] {
        assert_eq!(log[i].out.hr_smooth, log[1499].out.hr_smooth, "{}", at(&log[i]));
        assert_eq!(log[i].out.watts, log[1499].out.watts, "{}", at(&log[i]));
    }
    assert_eq!(log[1510].out.hr_smooth, log[1509].out.hr_smooth, "{}", at(&log[1510]));
    for s in &log[1500..1700] {
        assert_ne!(s.out.state, PaceState::NoHr, "{}", at(s));
        assert_eq!(s.out.warning, None, "{}", at(s));
    }
}

#[test]
fn pause_freezes_and_resume_waits_before_raising() {
    let log = ride(cfg(), Heart::new(60.0), true, 0.0, 2400, |t, _, tick| {
        if (1500.0..1560.0).contains(&t) {
            tick.paused = true;
            tick.power = 0.0;
            tick.cadence = None;
        }
    });
    let before = log[1499].out;
    for s in &log[1500..1560] {
        assert_eq!(s.out.watts, before.watts, "watts moved while paused: {}", at(s));
        assert_eq!(s.out.state, before.state, "state changed while paused: {}", at(s));
    }
    no_increase(&log, 1559, 1590);
    // The first raise may land on the very second the lock ends.
    assert!(log[1589..1800].windows(2).any(|w| w[1].out.watts > w[0].out.watts + 1e-9), "no raise after the resume lock: {}", at(&log[1799]));
    for s in &log[2160..2400] {
        assert!((135.0..=145.0).contains(&s.hr), "{}", at(s));
    }
}

#[test]
fn stopping_pedalling_freezes_like_a_pause() {
    let log = ride(cfg(), Heart::new(60.0), true, 0.0, 1800, |t, _, tick| {
        if (1500.0..1540.0).contains(&t) {
            tick.power = 0.0;
            tick.cadence = Some(0.0);
        }
    });
    for s in &log[1503..1540] {
        assert_eq!(s.out.watts, log[1503].out.watts, "watts moved while stopped: {}", at(s));
    }
    no_increase(&log, 1539, 1570);
}

#[test]
fn a_cadence_sensor_catching_up_is_not_a_struggle() {
    // As on real rides: the first seconds of the ride, and of a restart after a stop, read 0-1 rpm
    // while the trainer already reports 150-260 W.
    let log = ride(cfg(), Heart::new(60.0), true, 0.0, 1800, |t, _, tick| {
        if t < 8.0 {
            tick.cadence = Some(if t < 1.0 { 0.0 } else { 1.0 });
        }
        if (1500.0..1510.0).contains(&t) {
            tick.power = 0.0;
            tick.cadence = Some(0.0);
        }
        if (1510.0..1520.0).contains(&t) {
            tick.cadence = Some(1.0);
            tick.power = 250.0;
        }
    });
    for s in log[..8].iter().chain(&log[1510..1530]) {
        assert_ne!(s.out.state, PaceState::Struggling, "{}", at(s));
    }
    assert_eq!(log[7].out.state, PaceState::WarmUp, "{}", at(&log[7]));
    assert!(log[7].out.watts >= log[0].out.watts, "warm-up target cut: {}", at(&log[7]));

    // A real grind at a low but plausible cadence still counts.
    let log = ride(cfg(), Heart::new(60.0), true, 0.0, 1600, |t, _, tick| {
        if t >= 1500.0 {
            tick.cadence = Some(25.0);
        }
    });
    assert_eq!(log[1510].out.state, PaceState::Struggling, "{}", at(&log[1510]));
}

#[test]
fn follows_a_band_change() {
    for tau in [30.0, 60.0, 90.0] {
        for (low, high) in [(145.0, 155.0), (125.0, 135.0)] {
            let log = ride(cfg(), Heart::new(tau), true, 0.0, 2400, |t, c, _| {
                if t >= 1800.0 {
                    c.low = low;
                    c.high = high;
                }
            });
            assert!(log[1800..=2040].iter().any(|s| (low..=high).contains(&s.hr)), "tau {tau} band {low}-{high}: never entered by t=2040: {}", at(&log[2040]));
            for s in &log[2100..2400] {
                assert!((low..=high).contains(&s.hr), "tau {tau} band {low}-{high}: {}", at(s));
            }
        }
    }
}

#[test]
fn states_and_warnings_serialise_in_camel_case() {
    assert_eq!(serde_json::to_string(&PaceState::WarmUp).unwrap(), "\"warmUp\"");
    assert_eq!(serde_json::to_string(&PaceState::NoHr).unwrap(), "\"noHr\"");
    assert_eq!(serde_json::to_string(&PaceWarning::HighAtFloor).unwrap(), "\"highAtFloor\"");
    let out = PaceOutput { watts: 200.0, state: PaceState::Holding, warning: None, hr_smooth: Some(140.0), trend_bpm_min: 0.5 };
    let json = serde_json::to_string(&out).unwrap();
    assert!(json.contains("\"hrSmooth\""), "{json}");
    assert!(json.contains("\"trendBpmMin\""), "{json}");
}

/// One-second sample; `pace` is the pacer's decision, if any.
fn fit_sample(power: f64, target: Option<f64>, pace: Option<PaceSample>) -> FitSample {
    FitSample { time: 0, lat: 0.0, lon: 0.0, ele: 0.0, dist: 0.0, speed: 0.0, power, hr: None, cadence: None, target_power: target, hr_pace: pace }
}

fn pace(state: PaceState, warning: Option<PaceWarning>, hr: Option<f64>) -> Option<PaceSample> {
    Some(PaceSample { state, warning, hr_smooth: hr, trend_bpm_min: 0.0, low: 135.0, high: 145.0 })
}

#[test]
fn summary_is_none_for_an_unpaced_ride() {
    assert!(summarize(&[]).is_none());
    assert!(summarize(&vec![fit_sample(200.0, None, None); 10]).is_none());
}

#[test]
fn summary_splits_time_by_band_and_state() {
    let mut rides = vec![fit_sample(150.0, None, None)];
    let mut push = |n: usize, state, hr| rides.extend((0..n).map(|_| fit_sample(200.0, Some(210.0), pace(state, None, hr))));
    push(4, PaceState::WarmUp, Some(120.0));
    push(3, PaceState::Holding, Some(140.0));
    push(2, PaceState::Easing, Some(150.0));
    push(1, PaceState::NoHr, None);
    let s = summarize(&rides).unwrap();
    assert_eq!((s.low, s.high, s.paced_s), (135.0, 145.0, 10.0));
    assert_eq!((s.below_s, s.in_band_s, s.above_s), (4.0, 3.0, 2.0));
    assert_eq!((s.warm_up_s, s.holding_s, s.raising_s, s.easing_s, s.struggling_s, s.no_hr_s), (4.0, 3.0, 0.0, 2.0, 0.0, 1.0));
    assert_eq!((s.avg_target_w, s.avg_power_w), (210.0, 200.0));
    assert_eq!(s.drift_pct, None);
}

#[test]
fn summary_counts_warnings_and_struggles_once_per_onset() {
    let w = Some(PaceWarning::NearMaxHr);
    let seq = [
        (PaceState::Holding, None),
        (PaceState::Struggling, w),
        (PaceState::Struggling, w),
        (PaceState::Holding, None),
        (PaceState::Struggling, Some(PaceWarning::HighAtFloor)),
        (PaceState::Struggling, Some(PaceWarning::HighAtFloor)),
    ];
    let rides: Vec<FitSample> = seq.iter().map(|(st, wa)| fit_sample(200.0, None, pace(*st, *wa, Some(140.0)))).collect();
    let s = summarize(&rides).unwrap();
    assert_eq!((s.struggles, s.warnings), (2, 2));
    assert_eq!(s.avg_target_w, 0.0);
}

#[test]
fn drift_needs_twenty_steady_minutes_and_is_positive_when_watts_fall() {
    // Constant heart rate while power falls from 200 W to 180 W.
    let ride = |n: usize| -> Vec<FitSample> { (0..n).map(|i| fit_sample(200.0 - 20.0 * i as f64 / n as f64, Some(200.0), pace(PaceState::Holding, None, Some(140.0)))).collect() };
    assert_eq!(summarize(&ride(1199)).unwrap().drift_pct, None);
    let d = summarize(&ride(1800)).unwrap().drift_pct.expect("long enough");
    assert!(d > 5.0 && d < 7.0, "{d}");
    // Warm-up seconds do not count towards the 1200.
    let mut mixed = ride(1000);
    mixed.extend((0..300).map(|_| fit_sample(200.0, None, pace(PaceState::WarmUp, None, Some(140.0)))));
    assert_eq!(summarize(&mixed).unwrap().drift_pct, None);
}
