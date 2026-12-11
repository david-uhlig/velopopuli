//! Prints a summary of a FIT file using an independent decoder — handy for
//! checking what VeloPopuli recorded. Files with power-matching fields also get a
//! power-matching section: trainer minus meter power by meter power, the learned
//! relation at the end, and what ERG sent against the target.
//!
//!     cargo run -p velopopuli-core --example fitinfo -- path/to/ride.fit

use fitparser::profile::MesgNum;
use fitparser::FitDataRecord;
use std::collections::BTreeMap;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: fitinfo <file.fit>")?;
    let records = fitparser::from_bytes(&std::fs::read(&path)?)?;
    let show = |r: &FitDataRecord| r.fields().iter().map(|f| format!("{}={}", f.name(), f.value())).collect::<Vec<_>>().join(" ");
    let of = |kind: MesgNum| records.iter().filter(move |r| r.kind() == kind);
    println!("{path}: {} data records, {} laps", of(MesgNum::Record).count(), of(MesgNum::Lap).count());
    if let Some(s) = of(MesgNum::Session).next() {
        println!("session: {}", show(s));
    }
    if let (Some(first), Some(last)) = (of(MesgNum::Record).next(), of(MesgNum::Record).last()) {
        println!("first:   {}", show(first));
        println!("last:    {}", show(last));
    }
    if records.iter().any(|r| r.kind() == MesgNum::Record && has(r, "trainer_power")) {
        power_matching(&records, of(MesgNum::Session).next());
    }
    Ok(())
}

/// The record's field as text, if it's there (fitparser leaves out invalid values).
fn value(r: &FitDataRecord, name: &str) -> Option<String> {
    r.fields().iter().find(|f| f.name() == name).map(|f| f.value().to_string())
}

fn has(r: &FitDataRecord, name: &str) -> bool {
    r.fields().iter().any(|f| f.name() == name)
}

fn number(r: &FitDataRecord, name: &str) -> Option<f64> {
    value(r, name)?.parse().ok()
}

/// The power-matching section: what the trainer read against the meter, what was learned, and ERG.
fn power_matching(records: &[FitDataRecord], session: Option<&FitDataRecord>) {
    let mode = session.and_then(|s| value(s, "power_match")).unwrap_or_else(|| "?".into());
    println!("power matching: mode={mode}");

    // Trainer minus meter, in 50 W bins of the meter's power.
    let mut bins: BTreeMap<u32, (usize, f64)> = BTreeMap::new();
    for r in records.iter().filter(|r| r.kind() == MesgNum::Record) {
        if let (Some(meter), Some(trainer)) = (number(r, "power"), number(r, "trainer_power")) {
            if meter >= 50.0 {
                let bin = bins.entry(((meter / 50.0) as u32) * 50).or_insert((0, 0.0));
                bin.0 += 1;
                bin.1 += trainer - meter;
            }
        }
    }
    println!("  meter W   seconds   trainer − meter");
    for (lo, (count, sum)) in &bins {
        println!("  {:<9}{:>8}{:>14}", format!("{lo}–{}", lo + 50), count, format!("{:+.1} W", sum / *count as f64));
    }

    let learned = records.iter().rev().find(|r| r.kind() == MesgNum::Record && number(r, "match_offset").is_some() && number(r, "match_slope").is_some());
    if let Some(r) = learned {
        let (offset, slope) = (number(r, "match_offset").unwrap_or(0.0), number(r, "match_slope").unwrap_or(0.0));
        println!("  learned at the end: trainer = {offset:.1} W + {slope:.4} × meter");
    }

    // ERG: what was sent against the target, second by second.
    let (count, sum) = records
        .iter()
        .filter(|r| r.kind() == MesgNum::Record)
        .filter_map(|r| Some((number(r, "erg_sent")?, number(r, "target_power")?)))
        .fold((0usize, 0.0), |(n, s), (sent, target)| (n + 1, s + sent - target));
    if count > 0 {
        println!("  ERG: {count} s; sent − target mean {:+.1} W", sum / count as f64);
    }
}
