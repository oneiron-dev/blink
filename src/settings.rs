//! Read just enough Cargo configuration to avoid defeating an existing job
//! limit, target, or linker. Cargo still validates the full files and options.
use crate::limits::Limits;
use serde::Serialize;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) const WRAPPER_ENV: [&str; 4] = [
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
];

pub(crate) fn wrapper_key(key: &str) -> bool {
    matches!(key, "rustc-wrapper" | "rustc-workspace-wrapper") || WRAPPER_ENV.contains(&key)
}

pub(crate) fn response_flag(key: &str, raw: &str) -> bool {
    if key == "CARGO_ENCODED_RUSTFLAGS" {
        return raw.split('\x1f').any(|part| part.starts_with('@'));
    }
    (matches!(key, "RUSTFLAGS" | "CARGO_BUILD_RUSTFLAGS")
        || key.starts_with("CARGO_TARGET_") && key.ends_with("_RUSTFLAGS"))
        && raw
            .split_ascii_whitespace()
            .any(|part| part.starts_with('@'))
}

#[derive(Debug, Default)]
pub struct Settings {
    pub target_dir: Option<PathBuf>,
    pub target: Option<String>,
    pub(crate) target_list: Vec<String>,
    pub(crate) lint_response: bool,
    pub(crate) lint_child_path: bool,
    // Cargo configuration that replaces local package sources.
    pub(crate) lint_config_override: bool,
    pub(crate) clippy_configs: Vec<(PathBuf, toml::Value)>,
    pub(crate) lint_overrides: Vec<(PathBuf, &'static str, toml::Value)>,
    pub custom_link: bool,
    pub unknown: bool,
    pub risky_release: bool,
    pub program_override: bool,
    pub custom_build_dir: bool,
    pub jobs: Option<String>,
    pub job_source: &'static str,
}

pub fn before_separator(args: &[OsString]) -> &[OsString] {
    &args[..args.iter().position(|s| s == "--").unwrap_or(args.len())]
}
pub fn option<'a>(args: &'a [OsString], flag: &str) -> Option<&'a OsStr> {
    let mut iter = before_separator(args).iter();
    while let Some(s) = iter.next() {
        if s == flag {
            return iter.next().map(OsString::as_os_str);
        }
        if let Some(v) = s
            .to_str()
            .and_then(|v| v.strip_prefix(flag))
            .and_then(|v| v.strip_prefix('='))
        {
            return Some(OsStr::new(v));
        }
    }
    None
}

fn release_flags(raw: &str) -> bool {
    let tokens: Vec<_> = raw
        .split(['\u{1f}', ' ', '\t', '\n'])
        .filter(|a| !a.is_empty())
        .collect();
    tokens.iter().enumerate().any(|(i, &s)| {
        let opt = s
            .strip_prefix("-C")
            .or_else(|| s.strip_prefix("--codegen="))
            .or_else(|| (i > 0 && matches!(tokens[i - 1], "-C" | "--codegen")).then_some(s));
        let Some(opt) = opt else { return false };
        let (key, value) = opt.split_once('=').unwrap_or((opt, ""));
        match key {
            "opt-level" | "opt_level" => value != "3",
            "debug-assertions" | "debug_assertions" => {
                !matches!(value, "n" | "no" | "false" | "off" | "0")
            }
            _ => false,
        }
    })
}

fn release_profile(t: &toml::Table) -> bool {
    let Some(profile) = t.get("profile").and_then(|v| v.get("release")) else {
        return false;
    };
    let unsafe_for_product = |v: &toml::Value| {
        v.get("opt-level")
            .is_some_and(|n| n.as_integer() != Some(3))
            || v.get("debug-assertions")
                .is_some_and(|d| d.as_bool() != Some(false))
    };
    unsafe_for_product(profile)
        || profile
            .get("package")
            .and_then(|p| p.get("host-home"))
            .is_some_and(unsafe_for_product)
}

fn target_key(target: &str) -> String {
    // Cargo names custom target specifications after the JSON file stem.
    let name = target.strip_suffix(".json").unwrap_or(target);
    name.rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_ascii_uppercase()
        .replace('-', "_")
}

