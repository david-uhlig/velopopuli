use velopopuli_core::powermatch::*;
use velopopuli_core::types::TrainerSettings;

/// Feeds one sample a second from `from`. The true meter and trainer watts come from the closures,
/// each with its own deterministic ±2 % wobble, and the cadence is steady at 88.
fn feed(m: &mut PowerMatcher, from: f64, seconds: usize, meter: impl Fn(f64) -> f64, trainer: impl Fn(f64) -> f64, target: impl Fn(f64) -> Option<f64>) {
    for i in 0..seconds {
        let t = from + i as f64;
        let meter_w = meter(t) * (1.0 + 0.02 * (t * 1.7).sin());
        let trainer_w = trainer(t) * (1.0 + 0.02 * (t * 1.7 + 0.8).sin());
        m.step(&MatchSample { t, meter: meter_w, trainer: trainer_w, cadence: Some(88.0), target: target(t) });
    }
}

#[test]
fn starts_at_identity_and_learns_after_one_block() {
    let mut m = PowerMatcher::default();
    assert_eq!(m.relation(), Relation::IDENTITY);
    assert_eq!(erg_to_send(MatchMode::Auto, 0.0, m.relation(), true, 200.0), 200.0);
    feed(&mut m, 0.0, BLOCK - 1, |_| 200.0, |_| 210.0, |_| None);
    assert!(!m.learned());
    feed(&mut m, (BLOCK - 1) as f64, 1, |_| 200.0, |_| 210.0, |_| None);
    assert!(m.learned());
}

#[test]
fn pure_offset_is_learned_at_a_steady_power() {
    let mut m = PowerMatcher::default();
    feed(&mut m, 0.0, 600, |_| 200.0, |_| 208.0, |_| None);
    let r = m.relation();
    assert!((r.trainer_for(200.0) - 200.0 - 8.0).abs() < 1.0, "{r:?}");
    assert!((r.slope - 1.0).abs() < 0.01, "{r:?}");
}

#[test]
fn one_power_level_keeps_the_slope_near_one() {
    let mut m = PowerMatcher::default();
    feed(&mut m, 0.0, 600, |_| 150.0, |_| 157.5, |_| None);
    let r = m.relation();
    assert!((r.trainer_for(150.0) - 157.5).abs() < 1.5, "{r:?}");
    assert!((r.slope - 1.0).abs() < 0.02, "{r:?}");
}

#[test]
fn a_range_of_powers_learns_the_slope() {
    let power = |t: f64| if (t / 120.0) as u64 % 2 == 0 { 150.0 } else { 300.0 };
    let mut m = PowerMatcher::default();
    feed(&mut m, 0.0, 3600, power, |t| 1.05 * power(t), |t| Some(power(t)));
    let r = m.relation();
    assert!((r.slope - 1.05).abs() < 0.01, "{r:?}");
    assert!(r.offset.abs() < 4.0, "{r:?}");
}

#[test]
fn a_warm_up_drift_is_followed_closely() {
    // As on a real ride: the trainer starts 23 W below the meter and closes in by 2.5 W a minute,
    // over steps of 100, 150 and 175 W.
    let target = |t: f64| [100.0, 150.0, 175.0][((t / 180.0) as usize).min(2)];
    let gap = |t: f64| -23.0 + 2.5 * t / 60.0;
    let mut m = PowerMatcher::default();
    for i in 0..54 {
        let from = i as f64 * 10.0;
        feed(&mut m, from, 10, target, |t| target(t) + gap(t), |t| Some(target(t)));
        let now = from + 9.0;
        // The line has had time to learn the first difference; from here on it has to keep up.
        if now > 60.0 {
            let error = m.relation().trainer_for(target(now)) - target(now) - gap(now);
            assert!(error.abs() < 3.0, "{error:.1} W off after {now} s: {:?}", m.relation());
        }
    }
}

