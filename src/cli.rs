use crate::link;
use crate::profile::{Base, Catalog, Profile};
use crate::settings::{before_separator, option};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const HELP: &str = r#"Blink — Oneiron and native Rust builds

  cargo blink quick FILE.rs [-- ARGS]         Compile and run a local std-only Rust experiment.
  cargo blink quick --help                     See checks, tests, editions and incremental settings.
  cargo blink focus [PATH ... | --since REV] [--dependents] [--tests | --all-targets]
  cargo blink focus --align-tests PATH         Include test code and the workspace's feature unifier.
  cargo blink check [Cargo check options]      Type-check only. Use focus for one package.
  cargo blink clippy --no-deps [options]       Run Clippy with a separate warm target. See clippy --help.
  cargo blink dev [Cargo build options]        Build for development. Never launches the program.
  cargo blink dev --for-tests [--preset NAME]  Build the app with the matching test settings.
  cargo blink test [Cargo test options]        Reuse dev for ordinary Rust. Balanced in Oneiron.
  cargo blink test --with-app -p PACKAGE       Prepare Oneiron and run the package's tests.
  cargo blink unit -p PACK [-p PACK ...]      Private library tests. One lean pack on 30fa4f0. See unit --help.
  cargo blink unit --group lean               16 libraries on reviewed graphs including 012a0f1 and 30fa4f0.
  cargo blink unit --group light              19 libraries on earlier reviewed graphs.
  cargo blink unit --group main               Adds Tagging on earlier reviewed workspaces.
  cargo blink release [-j N] [--offline]       Locked production build with Cargo's normal release profile.
  cargo blink doctor [--json]                  Inspect limits and native linker selection.
  cargo blink paths [--json] [--compare FILE]  Check output and intermediate paths across visits.
  cargo blink warm record|pick ... -- check …   Compare compatible warm slots before scheduling.
  cargo blink profiles [--json]                List defaults and optional named profiles.
  cargo blink profiles --derive NAME -p PACKAGE --optimize LIB   Tune a library and its dependencies.
  cargo blink profiles --derive-test NAME -p PACKAGE   Print an optional test catalog as TOML.
  cargo blink split [--check | --diff | --apply]
  cargo blink report FILE [--compare AFTER] [--json]

  --plan                Show a build plan as JSON. No compilation.
  --stage FILE          Oneiron release only. Copy the verified result to a new file.
  --print               Inspect the Cargo command. No compilation.
  -j N, --jobs N        Cargo job count, subject to the memory and profile ceilings.
  --linker NAME         auto (default), cargo, mold or lld. Dev also accepts a linker path.
  --strip               Drop final dev executable symbols. Affects backtraces.
  --preset NAME         Use a dev or test variant from Blink.toml.
  --preset workspace    Reuse Cargo's own dev/test settings and target/debug cache.
  --profiles FILE       Choose the catalog explicitly. Otherwise read it at the workspace root.
  --once                Dev without incremental files, in target/blink-once.
  --balanced            Optimize dependencies for tests or for a matching dev build.
  --for-tests           Build Oneiron with the default or a named test profile, without running it.
  --with-app            Use Oneiron's test features for both steps. --no-run only builds.
  --align-tests         Widen focus to reuse test features. Requires workspace metadata.
  --edit                Reuse dev for tests. Default outside Oneiron. Can slow heavy tests.

  build                 Build using Cargo selectors. At the Oneiron root, default to dev.
  home [options] [-- ARGS]  Older spelling for dev. Only -- also launches Oneiron.
  run, rustc            Forward Cargo options using the dev profile.

Other Rust projects use Cargo's package and target selection. In a standalone
crate, --bin NAME enables final-only linking when the toolchain supports it.
The Oneiron release always selects host-home's oneiron binary.
The release mode cannot take development options or run the result.
Use only the release command's successful output for production.
BLINK_MEMORY_MIB can supply a lower job budget or a hidden sandbox limit.

