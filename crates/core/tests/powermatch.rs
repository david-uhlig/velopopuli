use velopopuli_core::powermatch::*;

/// A trainer that reads `bias` times what the power meter reads, with some noise and a lag-like wobble.
fn ride(m: &mut PowerMatcher, from: f64, seconds: usize, bias: f64, power: impl Fn(f64) -> f64, target: impl Fn(f64) -> Option<f64>) {
    for i in 0..seconds {
        let t = from + i as f64;
        let meter = power(t) * (1.0 + 0.03 * (t * 1.7).sin());
        let trainer = power(t) * bias * (1.0 + 0.03 * (t * 1.7 + 0.8).sin());
        m.step(&MatchSample { t, meter, trainer, cadence: Some(88.0), target: target(t) });
    }
}

fn steady(w: f64) -> impl Fn(f64) -> f64 {
    move |_| w
}

#[test]
fn starts_at_one_and_learns_nothing_before_a_full_window() {
    let mut m = PowerMatcher::default();
    assert_eq!(m.ratio(), 1.0);
    assert_eq!(m.apply(200.0), 200.0);
    ride(&mut m, 0.0, WINDOW - 1, 1.05, steady(200.0), |_| None);
    assert!(!m.learned());
    assert_eq!(m.ratio(), 1.0);
    ride(&mut m, (WINDOW - 1) as f64, 1, 1.05, steady(200.0), |_| None);
    assert!(m.learned());
}

#[test]
fn the_first_target_counts_as_a_change() {
    // The trainer is still ramping to it, so the first SETTLE_S seconds don't count.
    let mut m = PowerMatcher::default();
    ride(&mut m, 0.0, WINDOW + SETTLE_S as usize - 1, 1.05, steady(200.0), |_| Some(200.0));
    assert!(!m.learned());
    ride(&mut m, WINDOW as f64 + SETTLE_S - 1.0, 1, 1.05, steady(200.0), |_| Some(200.0));
    assert!(m.learned());
}

#[test]
fn settles_on_a_trainer_that_reads_high() {
    let mut m = PowerMatcher::default();
    ride(&mut m, 0.0, 120, 1.05, steady(200.0), |_| Some(200.0));
    assert!((m.ratio() - 1.05).abs() < 0.01, "ratio {}", m.ratio());
    // A 200 W target goes out as about 210 W, which the meter reads as 200 W.
    assert!((m.apply(200.0) / 1.05 - 200.0).abs() < 2.0);
}

#[test]
fn settles_on_a_trainer_that_reads_low() {
    let mut m = PowerMatcher::default();
    ride(&mut m, 0.0, 120, 0.93, steady(250.0), |_| None);
    assert!((m.ratio() - 0.93).abs() < 0.01, "ratio {}", m.ratio());
}

#[test]
fn moves_slowly() {
    let mut m = PowerMatcher::default();
    ride(&mut m, 0.0, WINDOW + 4, 1.2, steady(200.0), |_| None);
    // Five updates of at most MAX_STEP each.
    assert!(m.ratio() <= 1.0 + 5.0 * MAX_STEP + 1e-9, "ratio {}", m.ratio());
    assert!(m.ratio() > 1.0);
}

#[test]
fn stays_within_its_limits() {
    let mut m = PowerMatcher::default();
    ride(&mut m, 0.0, 600, 1.6, steady(200.0), |_| Some(200.0));
    assert_eq!(m.ratio(), MAX_RATIO);
    let mut m = PowerMatcher::default();
    ride(&mut m, 0.0, 600, 0.6, steady(200.0), |_| Some(200.0));
    assert_eq!(m.ratio(), MIN_RATIO);
}

#[test]
fn ignores_coasting_soft_pedalling_and_glitches() {
    let mut m = PowerMatcher::default();
    for i in 0..100 {
        let t = i as f64;
        m.step(&MatchSample { t, meter: 200.0, trainer: 240.0, cadence: Some(20.0), target: None });
    }
    for i in 100..200 {
        let t = i as f64;
        m.step(&MatchSample { t, meter: 30.0, trainer: 36.0, cadence: Some(90.0), target: None });
    }
    for i in 200..300 {
        let t = i as f64;
        m.step(&MatchSample { t, meter: 200.0, trainer: 500.0, cadence: None, target: None });
    }
    assert!(!m.learned());
    assert_eq!(m.ratio(), 1.0);
}

#[test]
fn readings_less_than_a_second_apart_count_once() {
    let mut m = PowerMatcher::default();
    for i in 0..(WINDOW * 4) {
        m.step(&MatchSample { t: i as f64 * 0.25, meter: 200.0, trainer: 210.0, cadence: None, target: None });
    }
    // WINDOW * 4 quarter-seconds is WINDOW seconds: just one full window.
    assert!(m.learned());
    assert!((m.ratio() - (1.0 + MAX_STEP)).abs() < 1e-9);
}

#[test]
fn waits_for_the_trainer_and_meter_to_catch_up_after_a_target_change() {
    // Interval steps every 60 s; for two seconds after each change the trainer has jumped but the meter hasn't.
    let target = |t: f64| Some(if (t / 60.0) as u64 % 2 == 0 { 150.0 } else { 300.0 });
    let mut m = PowerMatcher::default();
    for i in 0..600 {
        let t = i as f64;
        let now = target(t).unwrap();
        let before = target(t - 2.0).unwrap();
        m.step(&MatchSample { t, meter: before, trainer: now * 1.04, cadence: Some(90.0), target: Some(now) });
    }
    assert!((m.ratio() - 1.04).abs() < 0.005, "ratio {}", m.ratio());
}

#[test]
fn a_long_gap_starts_the_window_again_but_keeps_the_ratio() {
    let mut m = PowerMatcher::default();
    ride(&mut m, 0.0, 120, 1.05, steady(200.0), |_| None);
    let learned = m.ratio();
    // A minute of nothing usable, then a few seconds at a very different ratio: not a full window yet.
    ride(&mut m, 180.0, WINDOW - 1, 0.9, steady(200.0), |_| None);
    assert_eq!(m.ratio(), learned);
}
