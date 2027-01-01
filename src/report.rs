//! Read Cargo's timing graph, including the early edges that fire on .rmeta.
//! The JSON is embedded in an HTML report. Never evaluate the surrounding JS.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, path::Path};

#[derive(Debug)]
struct Unit {
    label: String,
    start: f64,
    duration: f64,
    frontend: Option<f64>,
    codegen: Option<f64>,
}
impl Unit {
    fn finish(&self) -> f64 {
        self.start + self.duration
    }
}
#[derive(Default)]
struct Trace {
    units: BTreeMap<u64, Unit>,
    // A Cargo unit is unblocked by the *last* predecessor, possibly as
    // soon as its metadata is emitted. The unit indices are not array indices.
    parents: BTreeMap<u64, Vec<(u64, bool)>>,
}
fn seconds(value: &Value) -> Option<f64> {
    value.as_f64().filter(|v| v.is_finite() && *v >= 0.0)
}
fn clean(label: &str) -> String {
    label
        .chars()
        .filter(|ch| !ch.is_control())
        .take(140)
        .collect()
}
impl Trace {
    fn read(path: &Path) -> Result<Self, String> {
        let html = fs::read_to_string(path).map_err(|e| format!("{} ({e})", path.display()))?;
        Self::parse(&html).map_err(|e| format!("{} ({e})", path.display()))
    }

    fn parse(html: &str) -> Result<Self, String> {
        let marker = "const UNIT_DATA = ";
        let data = html
            .split_once(marker)
            .ok_or("expected a Cargo --timings HTML report with UNIT_DATA")?
            .1;
        let mut decoder = serde_json::Deserializer::from_str(data).into_iter::<Value>();
        let v = decoder
            .next()
            .ok_or("empty UNIT_DATA")?
            .map_err(|e| format!("invalid UNIT_DATA ({e})"))?;
        let mut trace = Self::default();
        for row in v.as_array().ok_or("expected an array of compile units")? {
            let id = row["i"].as_u64().ok_or("missing unit index")?;
            let name = row["name"].as_str().ok_or("missing crate name")?;
            let target = row["target"].as_str().unwrap_or("").trim();
            let label = if target.is_empty() {
                clean(name)
            } else {
                clean(&format!("{name} {target}"))
            };
            let duration = seconds(&row["duration"]).ok_or("invalid duration")?;
            let start = seconds(&row["start"]).ok_or("invalid unit start")?;
            if !(start + duration).is_finite() {
                return Err("invalid finish time".into());
            }
            let phase = |name: &str| -> Option<f64> {
                let span = row["sections"]
                    .as_array()?
                    .iter()
                    .find(|pair| pair.get(0).and_then(Value::as_str) == Some(name))?
                    .get(1)?;
                Some((seconds(&span["end"])? - seconds(&span["start"])?).max(0.0))
            };
            let unit = Unit {
                label,
                start,
                duration,
                frontend: phase("frontend").or_else(|| seconds(&row["rmeta_time"])),
                codegen: phase("codegen"),
            };
            if trace.units.insert(id, unit).is_some() {
                return Err("duplicate unit index".into());
            }
            for (key, early) in [("unblocked_units", false), ("unblocked_rmeta_units", true)] {
                for child in row[key].as_array().into_iter().flatten() {
                    let child = child.as_u64().ok_or("invalid graph edge")?;
                    trace.parents.entry(child).or_default().push((id, early));
                }
            }
        }
        Ok(trace)
    }
    fn summary(&self) -> Value {
        let mut active: Vec<_> = self
            .units
            .iter()
            .filter(|(_, u)| u.duration > 0.0)
            .collect();
        let mut chain = Vec::new();
        let mut seen = BTreeSet::new();
        let mut wall = 0.0;
        if let Some((&last, unit)) = active
            .iter()
            .copied()
            .max_by(|(_, a), (_, b)| a.finish().total_cmp(&b.finish()))
        {
            wall = unit.finish();
            let mut next = Some((last, false));
            while let Some((id, early)) = next {
                if !seen.insert(id) {
                    break;
                }
                let Some(u) = self.units.get(&id) else { break };
                if u.duration == 0.0 {
                    break;
                }
                let elapsed = if early {
                    u.frontend.unwrap_or(u.duration)
                } else {
                    u.duration
                };
                chain.push(
                    json!({"unit":u.label,"seconds":elapsed,"metadata":early,"start":u.start}),
                );
                next = self
                    .parents
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter_map(|(p, e)| {
                        let parent = self.units.get(&p)?;
                        let ready = parent.start
                            + if e {
                                parent.frontend.unwrap_or(parent.duration)
                            } else {
                                parent.duration
                            };
                        Some((p, e, ready))
                    })
                    .max_by(|a, b| a.2.total_cmp(&b.2))
                    .map(|(p, e, _)| (p, e));
            }
        }
        chain.reverse();
        active.sort_by(|(_, a), (_, b)| b.duration.total_cmp(&a.duration));
        let longest:Vec<_>=active.iter().take(12).map(|(_,u)|json!({
            "unit":u.label,"seconds":u.duration,"frontend":u.frontend,"codegen":u.codegen,"start":u.start
        })).collect();
        json!({"last_finish":wall,"timed_units":active.len(),"reported_units":self.units.len(),"last_unblock_chain":chain,"longest":longest})
    }
}