Examples
  cargo blink --plan dev -j4
  cargo blink focus packs/pack-notes --offline
  cargo blink dev --timings
  cargo blink profiles --derive compact -p core-gate-read --optimize leaf-crypto --also blake3
  cargo blink test -p core-gate-read --lib --locked
  cargo blink test --with-app -p pack-notes -- --test-threads=2
  cargo blink unit -p pack-talk -j3 --test-threads 2
  cargo blink release --timings
"#;

#[derive(Default)]
pub struct Cli {
    pub action: String,
    pub tail: Vec<OsString>,
    pub plan: bool,
    pub print: bool,
    pub for_tests: bool,
    pub with_app: bool,
    pub align_tests: bool,
    pub base: Option<Base>,
    pub link: link::Options,
    pub preset: Option<String>,
    pub catalog: Option<PathBuf>,
    pub stage: Option<PathBuf>,
}

fn value(
    arg: &str,
    key: &str,
    iter: &mut impl Iterator<Item = OsString>,
) -> Result<OsString, String> {
    arg.strip_prefix(key)
        .and_then(|v| v.strip_prefix('='))
        .map(OsString::from)
        .or_else(|| iter.next())
        .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with('-'))
        .ok_or_else(|| format!("{key} requires a value"))
}

// Cargo accepts clusters such as -vr and -qj2. Expose release, selectors
// and job counts before choosing a profile or applying the sandbox ceiling.
// Leave the value of -F, -p, -j etc. intact, including attached values.
fn cargo_option(tail: &mut Vec<OsString>, arg: OsString) {
    let Some(mut rest) = arg.to_str().and_then(|s| s.strip_prefix('-')) else {
        tail.push(arg);
        return;
    };
    if !rest.starts_with(['q', 'v', 'r']) || rest.len() == 1 {
        tail.push(arg);
        return;
    }
    while rest.starts_with(['q', 'v', 'r']) {
        tail.push(format!("-{}", &rest[..1]).into());
        rest = &rest[1..];
    }
    if !rest.is_empty() {
        tail.push(format!("-{rest}").into());
    }
}

