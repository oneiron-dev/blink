//! Read the process's effective cgroup v2 limits. A sandbox can have its own
//! cgroup namespace and a read-only bind of a different view of cgroupfs.
use serde::Serialize;
use std::collections::VecDeque;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};

const MIB: u64 = 1 << 20;
const RESERVE_MIB: u64 = 1024;
const PER_JOB_MIB: u64 = 1536;
const SEARCH_DIRS: usize = 256;

#[derive(Clone, Debug, Serialize, Default)]
pub struct Limits {
    pub cpu: usize,
    pub cpu_quota: Option<usize>,
    pub memory_high_mib: Option<u64>,
    pub memory_max_mib: Option<u64>,
    pub budget_mib: Option<u64>,
    pub memory_jobs: Option<usize>,
    pub cgroup: &'static str,
}

fn lowest<T: Ord>(slot: &mut Option<T>, v: T) {
    if slot.as_ref().is_none_or(|old| &v < old) {
        *slot = Some(v);
    }
}

fn number(p: &Path) -> Option<u64> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

fn has_pid(dir: &Path, pid: u32) -> Option<bool> {
    let f = fs::File::open(dir.join("cgroup.procs")).ok()?;
    let wanted = pid.to_string();
    for row in BufReader::new(f).lines().take(8192) {
        if row.ok()? == wanted {
            return Some(true);
        }
    }
    Some(false)
}

struct Mount {
    hierarchy: PathBuf,
    root: PathBuf,
    candidate: PathBuf,
}

fn enqueue_children(dir: &Path, queue: &mut VecDeque<PathBuf>, share: usize) {
    if queue.len() >= share {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    queue.extend(
        entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .take(share - queue.len())
            .map(|e| e.path()),
    );
}

// The kernel translates cgroup.procs into the reader's PID namespace.
// Alternate between mounts so an unrelated host tree cannot use the entire
// budget before we check a small bind. Never descend through symlinks.
fn recover<'a>(
    views: impl Iterator<Item = &'a Mount>,
    pid: u32,
    budget: usize,
) -> Vec<(&'a Mount, PathBuf)> {
    let mut pending: VecDeque<_> = views
        .take(budget)
        .map(|view| (view, VecDeque::from([view.root.clone()])))
        .collect();
    let mut found = Vec::new();
    for left in (0..budget).rev() {
        let Some((view, mut queue)) = pending.pop_front() else {
            break;
        };
        let Some(here) = queue.pop_front() else {
            continue;
        };
        if here != view.candidate && has_pid(&here, pid) == Some(true) {
            found.push((view, here));
            continue;
        }
        // Only enqueue directories we have time to visit in this tree.
        let share = left.div_ceil(pending.len() + 1);
        enqueue_children(&here, &mut queue, share);
        if !queue.is_empty() {
            pending.push_back((view, queue));
        }
    }
    found
}