fn host_key() -> Option<String> {
    // The portable musl build of Blink can manage a GNU compiler.
    let rustc = env::var_os("RUSTC")
        .or_else(|| env::var_os("CARGO_BUILD_RUSTC"))
        .unwrap_or_else(|| "rustc".into());
    let output = Command::new(rustc).arg("-vV").output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("host: ").map(target_key))
}

// Cargo's own rule. A relative CARGO_HOME is resolved from the invocation.
pub(crate) fn cargo_home(cwd: &Path) -> Option<PathBuf> {
    let set = |key| env::var_os(key).filter(|value| !value.is_empty());
    set("CARGO_HOME")
        .map(|path| cwd.join(path))
        .or_else(|| set("HOME").map(|path| PathBuf::from(path).join(".cargo")))
}

impl Settings {
    pub fn inspect_release(&mut self, root: &Path) {
        // Leave build overrides and per-dependency choices with the workspace.
        // Only guard the normal release profile and the Oneiron product here.
        if let Ok(raw) = fs::read_to_string(root.join("Cargo.toml")) {
            if let Ok(t) = raw.parse::<toml::Table>() {
                self.risky_release |= release_profile(&t);
            }
        }
    }

    fn flags(&mut self, table: &toml::Table, native: bool) {
        if let Some(f) = table.get("rustflags") {
            self.custom_link |= native;
            if let Some(s) = f.as_str() {
                self.lint_response |= response_flag("RUSTFLAGS", s);
                self.risky_release |= release_flags(s);
            }
            if let Some(values) = f.as_array() {
                let joined = values
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join("\x1f");
                self.lint_response |= response_flag("CARGO_ENCODED_RUSTFLAGS", &joined);
                self.risky_release |= release_flags(&joined);
            }
        }
        self.custom_link |= native && table.contains_key("linker");
    }