impl Cli {
    pub fn parse(input: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut iter = input.into_iter().peekable();
        if iter.peek().is_some_and(|s| s == "blink") {
            iter.next();
        }
        let mut c = Self::default();
        while let Some(arg) = iter.next() {
            if arg == "--" {
                c.tail.push(arg);
                c.tail.extend(iter);
                break;
            }
            let raw = arg.to_str().unwrap_or("");
            let key = raw.split('=').next().unwrap_or("");
            match raw {
                "--plan" => c.plan = true,
                "--print" => c.print = true,
                "--strip" => c.link.strip = true,
                "--for-tests" => c.for_tests = true,
                "--with-app" => c.with_app = true,
                "--align-tests" => c.align_tests = true,
                "--edit" | "--once" | "--balanced" => {
                    let b = match raw {
                        "--once" => Base::Once,
                        "--balanced" => Base::Test,
                        _ => Base::Dev,
                    };
                    if c.base.replace(b).is_some_and(|old| old != b) {
                        return Err("choose one of --edit, --once or --balanced".into());
                    }
                }
                _ if key == "--linker" => {
                    if c.link.linker.replace(value(raw, key, &mut iter)?).is_some() {
                        return Err("pass --linker once".into());
                    }
                }
                _ if key == "--stage" => {
                    if c.stage
                        .replace(value(raw, key, &mut iter)?.into())
                        .is_some()
                    {
                        return Err("pass --stage once".into());
                    }
                }
                _ if key == "--profiles" => {
                    if c.catalog
                        .replace(value(raw, key, &mut iter)?.into())
                        .is_some()
                    {
                        return Err("pass --profiles once".into());
                    }
                }
                _ if key == "--preset" => {
                    let name = value(raw, key, &mut iter)?
                        .into_string()
                        .map_err(|_| "expected a UTF-8 preset")?;
                    if c.preset.replace(name).is_some() {
                        return Err("pass --preset once".into());
                    }
                }
                _ if c.action.is_empty() && (key == "--jobs" || raw.starts_with("-j")) => {
                    if matches!(raw, "-j" | "--jobs") {
                        c.tail.push(arg);
                        c.tail.push(iter.next().ok_or("jobs requires a value")?);
                    } else {
                        c.tail.push(arg);
                    }
                }
                _ if c.action.is_empty() => {
                    c.action = arg.into_string().map_err(|_| "expected a UTF-8 command")?;
                    // These helpers have closed argument lists. Let them reject
                    // unsupported flags, including any in place of option values.
                    if matches!(c.action.as_str(), "unit" | "quick" | "warm") {
                        c.tail.extend(iter);
                        break;
                    }
                }
                _ if matches!(
                    c.action.as_str(),
                    "check"
                        | "clippy"
                        | "focus"
                        | "home"
                        | "dev"
                        | "build"
                        | "test"
                        | "run"
                        | "rustc"
                        | "release"
                ) =>
                {
                    cargo_option(&mut c.tail, arg)
                }
                _ => c.tail.push(arg),
            }
        }
        if c.action.is_empty() {
            c.action = "--help".into();
        }
        if c.plan && c.print {
            return Err("choose either --plan or --print".into());
        }
        if c.action == "unit" && c.print {
            return Err("unit creates a temporary workspace. Inspect it with --plan".into());
        }
        if c.align_tests && c.action != "focus" {
            return Err("use --align-tests with focus".into());
        }
        if c.with_app
            && (c.action != "test"
                || c.preset.as_deref() == Some("workspace")
                || c.base.is_some_and(|base| base != Base::Test))
        {
            return Err(
                "use test --with-app with the default or a named Blink test profile".into(),
            );
        }
        if c.stage.is_some()
            && (c.action != "release" || option(&c.tail, "--message-format").is_some())
        {
            return Err("--stage requires release and manages its own Cargo message format".into());
        }
        if c.base.is_some() && c.preset.is_some() {
            return Err("choose a preset or a built-in profile flag".into());
        }
        if c.for_tests
            && (!matches!(c.action.as_str(), "dev" | "build")
                || c.base.is_some()
                || c.preset.as_deref() == Some("workspace"))
        {
            return Err(
                "use dev --for-tests alone or with --preset NAME for a test profile".into(),
            );
        }
        if c.catalog.is_some() && c.preset.is_none() && c.action != "profiles" {
            return Err("use --profiles FILE with --preset NAME or profiles".into());
        }
        if c.action == "warm" && (c.print || c.plan) {
            return Err("use warm pick before scheduling a build".into());
        }
        if c.action == "quick" && c.print {
            return Err("quick uses --plan before the command".into());
        }
        if c.action == "paths" && c.print {
            return Err("paths accepts --json or --compare FILE".into());
        }
        if matches!(
            c.action.as_str(),
            "profiles"
                | "doctor"
                | "report"
                | "split"
                | "release"
                | "unit"
                | "paths"
                | "quick"
                | "warm"
        ) && (c.base.is_some() || c.preset.is_some() || c.link.active())
        {
            return Err(format!(
                "{} does not accept profile, linker or strip overrides",
                c.action
            ));
        }
        if c.plan
            && matches!(
                c.action.as_str(),
                "profiles" | "doctor" | "report" | "split" | "paths"
            )
        {
            return Err("--plan applies only to Cargo commands".into());
        }
        Ok(c)
    }

    pub fn profiles(&self, root: &Path) -> Result<Catalog, String> {
        let default = root.join("Blink.toml");
        match &self.catalog {
            Some(path) => Catalog::load(path),
            None if default.try_exists().map_err(|e| e.to_string())? => Catalog::load(&default),
            None => Ok(Catalog::empty()),
        }
    }

