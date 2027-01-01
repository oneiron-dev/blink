//! Observations guide routing only. We fit exact changes, never sums of file costs.
//! Two edits can dirty the same expensive Cargo unit or run in parallel.
use super::{Candidate, Record, compare_record, read_record};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MIN_OBSERVATIONS: usize = 3;

#[derive(Deserialize, Serialize, PartialEq)]
pub(super) struct Observation {
    // Identifies a measured event even if a caller supplies a copy twice.
    event: String,
    pattern: Vec<String>,
    elapsed_ms: u64,
}

impl Observation {
    pub(super) fn new(pattern: Vec<String>, elapsed: Duration) -> Result<Self, String> {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            event: format!("{:x}-{:x}", time.as_nanos(), std::process::id()),
            pattern,
            elapsed_ms: u64::try_from(elapsed.as_millis())
                .map_err(|e| e.to_string())?
                .max(1),
        })
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub(super) struct Range {
    count: usize,
    min_ms: u64,
    median_ms: u64,
    max_ms: u64,
}

fn summary(mut values: Vec<u64>) -> Option<Range> {
    let count = values.len();
    if count == 0 {
        return None;
    }
    values.sort_unstable();
    let lo = values[(count - 1) / 2];
    let hi = values[count / 2];
    Some(Range {
        count,
        min_ms: values[0],
        median_ms: lo + (hi - lo) / 2,
        max_ms: values[count - 1],
    })
}

// This is an observed range, not a confidence interval. With overlapping
// ranges or incomplete coverage keep the ordinary count and caller order.
fn strongest(stats: &BTreeMap<Vec<String>, Range>) -> Option<&Vec<String>> {
    if stats.len() < 2 || stats.values().any(|s| s.count < MIN_OBSERVATIONS) {
        return None;
    }
    let (winner, fast) = stats.iter().min_by_key(|(_, s)| s.median_ms)?;
    stats
        .iter()
        .all(|(k, s)| k == winner || fast.max_ms < s.min_ms)
        .then_some(winner)
}

pub(super) fn advise(
    here: &Record,
    candidates: &mut [Candidate<'_>],
    files: &[&Path],
) -> Result<Option<usize>, String> {
    if files.is_empty() {
        return Ok(None);
    }
    let mut seen = BTreeSet::new();
    let mut series: BTreeMap<Vec<String>, Vec<u64>> = candidates
        .iter()
        .filter_map(|c| c.pattern.clone().map(|pattern| (pattern, vec![])))
        .collect();
    for &file in files {
        let sample = read_record(here, file)?;
        if compare_record(here, file, &sample)?.pattern.is_none() {
            continue;
        }
        if let Some(v) = sample.observation {
            if v.event.is_empty() || v.elapsed_ms == 0 {
                return Err(format!("invalid measurement in {}", file.display()));
            }
            if let Some(values) = series.get_mut(&v.pattern) {
                if seen.insert(v.event) {
                    values.push(v.elapsed_ms);
                }
            }
        }
    }
    let n = series.len();
    let stats: BTreeMap<_, _> = series
        .into_iter()
        .filter_map(|(k, series)| summary(series).map(|s| (k, s)))
        .collect();
    for c in candidates.iter_mut() {
        c.timing = c.pattern.as_ref().and_then(|k| stats.get(k).copied());
    }
    if n != stats.len() {
        return Ok(None);
    }
    Ok(strongest(&stats).and_then(|key| {
        candidates
            .iter()
            .position(|c| c.pattern.as_ref() == Some(key))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn group(s: &str) -> Vec<String> {
        vec![s.to_owned()]
    }

    #[test]
    fn robust_order_and_coverage() {
        let mut s = BTreeMap::new();
        s.insert(group("x"), summary(vec![80, 40, 70, 60]).unwrap());
        assert_eq!(s[&group("x")].median_ms, 65);
        assert_eq!(strongest(&s), None);
        for other in [vec![90, 100], vec![200, 75, 300], vec![80, 300, 300]] {
            s.insert(group("y"), summary(other).unwrap());
            assert_eq!(strongest(&s), None);
        }
        s.insert(group("y"), summary(vec![81, 90, 100]).unwrap());
        assert_eq!(strongest(&s), Some(&group("x")));
        s.insert(group("z"), summary(vec![81, 82]).unwrap());
        assert_eq!(strongest(&s), None);
    }
    #[test]
    fn ranges_preserve_full_durations() {
        assert_eq!(summary(vec![]), None);
        let v = summary(vec![u64::MAX, u64::MAX - 2]).unwrap();
        assert_eq!(v.median_ms, u64::MAX - 1);
    }
}