#[test]
fn limits_hold_the_level_and_the_slope() {
    let mut m = PowerMatcher::default();
    feed(&mut m, 0.0, 1800, |_| 200.0, |_| 300.0, |_| None);
    let r = m.relation();
    assert!((r.trainer_for(200.0) - 200.0 - MAX_LEVEL_W).abs() < 1e-6, "{r:?}");

    let power = |t: f64| if (t / 120.0) as u64 % 2 == 0 { 150.0 } else { 300.0 };
    let mut m = PowerMatcher::default();
    feed(&mut m, 0.0, 3600, power, |t| 0.6 * power(t), |_| None);
    assert!(m.relation().slope >= MIN_SLOPE - 1e-9, "{:?}", m.relation());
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
    assert_eq!(m.relation(), Relation::IDENTITY);
}

#[test]
fn readings_less_than_a_second_apart_count_once() {
    let mut m = PowerMatcher::default();
    for i in 0..(4 * BLOCK) {
        m.step(&MatchSample { t: i as f64 * 0.25, meter: 200.0, trainer: 210.0, cadence: Some(88.0), target: None });
    }
    // 40 quarter-seconds cover 10 seconds, and only one reading a second counts: one full block.
    assert_eq!(m.observations(), 1);
}

#[test]
fn settles_after_target_changes() {
    // Targets alternate every 60 s. The trainer jumps at once, the meter lags the target by 2 s.
    let target = |t: f64| if (t / 60.0) as u64 % 2 == 0 { 150.0 } else { 300.0 };
    let mut m = PowerMatcher::default();
    feed(&mut m, 0.0, 600, |t| target(t - 2.0), |t| target(t) + 6.0, |t| Some(target(t)));
    let r = m.relation();
    assert!((r.trainer_for(225.0) - 225.0 - 6.0).abs() < 1.0, "{r:?}");
}

#[test]
fn a_gap_starts_the_block_afresh() {
    let mut m = PowerMatcher::default();
    feed(&mut m, 0.0, 9, |_| 200.0, |_| 210.0, |_| None);
    // Nothing for 10 s, then 9 more: neither run makes a block of 10 alone.
    feed(&mut m, 18.0, 9, |_| 200.0, |_| 210.0, |_| None);
    assert_eq!(m.observations(), 0);
}

#[test]
fn resumed_relation_is_kept_and_then_learned_from() {
    let saved = Relation { offset: 5.0, slope: 1.02 };
    let mut m = PowerMatcher::resume(saved);
    let r = m.relation();
    assert!((r.offset - 5.0).abs() < 1e-9 && (r.slope - 1.02).abs() < 1e-9, "{r:?}");
    assert!(!m.learned());
    feed(&mut m, 0.0, 300, |_| 200.0, |_| 215.0, |_| None);
    assert!((m.relation().trainer_for(200.0) - 200.0 - 15.0).abs() < 2.0, "{:?}", m.relation());
}

#[test]
fn erg_to_send_follows_the_mode() {
    let line = Relation { offset: 4.0, slope: 1.02 };
    // Off, and no meter reading, send the target as it is.
    assert_eq!(erg_to_send(MatchMode::Off, 10.0, line, true, 200.0), 200.0);
    for mode in [MatchMode::Off, MatchMode::Auto, MatchMode::Fixed] {
        assert_eq!(erg_to_send(mode, 10.0, line, false, 200.0), 200.0);
    }
    // Fixed adds its watts, limited to MAX_LEVEL_W either way and never below zero.
    assert_eq!(erg_to_send(MatchMode::Fixed, 10.0, line, true, 200.0), 210.0);
    assert_eq!(erg_to_send(MatchMode::Fixed, 100.0, line, true, 200.0), 240.0);
    assert_eq!(erg_to_send(MatchMode::Fixed, -500.0, line, true, 20.0), 0.0);
    // Auto applies the line.
    assert!((erg_to_send(MatchMode::Auto, 0.0, line, true, 200.0) - 208.0).abs() < 1e-9);
}

#[test]
fn match_mode_reads_lowercase_names() {
    assert_eq!(serde_json::from_str::<MatchMode>("\"auto\"").unwrap(), MatchMode::Auto);
}

#[test]
fn old_trainer_settings_default_to_no_matching() {
    let t: TrainerSettings = serde_json::from_str(r#"{"difficulty":0.5}"#).unwrap();
    assert_eq!(t.match_mode, MatchMode::Off);
    assert_eq!(t.match_fixed_w, 0.0);
}