    pub fn profile(&self, root: &Path, oneiron: bool) -> Result<Option<Profile>, String> {
        if self.action == "release" || self.preset.as_deref() == Some("workspace") {
            return Ok(None);
        }
        let test = self.action == "test" || self.for_tests;
        if let Some(name) = &self.preset {
            let p = self.profiles(root)?.resolve(name, oneiron)?;
            if (p.base == Base::Test) != test {
                if !test && matches!(self.action.as_str(), "dev" | "build") {
                    if !oneiron {
                        return Err(format!(
                            "profile {name:?} is for tests. Use test --preset {name} or dev --balanced for the default test profile"
                        ));
                    }
                    return Err(format!(
                        "profile {name:?} is for tests. To prepare Oneiron, use dev --for-tests with that preset"
                    ));
                }
                return Err(format!(
                    "profile {name:?} is for {} commands",
                    if p.base == Base::Test { "test" } else { "dev" }
                ));
            }
            return Ok(Some(p));
        }
        Ok(Some(Profile::builtin(
            self.base.unwrap_or(if test && oneiron {
                Base::Test
            } else {
                Base::Dev
            }),
            oneiron,
        )))
    }

    pub fn as_json(&self) -> Result<bool, String> {
        match self.tail.as_slice() {
            [] => Ok(false),
            [x] if x == "--json" => Ok(true),
            _ => Err(format!("usage: cargo blink {} [--json]", self.action)),
        }
    }
}

pub fn workspace(start: &Path) -> PathBuf {
    let mut nearest = None;
    for dir in start.ancestors() {
        let file = dir.join("Cargo.toml");
        if file.is_file() {
            nearest.get_or_insert(dir);
            if dir.join("hosts/home/Cargo.toml").is_file()
                || std::fs::read_to_string(file).is_ok_and(|t| {
                    t.lines()
                        .any(|l| l.split('#').next().unwrap_or("").trim() == "[workspace]")
                })
            {
                return dir.to_owned();
            }
        }
        if dir.join(".git").exists() {
            break;
        }
    }
    nearest.unwrap_or(start).to_owned()
}

pub fn has_selection(tail: &[OsString]) -> bool {
    before_separator(tail).iter().any(|s| {
        let raw = s.to_string_lossy();
        raw.starts_with("-p")
            || matches!(
                raw.split('=').next().unwrap_or(""),
                "--package"
                    | "--workspace"
                    | "--all"
                    | "--exclude"
                    | "--lib"
                    | "--bin"
                    | "--bins"
                    | "--example"
                    | "--examples"
                    | "--test"
                    | "--tests"
                    | "--bench"
                    | "--benches"
                    | "--all-targets"
                    | "--manifest-path"
            )
    })
}

// Existing far-cargo invocations often spell out the binary. Preserve
// arbitrary Cargo selections, including -p host-home without --bin.
pub fn explicit_home(tail: &[OsString]) -> Option<Vec<OsString>> {
    let mut kept = Vec::new();
    let mut bin = false;
    let mut pkg = false;
    let mut it = tail.iter();
    while let Some(arg) = it.next() {
        let text = arg.to_str()?;
        if text == "--" {
            return None;
        }
        let key = text.split('=').next()?;
        if key == "--bin" || key == "--package" || text.starts_with("-p") {
            let value = if let Some(v) = text.split_once('=') {
                v.1
            } else if let Some(v) = text.strip_prefix("-p").filter(|v| !v.is_empty()) {
                v
            } else {
                it.next()?.to_str()?
            };
            if key == "--bin" {
                if bin || value != "oneiron" {
                    return None;
                }
                bin = true;
            } else {
                if pkg || value != "host-home" {
                    return None;
                }
                pkg = true;
            }
        } else {
            kept.push(arg.clone());
        }
    }
    (bin && !has_selection(&kept)).then_some(kept)
}