    fn table(&mut self, t: &toml::Table, base: &Path, source: &'static str) {
        if let Some(spec) = t.get("env").and_then(|v| v.get("CLIPPY_CONF_DIR")) {
            self.clippy_configs.push((base.to_owned(), spec.clone()));
        }
        if let Some(env) = t.get("env").and_then(toml::Value::as_table) {
            self.lint_child_path |= env.contains_key("PATH");
            for key in WRAPPER_ENV {
                if let Some(spec) = env.get(key) {
                    self.lint_overrides
                        .push((base.to_owned(), key, spec.clone()));
                }
            }
            self.lint_response |= env.iter().any(|(name, spec)| {
                spec.as_str()
                    .or_else(|| spec.get("value").and_then(toml::Value::as_str))
                    .is_some_and(|raw| response_flag(name, raw))
            });
        }
        // Cargo can choose a different compiler or wrapper in the child
        // even when the launcher's environment stays exactly the same.
        for (section, key) in [
            ("env", "ENGINE_CHECK_COMPILE"),
            ("env", "ENGINE_INCREMENTAL"),
            ("env", "ENGINE_INCREMENTAL_DIR"),
            ("build", "rustc"),
            ("build", "rustc-wrapper"),
            ("build", "rustc-workspace-wrapper"),
        ] {
            if let Some(value) = t.get(section).and_then(|v| v.get(key)) {
                self.lint_overrides
                    .push((base.to_owned(), key, value.clone()));
            }
        }
        self.program_override |= t
            .get("env")
            .and_then(|v| v.get("M1_PROGRAM"))
            .is_some_and(|v| {
                v.as_str() != Some("") && v.get("value").and_then(|s| s.as_str()) != Some("")
            });
        // An included file may set an unseen low job cap or a custom linker.
        self.unknown |= t.contains_key("include");
        // Patches and path overrides change which local packages resolve.
        self.lint_config_override |= t.contains_key("patch") || t.contains_key("paths");
        if let Some(b) = t.get("build").and_then(|v| v.as_table()) {
            self.flags(b, true);
            self.custom_build_dir |= b.contains_key("build-dir");
            self.custom_link |= b.contains_key("rustc");
            if let Some(j) = b.get("jobs") {
                self.jobs = j
                    .as_integer()
                    .map(|n| n.to_string())
                    .or_else(|| j.as_str().map(str::to_owned));
                self.job_source = source;
                self.unknown |= self.jobs.is_none();
            }
            if let Some(v) = b.get("target") {
                self.target = Some(v.as_str().unwrap_or("<configured targets>").to_string());
                self.target_list = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|t| t.as_str().map(str::to_owned))
                    .collect();
            }
            if let Some(v) = b.get("target-dir").and_then(|v| v.as_str()) {
                self.target_dir = Some(base.join(v));
            }
        }
        if let Some(targets) = t.get("target").and_then(|v| v.as_table()) {
            for (target, options) in targets {
                // Overrides are only ever injected for native x86-64 GNU/Linux.
                // An exact Windows or musl triple cannot affect this invocation.
                // Keep every cfg expression and any unfamiliar form conservative.
                if let Some(item) = options.as_table() {
                    let explicit = target.contains('-')
                        && target
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
                    let native = !explicit || target == "x86_64-unknown-linux-gnu";
                    self.flags(item, native);
                }
            }
        }
        self.risky_release |= release_profile(t);
    }

    fn file(&mut self, file: &Path, source: &'static str) {
        // A finite budget bounds both cycles and a fan-out of repeated includes.
        let dir = file.parent().unwrap_or(file);
        let origin = dir.parent().unwrap_or(dir);
        if self.load_file(file, source, origin, &mut 64).is_none() {
            self.unknown = true;
        }
    }

    fn load_file(
        &mut self,
        file: &Path,
        source: &'static str,
        origin: &Path,
        remaining: &mut u8,
    ) -> Option<()> {
        *remaining = remaining.checked_sub(1)?;
        let dir = file.parent()?;
        let mut table = fs::read_to_string(file).ok()?.parse::<toml::Table>().ok()?;
        if let Some(includes) = table.remove("include") {
            for item in includes.as_array()? {
                let (name, optional) = match item.as_str() {
                    Some(s) => (s, false),
                    None => (
                        item.get("path")?.as_str()?,
                        match item.get("optional") {
                            Some(v) => v.as_bool()?,
                            None => false,
                        },
                    ),
                };
                if !name.ends_with(".toml") {
                    return None;
                }
                let path = dir.join(name);
                if !optional || path.try_exists().ok()? {
                    self.load_file(&path, source, origin, remaining)?;
                }
            }
        }
        let base = dir.parent().unwrap_or(dir);
        let start = self.lint_overrides.len();
        self.table(&table, base, source);
        if origin != base {
            let others = self.lint_overrides[start..]
                .iter()
                .filter(|(_, key, _)| wrapper_key(key))
                .map(|(_, key, value)| (origin.to_owned(), *key, value.clone()))
                .collect::<Vec<_>>();
            self.lint_overrides.extend(others);
        }
        // A nested include can move the declaration away from the
        // invoking configuration. Cover both bases for relative policy
        // paths, without changing Cargo's target or job resolution.
        if let Some(spec) = table
            .get("env")
            .and_then(|env| env.get("CLIPPY_CONF_DIR"))
            .filter(|_| origin != base)
        {
            self.clippy_configs.push((origin.to_owned(), spec.clone()));
        }
        Some(())
    }

    fn dir(&mut self, path: &Path) {
        let legacy = path.join("config");
        let chosen = if legacy.is_file() {
            legacy
        } else {
            path.join("config.toml")
        };
        match chosen.try_exists() {
            Ok(true) => self.file(&chosen, "cargo-config"),
            Ok(false) => {}
            Err(_) => self.unknown = true,
        }
    }

    fn env_flags(&mut self) {
        // Cargo uses the first applicable source, even for empty global flags.
        if let Some(flags) =
            env::var_os("CARGO_ENCODED_RUSTFLAGS").or_else(|| env::var_os("RUSTFLAGS"))
        {
            self.custom_link = true;
            self.risky_release |= release_flags(&flags.to_string_lossy());
            return;
        }
        let build = env::var_os("CARGO_BUILD_RUSTFLAGS");
        let targets: Vec<_> = env::vars_os()
            .filter_map(|(key, value)| {
                let key = key
                    .to_str()?
                    .strip_prefix("CARGO_TARGET_")?
                    .strip_suffix("_RUSTFLAGS")?;
                Some((key.to_owned(), value))
            })
            .collect();
        // Most invocations need no compiler probe. Resolve the actual host only
        // when a target-specific variable could affect a native build.
        let mut use_build = targets.is_empty();
        if !targets.is_empty() {
            let host = std::cell::LazyCell::new(host_key);
            let single = self
                .target_list
                .is_empty()
                .then_some(self.target.as_deref().unwrap_or("host-tuple"));
            let selected = self.target_list.iter().map(String::as_str).chain(single);
            for target in selected {
                let key = if target == "host-tuple" {
                    host.as_ref().cloned()
                } else {
                    Some(target_key(target))
                };
                // If rustc cannot identify the host, check all candidates.
                let mut matched = false;
                for (name, flags) in &targets {
                    if key.as_ref().is_none_or(|k| k == name) {
                        self.custom_link = true;
                        self.risky_release |= release_flags(&flags.to_string_lossy());
                        matched |= !flags.to_string_lossy().trim().is_empty();
                    }
                }
                use_build |= key.is_none() || !matched;
            }
        }
        if let Some(flags) = build.filter(|_| use_build) {
            self.custom_link = true;
            self.risky_release |= release_flags(&flags.to_string_lossy());
        }
    }

    pub fn read(cwd: &Path, tail: &[OsString]) -> Self {
        let mut s = Self::configured(cwd, tail);
        s.env_flags();
        s
    }

    // Clippy does not link, so it needs none of the linker and release
    // findings. Leaving them out keeps planning from starting a compiler.
    pub(crate) fn read_lint(cwd: &Path, tail: &[OsString]) -> Self {
        Self::configured(cwd, tail)
    }

    fn configured(cwd: &Path, tail: &[OsString]) -> Self {
        let mut s = Self::default();
        let dirs: Vec<_> = cwd.ancestors().map(|d| d.join(".cargo")).collect();
        // A Cargo home on the workspace search path has its local precedence.
        if let Some(home) = cargo_home(cwd).filter(|home| !dirs.contains(home)) {
            s.dir(&home);
        }
        for dir in dirs.iter().rev() {
            s.dir(dir);
        }
        s.custom_build_dir |= env::var_os("CARGO_BUILD_BUILD_DIR").is_some();
        if let Some(j) = env::var_os("CARGO_BUILD_JOBS") {
            s.jobs = Some(j.to_string_lossy().into_owned());
            s.job_source = "CARGO_BUILD_JOBS";
        }
        if let Some(p) =
            env::var_os("CARGO_TARGET_DIR").or_else(|| env::var_os("CARGO_BUILD_TARGET_DIR"))
        {
            s.target_dir = Some(cwd.join(p));
        }
        if let Some(t) = env::var_os("CARGO_BUILD_TARGET") {
            s.target = Some(t.to_string_lossy().into_owned());
            s.target_list.clear();
        }
        s.custom_link |= [
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
            "CARGO_BUILD_RUSTC",
            "RUSTC",
        ]
        .iter()
        .any(|key| env::var_os(key).is_some());
        s.risky_release |= env::var_os("CARGO_PROFILE_RELEASE_OPT_LEVEL").is_some_and(|v| v != "3");
        s.risky_release |=
            env::var_os("CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS").is_some_and(|v| v != "false");
        let mut cli_targets = Vec::new();
        let mut iter = before_separator(tail).iter();
        while let Some(arg) = iter.next() {
            let Some(v) = arg.to_str() else { continue };
            if v == "--target" {
                if let Some(t) = iter.next() {
                    cli_targets.push(t.to_string_lossy().into_owned());
                }
                continue;
            }
            if let Some(t) = v.strip_prefix("--target=") {
                cli_targets.push(t.to_owned());
                continue;
            }
            if let Some(value) = if v == "--config" {
                iter.next().and_then(|a| a.to_str())
            } else {
                v.strip_prefix("--config=")
            } {
                if value.contains('=') {
                    match value.parse::<toml::Table>() {
                        Ok(t) => s.table(&t, cwd, "--config"),
                        Err(_) => s.unknown = true,
                    }
                } else {
                    s.file(&cwd.join(value), "--config");
                }
            }
        }
        if let Some(p) = option(tail, "--target-dir") {
            s.target_dir = Some(cwd.join(p));
        }
        if !cli_targets.is_empty() {
            s.target = cli_targets.first().cloned();
            s.target_list = cli_targets;
        }
        s
    }
}