fn changes(before: &Trace, after: &Trace) -> Vec<Value> {
    // Cargo can give the same name and target to multiple versions or builds
    // with different features. Report each label's total and its multiplicity.
    let mut groups = BTreeMap::new();
    for (index, trace) in [before, after].iter().enumerate() {
        for u in trace.units.values().filter(|u| u.duration > 0.0) {
            let group = groups.entry(&u.label).or_insert([(0.0, 0_usize); 2]);
            group[index].0 += u.duration;
            group[index].1 += 1;
        }
    }
    let mut rows: Vec<_> = groups.into_iter().collect();
    let delta = |v: &[(f64, usize); 2]| (v[1].0 - v[0].0).abs();
    rows.sort_by(|a, b| delta(&b.1).total_cmp(&delta(&a.1)));
    rows.into_iter()
        .map(|(unit, [(a, an), (b, bn)])| {
            json!({
                "unit": unit, "before_s": a, "after_s": b, "delta_s": b-a,
                "before_units": an, "after_units": bn,
            })
        })
        .collect()
}

pub fn compare(first: &Path, last: &Path, as_json: bool) -> Result<(), String> {
    let before = Trace::read(first)?;
    let after = Trace::read(last)?;
    let rows = changes(&before, &after);
    let left = before.summary();
    let right = after.summary();
    if as_json {
        println!("{}", json!({"before":left, "after":right, "changes":rows}));
        return Ok(());
    }
    println!(
        "Measured units   {} → {}",
        left["timed_units"], right["timed_units"]
    );
    let a = left["last_finish"].as_f64().unwrap_or_default();
    let b = right["last_finish"].as_f64().unwrap_or_default();
    if a > 0.0 && b > 0.0 {
        println!("Last unit ended  {a:.2}s → {b:.2}s ({:+.2}s)", b - a);
    } else {
        println!("At least one run has no units with measurable work.");
    }
    if rows.is_empty() {
        return Ok(());
    }
    println!("\n{:>10} {:>10} {:>10}  Unit", "Before", "After", "Change");
    for row in rows.iter().take(12) {
        let grouped = row["before_units"].as_u64().unwrap_or_default() > 1
            || row["after_units"].as_u64().unwrap_or_default() > 1;
        println!(
            "{:>9.2}s {:>9.2}s {:>+9.2}s  {}{}",
            row["before_s"].as_f64().unwrap_or_default(),
            row["after_s"].as_f64().unwrap_or_default(),
            row["delta_s"].as_f64().unwrap_or_default(),
            row["unit"].as_str().unwrap_or_default(),
            if grouped { " (grouped)" } else { "" }
        );
    }
    println!("\nUnit durations can overlap. Zero means no measured time for that label.");
    Ok(())
}