/// An unrelated workspace may also have a hosts/home directory.
pub fn oneiron_root(root: &Path) -> bool {
    let home = root.join("hosts/home");
    home.join("src/main.rs").is_file()
        && std::fs::read_to_string(home.join("Cargo.toml"))
            .ok()
            .and_then(|s| s.parse::<toml::Table>().ok())
            .is_some_and(|doc| {
                doc.get("package")
                    .and_then(|p| p.get("name"))
                    .and_then(|n| n.as_str())
                    == Some("host-home")
                    && doc
                        .get("bin")
                        .and_then(|b| b.as_array())
                        .is_some_and(|bins| {
                            bins.iter().any(|b| {
                                b.get("name").and_then(|v| v.as_str()) == Some("oneiron")
                                    && b.get("path").and_then(|v| v.as_str()) == Some("src/main.rs")
                            })
                        })
            })
}

/// 'cargo rustc -- ARGS' accepts only one target. Never narrow the requested
/// build to obtain this fast path. Leave all workspace selection to Cargo.
pub fn standalone_bin(root: &Path, tail: &[OsString]) -> bool {
    let mut bin = false;
    let mut it = before_separator(tail).iter();
    while let Some(arg) = it.next() {
        let Some(raw) = arg.to_str() else {
            return false;
        };
        let (key, inline) = raw
            .split_once('=')
            .map_or((raw, None), |(k, v)| (k, Some(v)));
        if key == "--bin" {
            let name = inline.or_else(|| it.next().and_then(|v| v.to_str()));
            if bin
                || !name.is_some_and(|n| {
                    !n.is_empty() && !n.starts_with('-') && !n.contains(['*', '?', '[', ']'])
                })
            {
                return false;
            }
            bin = true;
        } else if has_selection(std::slice::from_ref(arg)) {
            return false;
        }
    }
    bin && std::fs::read_to_string(root.join("Cargo.toml"))
        .ok()
        .and_then(|s| s.parse::<toml::Table>().ok())
        .is_some_and(|t| t.contains_key("package") && !t.contains_key("workspace"))
}

fn release_params(tail: &[OsString], oneiron: bool) -> Result<(), String> {
    // Positive list. No --profile, --config, -Z, other packages or trailing
    // compiler/program arguments can change what "release" means.
    let mut iter = tail.iter();
    while let Some(item) = iter.next() {
        let s = item.to_str().ok_or("non-UTF8 option in release")?;
        let (key, eq) = s.split_once('=').map_or((s, false), |(k, _)| (k, true));
        match key {
            "--offline" | "--locked" | "--frozen" | "--timings" | "--quiet" | "-q"
            | "--verbose" | "-v" | "-vv"
                if !eq => {}
            "--workspace" | "--all" | "--lib" | "--bins" if !oneiron && !eq => {}
            "-p" | "--package" | "--bin" | "--exclude" | "--manifest-path" if !oneiron => {
                s.split_once('=')
                    .map(|(_, v)| v)
                    .or_else(|| iter.next().and_then(|v| v.to_str()))
                    .filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or_else(|| format!("{key} requires a value"))?;
            }
            _ if !oneiron
                && s.strip_prefix("-p")
                    .is_some_and(|v| !v.is_empty() && !v.starts_with('-')) => {}
            _ if key == "--features" || s.starts_with("-F") => {
                let value = if let Some(rest) = s.strip_prefix("-F").filter(|s| !s.is_empty()) {
                    Some(rest.strip_prefix('=').unwrap_or(rest))
                } else {
                    s.strip_prefix("--features=")
                }
                .or_else(|| iter.next().and_then(|v| v.to_str()))
                .filter(|v| !v.is_empty() && !v.starts_with('-'))
                .ok_or_else(|| format!("{key} requires a value"))?;
                // Core Gate reserves this switch for its test crate. Keep ordinary
                // production feature selections and the normal release profile.
                for feature in value.split(|c: char| c == ',' || c.is_whitespace()) {
                    if oneiron
                        && matches!(
                            feature,
                            "core-gate/opened_for_its_tests"
                                | "core-gate?/opened_for_its_tests"
                                | "opened_for_its_tests"
                        )
                    {
                        return Err("core-gate/opened_for_its_tests belongs to tests and cannot be enabled for a release".into());
                    }
                }
            }
            "--target-dir" | "--color" | "--message-format" | "--target" => {
                if !eq
                    && !iter
                        .next()
                        .is_some_and(|v| !v.is_empty() && !v.to_string_lossy().starts_with('-'))
                {
                    return Err(format!("{key} requires a value"));
                }
            }
            "--all-features" | "--no-default-features" if !eq => {}
            _ => {
                return Err(format!(
                    "unsupported release option {s:?}. Use cargo build --release directly for other options"
                ));
            }
        }
    }
    Ok(())
}