#[derive(Serialize, Debug)]
pub struct Jobs {
    pub request: Option<String>,
    pub source: &'static str,
    pub effective: Option<usize>,
    pub limited: bool,
    #[serde(skip)]
    pass_count: bool,
}

fn count(value: &str, cpu: usize) -> Result<usize, String> {
    match value {
        "default" => Ok(cpu),
        _ => match value.parse::<i32>() {
            Ok(n) if n < 0 => Ok(cpu.saturating_sub(n.unsigned_abs() as usize).max(1)),
            Ok(n) if n > 0 => Ok(n as usize),
            _ => Err("jobs needs a nonzero integer or 'default'".into()),
        },
    }
}

pub fn take_jobs(tail: &mut Vec<OsString>) -> Result<Option<String>, String> {
    let mut result = None;
    let mut kept = vec![];
    let mut iter = std::mem::take(tail).into_iter();
    while let Some(v) = iter.next() {
        if v == "--" {
            kept.push(v);
            kept.extend(iter);
            break;
        }
        let s = v.to_str().unwrap_or("");
        let n = if s == "--jobs" || s == "-j" {
            iter.next()
                .and_then(|v| v.into_string().ok())
                .ok_or("-j/--jobs requires a count")?
        } else if let Some(n) = s
            .strip_prefix("--jobs=")
            .or_else(|| s.strip_prefix("-j=").or_else(|| s.strip_prefix("-j")))
        {
            n.to_owned()
        } else {
            kept.push(v);
            continue;
        };
        if result.replace(n).is_some() {
            return Err("pass a single -j or --jobs value".into());
        }
    }
    *tail = kept;
    Ok(result)
}

