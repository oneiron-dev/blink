//! No-history tie-breaker for a locked package check or one dev binary.
//! Compare ordinary local dependencies with a second graph that also
//! includes conditional edges. These sets describe packages, not rustc units,
//! correctness, or elapsed seconds. A build script can observe other files.
#[cfg(test)]
mod tests;
use super::{Candidate, digest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Tree {
    packages: Vec<Package>,
}
#[derive(Deserialize)]
struct Package {
    manifest_path: PathBuf,
    name: String,
    dependencies: Vec<Dependency>,
    targets: Vec<Target>,
}
#[derive(Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
}
#[derive(Deserialize)]
struct Dependency {
    path: Option<PathBuf>,
    kind: Option<String>,
    target: Option<String>,
    optional: bool,
}

type Set = BTreeSet<usize>;

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub(super) struct Count {
    unconditional: usize,
    declared: usize,
}

struct Topology {
    parents: Vec<Set>,
    reachable: Set,
}
impl Topology {
    fn closure(edges: &[Set], starts: impl IntoIterator<Item = usize>) -> Set {
        let mut seen = Set::new();
        let mut pending: Vec<_> = starts.into_iter().collect();
        while let Some(x) = pending.pop() {
            if seen.insert(x) {
                pending.extend(edges[x].iter().copied());
            }
        }
        seen
    }
    fn from(deps: Vec<Set>, roots: &Set) -> Self {
        let reachable = Self::closure(&deps, roots.iter().copied());
        let mut parents = vec![Set::new(); deps.len()];
        for &i in &reachable {
            for &child in &deps[i] {
                parents[child].insert(i);
            }
        }
        Self { parents, reachable }
    }
    fn affected(&self, changed: &Set) -> Set {
        Self::closure(&self.parents, changed.iter().copied())
    }
}

pub(super) struct Graph {
    owner: BTreeMap<String, usize>,
    normal: Topology,
    all: Topology,
}

fn scope(plan: &Value, packages: &[Package]) -> Option<(Set, bool)> {
    let mode = plan["mode"].as_str()?;
    if !matches!(mode, "dev" | "check") {
        return None;
    }
    let mut selected = Set::new();
    let mut binary = None;
    let mut tests = false;
    let mut args = plan["args"].as_array()?.iter();
    while let Some(raw) = args.next() {
        match raw.as_str()? {
            "--" => break,
            "-p" | "--package" => {
                let name = args.next()?.as_str()?;
                let mut choices = packages.iter().enumerate().filter(|(_, p)| p.name == name);
                selected.insert(choices.next()?.0);
                if choices.next().is_some() {
                    return None;
                }
            }
            "--bin" if binary.is_none() => binary = Some(args.next()?.as_str()?),
            "--tests" | "--all-targets" | "--examples" | "--benches" | "--test" | "--example"
            | "--bench" => tests = true,
            "--workspace" | "--exclude" | "--all" | "--bin" => return None,
            _ => (),
        }
    }
    if mode == "dev" {
        if tests || selected.len() > 1 {
            return None;
        }
        let bin = binary?;
        let mut providers = packages.iter().enumerate().filter(|(i, p)| {
            (selected.is_empty() || selected.contains(i))
                && p.targets
                    .iter()
                    .any(|t| t.name == bin && t.kind.iter().any(|k| k == "bin"))
        });
        let i = providers.next()?.0;
        if providers.next().is_some() {
            return None;
        }
        selected.insert(i);
    }
    (!selected.is_empty()).then_some((selected, tests))
}

impl Graph {
    // Reuse the same --no-deps metadata call as the fingerprint. No resolve,
    // network, workspace writes, old Cargo timing report or guess about CPU.
    pub(super) fn new(
        raw: &[u8],
        plan: &Value,
        root: &Path,
        watch: &BTreeSet<PathBuf>,
    ) -> Option<Self> {
        let tree: Tree = serde_json::from_slice(raw).ok()?;
        let packages = tree.packages;
        let (roots, tests) = scope(plan, &packages)?;
        let mut dirs = BTreeMap::new();
        for (id, p) in packages.iter().enumerate() {
            let d = p.manifest_path.parent()?;
            if !d.is_absolute() || dirs.insert(d, id).is_some() {
                return None;
            }
        }
        let mut normal = vec![Set::new(); packages.len()];
        let mut all = normal.clone();
        for (id, p) in packages.iter().enumerate() {
            for d in &p.dependencies {
                let Some(path) = d.path.as_ref() else {
                    continue;
                };
                let Some(&other) = dirs.get(path.as_path()) else {
                    continue;
                };
                match d.kind.as_deref() {
                    None | Some("normal") => {
                        if !d.optional && d.target.is_none() {
                            normal[id].insert(other);
                        }
                    }
                    Some("dev") if !tests || !roots.contains(&id) => continue,
                    Some("build" | "dev") => (),
                    _ => return None,
                }
                all[id].insert(other);
            }
        }
        let normal = Topology::from(normal, &roots);
        let all = Topology::from(all, &roots);
        let mut owner = BTreeMap::new();
        for path in watch {
            let abs = root.join(path);
            let Some((dir, &id)) = abs.ancestors().find_map(|d| dirs.get(d).map(|i| (d, i))) else {
                continue;
            };
            // Ignore build scripts, fixtures and nonstandard paths. Make no
            // comparison for a tie if even one changed file lacks an owner.
            if abs.starts_with(dir.join("src"))
                && normal.reachable.contains(&id)
                && owner.insert(digest(path), id).is_some()
            {
                return None;
            }
        }
        Some(Self { owner, normal, all })
    }
    fn predict(&self, pattern: &[String]) -> Option<(Set, Set)> {
        let changed = pattern
            .iter()
            .map(|p| self.owner.get(p).copied())
            .collect::<Option<Set>>()?;
        if changed.is_empty() {
            return None;
        }
        Some((self.normal.affected(&changed), self.all.affected(&changed)))
    }
    pub(super) fn advise(&self, candidates: &mut [Candidate<'_>]) -> Option<usize> {
        let n = candidates.iter().filter_map(|c| c.changed).min()?;
        if n == 0 {
            return None;
        }
        let mut sets = vec![];
        for (i, c) in candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| c.changed == Some(n))
        {
            let (low, high) = self.predict(c.pattern.as_deref()?)?;
            sets.push((i, low, high));
        }
        if sets.len() < 2 {
            return None;
        }
        for (i, lo, hi) in &sets {
            candidates[*i].affected = Some(Count {
                unconditional: lo.len(),
                declared: hi.len(),
            });
        }
        // No fitted weights. The proposed impact must be nested inside every
        // different competitor even under the less favorable edge choice.
        // An equal, disjoint or overlapping footprint is not a reason to move.
        sets.iter().find_map(|(i, _, hi)| {
            let mut strict = false;
            for (j, lo, _) in &sets {
                if candidates[*i].pattern == candidates[*j].pattern {
                    continue;
                }
                if !hi.is_subset(lo) || hi.len() >= lo.len() {
                    return None;
                }
                strict = true;
            }
            strict.then_some(*i)
        })
    }
}