pub fn invocation(
    action: &str,
    tail: &[OsString],
    profile: Option<&Profile>,
    oneiron: bool,
) -> Result<Vec<OsString>, String> {
    let cargo = before_separator(tail);
    let run = cargo.len() != tail.len();
    if action == "release" {
        release_params(tail, oneiron)?;
        let mut args = vec!["build".into(), "--release".into()];
        if oneiron {
            home_args(&mut args, tail);
        } else {
            if !locked(tail) {
                args.push("--locked".into());
            }
            args.extend_from_slice(tail);
        }
        return Ok(args);
    }
    if matches!(action, "dev" | "check-home") && run {
        let launch = if oneiron { "home" } else { "run" };
        return Err(format!(
            "dev and check are build-only. Use {launch} -- ARGS to launch explicitly"
        ));
    }
    let product = matches!(action, "home" | "check-home") || (action == "dev" && oneiron);
    let sub = match action {
        "home" if run => "run",
        "home" | "dev" => "build",
        "check-home" => "check",
        "build" | "check" | "run" | "test" | "rustc" => action,
        _ => return Err(format!("unknown command {action:?}. Try --help")),
    };
    if cargo.iter().any(|a| {
        matches!(a.to_str(), Some("-r" | "--release" | "--profile"))
            || a.to_string_lossy().starts_with("--profile=")
    }) {
        return Err("Blink manages profiles. Use cargo blink release for production or --preset NAME for a custom dev/test profile".into());
    }
    if product && has_selection(tail) {
        return Err("this command always selects Oneiron. Use build or check with explicit Cargo package selectors".into());
    }
    let mut args = vec![sub.into()];
    // The explicit workspace preset keeps Cargo's built-in dev or test profile
    // and its debug directory. Only the release branch above can use release.
    if let Some(profile) = profile {
        profile.append(&mut args);
    }
    if product {
        home_args(&mut args, tail);
    } else {
        if oneiron && matches!(action, "check" | "test" | "build") && !locked(tail) {
            args.push("--locked".into());
        }
        args.extend_from_slice(tail);
    }
    Ok(args)
}

fn locked(tail: &[OsString]) -> bool {
    before_separator(tail)
        .iter()
        .any(|s| s == "--locked" || s == "--frozen")
}
fn home_args(args: &mut Vec<OsString>, tail: &[OsString]) {
    args.extend(["-p", "host-home", "--bin", "oneiron"].map(OsString::from));
    if !locked(tail) {
        args.push("--locked".into());
    }
    args.extend_from_slice(tail);
}