impl Jobs {
    pub fn choose(
        s: &Settings,
        limits: &Limits,
        cli: Option<String>,
        preset: Option<usize>,
    ) -> Result<Self, String> {
        let explicit = cli.is_some();
        let source = if explicit {
            "cli"
        } else if s.jobs.is_some() {
            s.job_source
        } else {
            "cargo-default"
        };
        let request = cli.or_else(|| s.jobs.clone());
        let cpu = limits.cpu;
        let ask = match &request {
            Some(raw) => count(raw, cpu)?,
            None => cpu,
        };
        let safe = limits
            .memory_jobs
            .unwrap_or(usize::MAX)
            .min(limits.cpu_quota.unwrap_or(usize::MAX))
            .min(preset.unwrap_or(usize::MAX));
        // If Cargo has opaque configuration, injecting -j could accidentally
        // raise a lower limit. An explicit CLI count already has precedence.
        let defer = !explicit && s.unknown;
        let n = ask.min(safe);
        // In a cgroup namespace Cargo's CPU count can differ from the quota
        // found via the mounted hierarchy. Resolve defaults and relative counts
        // ourselves when the effective ceiling might otherwise be missed.
        let relative = request
            .as_deref()
            .is_none_or(|r| r == "default" || r.starts_with('-'));
        Ok(Self {
            request,
            source,
            effective: (!defer).then_some(n),
            limited: !defer && n < ask,
            pass_count: explicit || n < ask || (relative && safe < usize::MAX),
        })
    }
    pub fn append(&self, args: &mut Vec<OsString>) {
        if let Some(n) = self.effective.filter(|_| self.pass_count) {
            let pos = args.iter().position(|s| s == "--").unwrap_or(args.len());
            args.splice(pos..pos, ["--jobs".into(), n.to_string().into()]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supports_job_variants_without_touching_app_args() {
        for (arg, n) in [
            ("-j1", "1"),
            ("--jobs=2", "2"),
            ("-j=3", "3"),
            ("-j-1", "-1"),
        ] {
            let mut tail = vec![arg.into(), "--".into(), "-j".into(), "2".into()];
            assert_eq!(take_jobs(&mut tail).unwrap().unwrap(), n);
            assert_eq!(tail, ["--", "-j", "2"]);
        }
        let mut t = vec!["--jobs".into(), "3".into(), "-j1".into()];
        assert!(take_jobs(&mut t).is_err());
    }
    #[test]
    fn native_linking_respects_active_flags_and_cfg() {
        for (target, native) in [
            ("x86_64-pc-windows-msvc", false),
            ("x86_64-unknown-linux-musl", false),
            ("x86_64-unknown-linux-gnu", true),
            ("cfg(unix)", true),
            ("cfg(target_arch = \"x86_64\")", true),
            ("cfg(all(unix, target_feature=\"crt-static\"))", true),
            ("unrecognized", true),
        ] {
            let mut s = Settings::default();
            let flags = format!("[target.'{target}']\nrustflags=['-Copt-level=0']")
                .parse()
                .unwrap();
            s.table(&flags, Path::new("."), "cargo-config");
            assert_eq!(s.custom_link, native, "{target}");
            assert!(s.risky_release);
            let active = "[build]\nrustflags=['-g']".parse().unwrap();
            s.table(&active, Path::new("."), "cargo-config");
            s.table(&flags, Path::new("."), "cargo-config");
            assert!(s.custom_link);
        }
    }
    #[test]
    fn lower_caps_stay_in_place() {
        let mut s = Settings::default();
        let t = "[build]\njobs=4\n[target.'cfg(unix)']\nlinker='other'"
            .parse()
            .unwrap();
        s.table(&t, Path::new("."), "cargo-config");
        assert!(s.custom_link);
        let limits = Limits {
            cpu: 24,
            memory_jobs: Some(7),
            ..Limits::default()
        };
        let j = Jobs::choose(&s, &limits, None, None).unwrap();
        assert_eq!(j.effective, Some(4));
        let mut v = Vec::new();
        j.append(&mut v);
        assert!(v.is_empty());
        assert_eq!(
            Jobs::choose(&s, &limits, Some("2".into()), None)
                .unwrap()
                .effective,
            Some(2)
        );
        assert_eq!(
            Jobs::choose(&s, &limits, Some("20".into()), None)
                .unwrap()
                .effective,
            Some(7)
        );
        assert_eq!(
            Jobs::choose(&s, &limits, None, Some(1)).unwrap().effective,
            Some(1)
        );
        assert_eq!(count("-1", 24).unwrap(), 23);
        assert!(count("0", 12).is_err());
    }
    #[test]
    fn opt_levels_in_environment() {
        assert!(release_flags("-C opt-level=0"));
        assert!(release_flags("-C\u{1f}opt-level=1"));
        assert!(!release_flags("-C target-cpu=native -Copt-level=3"));
        assert!(release_flags("--codegen=opt_level=s"));
        assert!(release_flags("--codegen debug-assertions=on"));
        assert!(release_flags("-Cdebug_assertions"));
        assert!(!release_flags("-Cdebug-assertions=off"));
    }

    #[test]
    fn pass_detected_cpu_quota_to_cargo_in_a_namespace() {
        let limits = Limits {
            cpu: 2,
            cpu_quota: Some(2),
            memory_jobs: Some(7),
            ..Limits::default()
        };
        for (request, expected) in [(None, "2"), (Some("-1"), "1"), (Some("4"), "2")] {
            let s = Settings {
                jobs: request.map(String::from),
                ..Settings::default()
            };
            let mut args = vec!["test".into(), "--".into(), "--ignored".into()];
            Jobs::choose(&s, &limits, None, None)
                .unwrap()
                .append(&mut args);
            assert_eq!(args, ["test", "--jobs", expected, "--", "--ignored"]);
        }
    }
}