fn unescape(s: &str) -> String {
    s.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn mount_for(line: &str, process: &Path) -> Option<Mount> {
    let (left, right) = line.split_once(" - ")?;
    if !right.starts_with("cgroup2 ") {
        return None;
    }
    let mut fields = left.split_whitespace();
    let hierarchy = PathBuf::from(unescape(fields.nth(3)?));
    let root = PathBuf::from(unescape(fields.next()?));
    let relative = process
        .strip_prefix(&hierarchy)
        .or_else(|_| process.strip_prefix("/"))
        .ok()?;
    if !root.is_absolute()
        || root.components().any(|c| c == Component::ParentDir)
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(Mount {
        hierarchy,
        candidate: root.join(relative),
        root,
    })
}

impl Limits {
    fn read_mounts(&mut self, table: &str, process: &Path, pid: u32) {
        let mut unresolved = Vec::new();
        let mut complete = false;
        let mut verified = false;
        // A narrow bind may hide a stricter parent visible on a second mount.
        // Check every direct mapping before spending time searching host trees.
        for view in table.lines().filter_map(|line| mount_for(line, process)) {
            let membership = has_pid(&view.candidate, pid);
            if membership == Some(true) {
                self.read_tree(&view.root, &view.candidate);
                self.cgroup = "direct";
                verified = true;
                complete |= view.hierarchy == Path::new("/");
            } else {
                unresolved.push((view, membership.is_none()));
            }
        }
        // A mount rooted above the cgroup namespace can still expose
        // additional ancestors. Its hierarchy is never a filesystem path.
        let views = unresolved.iter().map(|(view, _)| view).filter(|view| {
            !complete
                || view
                    .hierarchy
                    .components()
                    .any(|c| c == Component::ParentDir)
        });
        for (view, leaf) in recover(views, pid, SEARCH_DIRS) {
            self.read_tree(&view.root, &leaf);
            self.cgroup = "namespace";
            verified = true;
        }
        // A masked cgroup.procs cannot establish membership. Keep the old
        // mounted fallback only if no view could identify the process.
        if !verified {
            for (view, unreadable) in unresolved {
                if unreadable
                    && (view.candidate.join("memory.max").exists()
                        || view.candidate.join("memory.high").exists())
                {
                    self.read_tree(&view.root, &view.candidate);
                    self.cgroup = "mounted";
                    break;
                }
            }
        }
    }

    fn read_tree(&mut self, root: &Path, leaf: &Path) {
        if !leaf.starts_with(root) {
            return;
        }
        for dir in leaf.ancestors() {
            if let Some(v) = number(&dir.join("memory.high")) {
                lowest(&mut self.memory_high_mib, v / MIB);
            }
            if let Some(v) = number(&dir.join("memory.max")) {
                lowest(&mut self.memory_max_mib, v / MIB);
            }
            if let Ok(s) = fs::read_to_string(dir.join("cpu.max")) {
                let mut w = s.split_whitespace().map(str::parse::<usize>);
                if let (Some(Ok(q)), Some(Ok(p))) = (w.next(), w.next()) {
                    if p > 0 {
                        let quota = q.div_ceil(p).max(1);
                        lowest(&mut self.cpu_quota, quota);
                        self.cpu = self.cpu.min(quota);
                    }
                }
            }
            if dir == root {
                break;
            }
        }
    }

    fn account(&mut self, extra: Option<u64>) {
        self.budget_mib = [self.memory_high_mib, self.memory_max_mib, extra]
            .into_iter()
            .flatten()
            .min();
        self.memory_jobs = self
            .budget_mib
            .map(|mib| ((mib.saturating_sub(RESERVE_MIB) / PER_JOB_MIB) as usize).max(1));
    }

    pub fn detect() -> Result<Self, String> {
        let cpu = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        let mut result = Self {
            cpu,
            cgroup: if cfg!(target_os = "linux") {
                "unavailable"
            } else {
                "not-linux"
            },
            ..Self::default()
        };
        if cfg!(target_os = "linux") {
            let proc = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
            if let Some(group) = proc.lines().find_map(|l| l.strip_prefix("0::")) {
                let table = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
                result.read_mounts(&table, Path::new(group), std::process::id());
            }
        }
        let extra = env::var_os("BLINK_MEMORY_MIB")
            .map(|s| {
                s.to_str()
                    .and_then(|n| n.parse::<u64>().ok())
                    .filter(|&v| v > 0)
                    .ok_or("BLINK_MEMORY_MIB must be a positive integer in MiB")
            })
            .transpose()?;
        result.account(extra);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount(hierarchy: &str, root: &Path) -> String {
        let path = root.to_str().unwrap().replace(' ', "\\040");
        format!("101 2 0:32 {hierarchy} {path} ro - cgroup2 cgroup2 rw")
    }

    fn detected(table: &str, group: &str, pid: u32) -> Limits {
        let mut limits = Limits {
            cpu: 24,
            cgroup: "unavailable",
            ..Limits::default()
        };
        limits.read_mounts(table, Path::new(group), pid);
        limits.account(None);
        limits
    }

    #[test]
    fn memory_reserves_a_linker_and_rounds_down() {
        for (m, j) in [
            (512, 1),
            (2048, 1),
            (7168, 4),
            (12288, 7),
            (22528, 14),
            (32768, 20),
        ] {
            let mut l = Limits {
                memory_max_mib: Some(64000),
                ..Limits::default()
            };
            l.account(Some(m));
            assert_eq!(l.memory_jobs, Some(j));
        }
    }
    #[test]
    fn mount_roots_are_relative_and_spaces_are_decoded() {
        let line = r"101 2 0:32 /fleet /sys/fs/job\040group ro - cgroup2 cgroup2 rw";
        let view = mount_for(line, Path::new("/fleet/build/job")).unwrap();
        assert_eq!(view.root, Path::new("/sys/fs/job group"));
        assert_eq!(view.candidate, view.root.join("build/job"));
        assert_eq!(
            mount_for(line, Path::new("/")).unwrap().candidate,
            view.root
        );
        assert!(mount_for(line, Path::new("/fleet/../job")).is_none());
        assert!(mount_for(line, Path::new("relative")).is_none());
        assert!(mount_for(&mount("/", Path::new("/sys/../tmp")), Path::new("/")).is_none());
        assert!(mount_for("101 2 0:32 /fleet /sys ro - tmpfs tmpfs ro", Path::new("/")).is_none());
    }
    #[test]
    fn nested_limit_and_namespace_recovery() {
        let base = env::temp_dir().join(format!("blink-groups-{}", std::process::id()));
        let parent = base.join("build");
        let leaf = parent.join("job");
        fs::create_dir(&base).unwrap();
        fs::create_dir_all(&leaf).unwrap();
        fs::write(base.join("cgroup.procs"), "12\n").unwrap();
        fs::write(parent.join("cgroup.procs"), "").unwrap();
        fs::write(leaf.join("cgroup.procs"), "18\n24\n").unwrap();
        fs::write(parent.join("memory.high"), (7168 * MIB).to_string()).unwrap();
        fs::write(leaf.join("memory.high"), "max").unwrap();
        fs::write(leaf.join("memory.max"), (8192 * MIB).to_string()).unwrap();
        fs::write(parent.join("cpu.max"), "250000 100000").unwrap();
        fs::write(leaf.join("cpu.max"), "max 100000").unwrap();
        let table = mount("/", &base);
        assert_eq!(detected(&table, "/build/job", 24).cgroup, "direct");
        assert_eq!(detected(&table, "/../job", 24).cgroup, "unavailable");
        assert_eq!(detected(&table, "/", 21).cgroup, "unavailable");
        let view = mount_for(&table, Path::new("/")).unwrap();
        assert!(recover([&view].into_iter(), 24, 2).is_empty());
        let other = mount_for(&mount("/", &parent), Path::new("/")).unwrap();
        // Four visits suffice for two levels in each view, but not a
        // three-level walk followed by a two-level walk.
        let found = recover([&view, &other].into_iter(), 24, 4);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0.root, parent);
        assert_eq!(found[0].1, leaf);
        let m = detected(&table, "/", 24);
        assert_eq!(m.cgroup, "namespace");
        assert_eq!(m.memory_jobs, Some(4));
        assert_eq!(m.cpu, 3);
        assert_eq!(m.cpu_quota, Some(3));
        assert_eq!(m.memory_max_mib, Some(8192));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn verified_mounts_share_limits_in_both_orders() {
        let base = env::temp_dir().join(format!("blink-binds-{}", std::process::id()));
        let narrow = base.join("narrow");
        let wide = base.join("wide");
        let parent = wide.join("build");
        let leaf = parent.join("job");
        let masked = base.join("masked");
        fs::create_dir(&base).unwrap();
        fs::create_dir_all(&leaf).unwrap();
        fs::create_dir(&narrow).unwrap();
        fs::create_dir(&masked).unwrap();
        fs::write(narrow.join("cgroup.procs"), "24\n").unwrap();
        fs::write(narrow.join("memory.max"), (7168 * MIB).to_string()).unwrap();
        fs::write(wide.join("cgroup.procs"), "9\n").unwrap();
        fs::write(parent.join("memory.high"), (6656 * MIB).to_string()).unwrap();
        fs::write(parent.join("cpu.max"), "200000 100000").unwrap();
        fs::write(leaf.join("cgroup.procs"), "24\n").unwrap();
        fs::write(masked.join("memory.max"), (2048 * MIB).to_string()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&leaf, masked.join("outside")).unwrap();
        // The wider view may use the host's hierarchy above the namespace
        // root. The masked bind must never trump PID-verified limits.
        for (group, outer, expected) in
            [("/build/job", "/", "direct"), ("/", "/../..", "namespace")]
        {
            let a = mount(group, &narrow);
            let b = mount(outer, &wide);
            let c = mount(group, &masked);
            assert_eq!(detected(&a, group, 24).memory_jobs, Some(4));
            let fallback = detected(&c, group, 24);
            assert_eq!(fallback.cgroup, "mounted");
            assert_eq!(fallback.memory_jobs, Some(1));
            for table in [format!("{c}\n{a}\n{b}"), format!("{b}\n{a}\n{c}")] {
                let m = detected(&table, group, 24);
                assert_eq!(m.cgroup, expected);
                assert_eq!(m.memory_high_mib, Some(6656));
                assert_eq!(m.memory_max_mib, Some(7168));
                assert_eq!(m.memory_jobs, Some(3));
                assert_eq!(m.cpu_quota, Some(2));
                assert_eq!(m.cpu, 2);
            }
        }
        fs::remove_dir_all(base).unwrap();
    }
}