pub fn target_notice(
    s: &crate::settings::Settings,
    root: &Path,
    profile: &str,
    tail: &[OsString],
) -> Option<PathBuf> {
    if s.unknown || (s.target_dir.is_none() && option(tail, "--manifest-path").is_some()) {
        return None;
    }
    let mut base = s.target_dir.clone().unwrap_or_else(|| root.join("target"));
    if let Some(t) = s.target.as_deref() {
        if t.contains(['/', '\\', '<']) || t == ".." || t.ends_with(".json") {
            return None;
        }
        base.push(t);
    }
    Some(base.join(profile))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(raw: &[&str]) -> Vec<OsString> {
        raw.iter().map(OsString::from).collect()
    }
    fn invocation(action: &str, tail: &[OsString]) -> Result<Vec<OsString>, String> {
        super::invocation(
            action,
            tail,
            Some(&Profile::builtin(Base::Dev, false)),
            false,
        )
    }
    #[test]
    fn release_selects_exactly_the_product() {
        let a = super::invocation("release", &[], None, true).unwrap();
        assert_eq!(
            a,
            [
                "build",
                "--release",
                "-p",
                "host-home",
                "--bin",
                "oneiron",
                "--locked"
            ]
        );
        for bad in [
            "--",
            "--config",
            "--profile=low",
            "--debug",
            "-r",
            "-p",
            "--workspace",
            "--lib",
            "--artifact-dir",
            "--dry-run",
        ] {
            assert!(super::invocation("release", &args(&[bad]), None, true).is_err());
        }
    }
    #[test]
    fn balanced_has_a_separate_incremental_cache() {
        let v = super::invocation(
            "test",
            &args(&["-p", "core-gate-read"]),
            Some(&Profile::builtin(Base::Test, true)),
            true,
        )
        .unwrap();
        assert!(v.contains(&OsString::from("profile.blink-balanced.incremental=true")));
        assert!(v.contains(&OsString::from(
            r#"profile.blink-balanced.package."*".opt-level=1"#
        )));
        assert!(v.contains(&OsString::from(
            "profile.blink-balanced.package.leaf-crypto.opt-level=1"
        )));
        assert!(v.contains(&OsString::from("blink-balanced")));
        assert!(!v.contains(&OsString::from("blink")));
        assert!(v.ends_with(&args(&["-p", "core-gate-read"])));
    }
    #[test]
    fn once_has_a_separate_directory() {
        let v = super::invocation("home", &[], Some(&Profile::builtin(Base::Once, true)), true)
            .unwrap();
        assert!(v.contains(&OsString::from("profile.blink-once.incremental=false")));
        assert!(v.contains(&OsString::from("blink-once")));
        assert!(!v.contains(&OsString::from("blink")));
    }
    #[test]
    fn only_explicit_home_selects_the_product() {
        let v = invocation("home", &[]).unwrap();
        assert_eq!(v[0], "build");
        assert!(v.ends_with(&args(&["-p", "host-home", "--bin", "oneiron", "--locked"])));
        assert!(
            !invocation("build", &[])
                .unwrap()
                .contains(&"host-home".into())
        );
    }
    #[test]
    fn cargo_and_program_flags_stay_separate() {
        let a = args(&["--locked", "--", "--release", "--profile", "x y"]);
        let v = invocation("home", &a).unwrap();
        assert_eq!(v[0], "run");
        assert!(v.ends_with(&a));
        assert_eq!(v.iter().filter(|s| *s == "--locked").count(), 1);
        assert!(invocation("test", &args(&["-p", "app", "--", "-r"])).is_ok());
    }
    #[test]
    fn dev_profile_is_never_used_for_a_release() {
        for s in ["-r", "--release", "--profile", "--profile=release"] {
            assert!(invocation("build", &args(&[s])).is_err());
        }
        assert!(invocation("clean", &[]).is_err());
    }
    #[test]
    fn clustered_release_is_rejected_even_for_the_workspace_preset() {
        for arg in ["-qr", "-vr", "-rv", "-vvr", "-vrj2"] {
            let parsed = Cli::parse(args(&["build", "--preset", "workspace", arg])).unwrap();
            assert!(super::invocation("build", &parsed.tail, None, true).is_err());
        }
    }

    #[test]
    fn clustered_jobs_and_selectors_leave_values_and_app_args_intact() {
        let mut parsed = Cli::parse(args(&[
            "test", "-qj2", "-preader", "-Fjar", "--", "-qj3", "-vr",
        ]))
        .unwrap();
        assert_eq!(
            crate::settings::take_jobs(&mut parsed.tail)
                .unwrap()
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            parsed.tail,
            args(&["-q", "-preader", "-Fjar", "--", "-qj3", "-vr"])
        );
        let build = Cli::parse(args(&["build", "-vvpreader"])).unwrap();
        assert!(has_selection(&build.tail));
        assert_eq!(build.tail, args(&["-v", "-v", "-preader"]));
    }
}