pub fn show(path: &Path, as_json: bool) -> Result<(), String> {
    let data = Trace::read(path)?.summary();
    if as_json {
        println!("{data}");
        return Ok(());
    }
    let rows = data["longest"].as_array().unwrap();
    if rows.is_empty() {
        println!("No positive-duration units in this report. Cargo may have reused all outputs.");
        return Ok(());
    }
    println!(
        "Last unit ended at {:.2}s. {} of {} units had measurable work.\n",
        data["last_finish"].as_f64().unwrap(),
        data["timed_units"],
        data["reported_units"]
    );
    println!(
        "{:>8}  {:>8}  {:>8}  {:>8}  Unit",
        "Start", "Total", "Frontend", "Codegen"
    );
    let fmt = |v: &Value| {
        v.as_f64()
            .map(|x| format!("{x:.2}s"))
            .unwrap_or_else(|| "—".into())
    };
    for row in rows {
        println!(
            "{:>8}  {:>8}  {:>8}  {:>8}  {}",
            fmt(&row["start"]),
            fmt(&row["seconds"]),
            fmt(&row["frontend"]),
            fmt(&row["codegen"]),
            row["unit"].as_str().unwrap()
        );
    }
    println!("\nCargo's last chain of unblocks");
    for row in data["last_unblock_chain"].as_array().unwrap() {
        let until = if row["metadata"] == true {
            " (metadata)"
        } else {
            ""
        };
        println!(
            "  {:>8}  {}{until}",
            fmt(&row["seconds"]),
            row["unit"].as_str().unwrap()
        );
    }
    println!(
        "\nIntervals can overlap. This chain follows the final dependency to unblock each unit."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nonsequential_ids_and_metadata() {
        let t=Trace::parse(r#"<script>const UNIT_DATA = [
            {"i":94,"name":"cli","start":1.5,"duration":5.0,"target":" bin"},
            {"i":1,"name":"core","start":0.5,"duration":4.5,
             "unblocked_rmeta_units":[94], "sections":[["frontend",{"start":0.0,"end":1.0}],["codegen",{"start":1.0,"end":4.5}]]},
            {"i":0,"name":"cached","start":0,"duration":0}
        ]; throw new Error("ignored");</script>"#).unwrap().summary();
        assert_eq!(t["timed_units"], 2);
        assert_eq!(t["last_finish"], 6.5);
        assert_eq!(t["last_unblock_chain"][0]["seconds"], 1.0);
        assert_eq!(t["last_unblock_chain"][1]["unit"], "cli bin");
        assert_eq!(t["longest"][1]["codegen"], 3.5);
    }
    #[test]
    fn comparison_matches_labels_across_id_changes() {
        let a = Trace::parse(
            r#"const UNIT_DATA = [
           {"i":1,"name":"lib","start":0,"duration":1.5},
           {"i":2,"name":"lib","start":1,"duration":1.0},
           {"i":3,"name":"gone","start":1,"duration":0.5}];"#,
        )
        .unwrap();
        let b = Trace::parse(
            r#"const UNIT_DATA = [
           {"i":7,"name":"lib","start":0,"duration":1.0},
           {"i":2,"name":"new","start":1,"duration":2.0},
           {"i":1,"name":"gone","start":0,"duration":0}];"#,
        )
        .unwrap();
        let rows = changes(&a, &b);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["unit"], "new");
        assert_eq!(rows[0]["delta_s"], 2.0);
        assert_eq!(rows[1]["before_units"], 2);
        assert_eq!(rows[1]["delta_s"], -1.5);
        assert_eq!(rows[2]["unit"], "gone");
        assert_eq!(rows[2]["after_units"], 0);
    }
    #[test]
    fn invalid_and_empty() {
        assert!(Trace::parse("not cargo").is_err());
        assert!(Trace::parse("const UNIT_DATA = [1]").is_err());
        assert_eq!(
            Trace::parse("const UNIT_DATA = [];").unwrap().summary()["timed_units"],
            0
        );
    }
}
