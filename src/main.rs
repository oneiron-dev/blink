//! Plan a regular Cargo invocation and let Cargo and rustc validate freshness.
mod app_tests;
mod cli;
mod derive;
mod focus;
mod limits;
mod link;
mod lint;
mod paths;
mod profile;
mod quick;
mod report;
mod settings;
mod split;
mod stage;
mod warm;

use cli::Cli;
use limits::Limits;
use link::Scope;
use profile::Base;
use serde_json::json;
use settings::{Jobs, Settings};
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::{Command, ExitCode};

fn report(args: &[OsString]) -> Result<(), String> {
    let mut params = args;
    let json = params.last().is_some_and(|s| s == "--json");
    if json {
        params = &params[..params.len() - 1];
    }
    match params {
        [path] => report::show(Path::new(path), json),
        [a, flag, b] if flag == "--compare" => report::compare(Path::new(a), Path::new(b), json),
        _ => Err("usage: cargo blink report FILE [--compare AFTER] [--json]".into()),
    }
}

#[cfg(unix)]
fn unit(c: &Cli) -> Result<ExitCode, String> {
    use std::os::unix::process::CommandExt;

    // A copied binary carries the same guarded helper as the source kit.
    // Give it this executable for the nested test command, even off PATH.
    let blink = env::current_exe().map_err(|e| format!("cannot locate cargo-blink ({e})"))?;
    let mut python = Command::new("python3");
    python
        .args(["-I", "-B", "-c", include_str!("../labs/pack-unit/unit.py")])
        .arg(blink);
    if c.plan {
        python.arg("--plan");
    }
    python.args(&c.tail);
    Err(format!(
        "unit requires Python 3.11+ on Unix. Could not start python3 ({})",
        python.exec()
    ))
}

fn profiles(c: &Cli, root: &Path) -> Result<(), String> {
    let tune = c.tail.first().is_some_and(|a| a == "--derive");
    if tune || c.tail.first().is_some_and(|a| a == "--derive-test") {
        if c.catalog.is_some() || c.print {
            return Err(
                "profile generation emits a new standalone catalog. Remove --profiles and --print"
                    .into(),
            );
        }
        return if tune {
            derive::tune(&c.tail[1..])
        } else {
            derive::run(&c.tail[1..])
        };
    }
    let list = c.profiles(root)?.list(cli::oneiron_root(root))?;
    if c.as_json()? {
        println!(
            "{}",
            json!({"version":1,"profiles":list,
              "workspace":{"cargo_profiles":["dev","test"],"directory":"debug","customizable":false},
              "release":{"cargo_profile":"release","locked":true,"customizable":false}})
        );
    } else {
        for (name, p) in list {
            println!(
                "{name:18} {:22} {:?}  opt={} deps={} incremental={}",
                p.name, p.base, p.opt_level, p.dependencies, p.incremental
            );
        }
        println!(
            "workspace          dev or test            Cargo settings in target/debug (fixed)"
        );
        println!("release            release                Cargo --release --locked (fixed)");
    }
    Ok(())
}

fn doctor(c: &Cli, s: &Settings, limits: &Limits, root: &Path) -> Result<(), String> {
    let jobs = Jobs::choose(s, limits, None, None)?;
    let choice = c.link.select(
        if cli::oneiron_root(root) {
            Scope::Home
        } else {
            Scope::Generic
        },
        s,
    )?;
    let dir = cli::target_notice(s, root, "blink", &c.tail);
    if c.as_json()? {
        println!(
            "{}",
            json!({"version":env!("CARGO_PKG_VERSION"),"limits":limits,"jobs":jobs,"dev_linker":choice,"dev_directory":dir,"release_linker":"cargo","release_override":s.risky_release,"opaque_config":s.unknown})
        );
    } else {
        println!(
            "Blink {}   {} {}",
            env!("CARGO_PKG_VERSION"),
            env::consts::OS,
            env::consts::ARCH
        );
        println!(
            "{} available CPUs, {} Cargo jobs ({})",
            limits.cpu,
            jobs.effective
                .map_or_else(|| "configured".into(), |n| n.to_string()),
            jobs.source
        );
        let mem = |v: Option<u64>| {
            v.map_or_else(|| "unavailable or unlimited".into(), |n| format!("{n} MiB"))
        };
        println!(
            "Cgroup {}   high {}   max {}   budget {}",
            limits.cgroup,
            mem(limits.memory_high_mib),
            mem(limits.memory_max_mib),
            mem(limits.budget_mib)
        );
        println!(
            "Dev linker {} ({})   Release linker managed by Cargo",
            choice.name, choice.reason
        );
        if let Some(path) = dir {
            println!("Dev directory {}", path.display());
        }
        if s.risky_release {
            println!("Detected an optimization override. Review release flags before building.");
        }
        if s.unknown {
            println!(
                "Additional Cargo configuration detected. Automatic linker and jobs may defer to Cargo."
            );
        }
        if limits.cgroup == "unavailable" {
            println!("For a hidden memory ceiling set BLINK_MEMORY_MIB or pass -j.");
        }
    }
    Ok(())
}

fn execute() -> Result<ExitCode, String> {
    let mut c = Cli::parse(env::args_os().skip(1))?;
    let cwd = env::current_dir().map_err(|e| e.to_string())?;
    let root = cli::workspace(&cwd);
    match c.action.as_str() {
        "--help" | "-h" | "help" => println!("{}", cli::HELP),
        "--version" | "-V" => println!("cargo-blink {}", env!("CARGO_PKG_VERSION")),
        "paths" => return paths::run(&c.tail),
        "warm" => return warm::run(&c.tail),
        "clippy" => return lint::run(c, &cwd, &root),
        "quick" => return quick::run(&c, &root, &cwd),
        "report" => report(&c.tail)?,
        "split" => split::run(&c.tail, c.print)?,
        #[cfg(unix)]
        "unit" => return unit(&c),
        #[cfg(not(unix))]
        "unit" => return Err("unit requires Python 3.11+ on Unix".into()),
        "profiles" => profiles(&c, &root)?,
        "doctor" => {
            let mut s = Settings::read(&cwd, &[]);
            s.inspect_release(&root);
            doctor(&c, &s, &Limits::detect()?, &root)?
        }
        "check" | "focus" | "dev" | "home" | "test" | "build" | "rustc" | "run" | "release" => {
            let exe = env::var_os("CARGO").unwrap_or_else(|| OsStr::new("cargo").to_owned());
            // Cargo discovers config from the invocation directory even when
            // another workspace owns the manifest and its Blink profiles.
            let root = if let Some(path) = settings::option(&c.tail, "--manifest-path") {
                let manifest = cwd.join(path);
                let parent = manifest.parent().ok_or("expected a manifest file path")?;
                let parent = parent
                    .canonicalize()
                    .map_err(|e| format!("manifest directory {}: {e}", parent.display()))?;
                cli::workspace(&parent)
            } else {
                root
            };
            let oneiron = cli::oneiron_root(&root);
            if c.stage.is_some() && !oneiron {
                return Err("--stage verifies the Oneiron executable only. Use release without --stage for this project".into());
            }
            if oneiron && cwd == root && c.action == "build" {
                if let Some(tail) = cli::explicit_home(&c.tail) {
                    c.tail = tail;
                }
            }
            let product = oneiron && cwd == root && !cli::has_selection(&c.tail);
            let action = match c.action.as_str() {
                "build" if product => "dev",
                "check" if product => "check-home",
                "focus" => "check",
                other => other,
            };
            if c.for_tests && (!product || action != "dev") {
                return Err(
                    "use dev --for-tests at the Oneiron root without other target selectors".into(),
                );
            }
            let p = c.profile(&root, oneiron)?;
            let (profile, subdir) = match p.as_ref() {
                Some(p) => (p.name.as_str(), p.name.as_str()),
                None if action == "release" => ("release", "release"),
                None if action == "test" => ("test", "debug"),
                None => ("dev", "debug"),
            };
            let asked = settings::take_jobs(&mut c.tail)?;
            let mut s = Settings::read(&cwd, &c.tail);
            if c.for_tests {
                app_tests::check_program(&s)?;
            }
            if action == "release" && oneiron {
                s.inspect_release(&root);
                if s.risky_release {
                    return Err("found a release optimization or debug-assertion override in the workspace, environment or Cargo config. Review it before shipping or use cargo build --release directly".into());
                }
            }
            let limits = Limits::detect()?;
            let jobs = Jobs::choose(&s, &limits, asked, p.as_ref().and_then(|p| p.max_jobs))?;
            let pair = if c.with_app {
                if !oneiron || cwd != root {
                    return Err("test --with-app requires the Oneiron workspace root".into());
                }
                Some(app_tests::Pair::new(&root, &c.tail, &s)?)
            } else {
                None
            };
            let focused;
            let tail = if c.action == "focus" {
                focused = focus::check_args(&exe, &c.tail, c.align_tests)?;
                focused.as_slice()
            } else if let Some(p) = &pair {
                p.tests.as_slice()
            } else {
                &c.tail
            };
            let mut args = cli::invocation(action, tail, p.as_ref(), oneiron)?;
            if c.stage.is_some() {
                args.push("--message-format=json-render-diagnostics".into());
            }
            jobs.append(&mut args);
            let home = (action == "home" || (oneiron && action == "dev")) && args[0] == "build";
            let generic = !oneiron && matches!(action, "build" | "dev");
            let single = home || (generic && cli::standalone_bin(&root, tail));
            let balanced = p.as_ref().is_some_and(|p| p.base == Base::Test);
            let scope = match (single, balanced) {
                (true, false) => Scope::Home,
                (true, true) => Scope::BalancedHome,
                (false, true) => Scope::Balanced,
                (false, false) if generic || (!oneiron && matches!(action, "test" | "check")) => {
                    Scope::Generic
                }
                (false, false) => Scope::None,
            };
            let linker = c.link.select(scope, &s)?;
            linker.apply(&mut args)?;
            let prepare_args = if let Some(pair) = &pair {
                let mut prepare = cli::invocation("test", &pair.prepare, p.as_ref(), true)?;
                jobs.append(&mut prepare);
                linker.apply(&mut prepare)?;
                Some(prepare)
            } else {
                None
            };
            let out_dir = cli::target_notice(&s, &root, subdir, tail);
            // Oneiron discovers its program from the test executable's ancestors.
            // Keep the requested target and use the same root for this pair's
            // intermediates. A split deps/ tree could find an unrelated oneiron.
            let app_dir = if pair.is_some() && s.custom_build_dir {
                let dir = out_dir
                    .as_deref()
                    .and_then(Path::parent)
                    .filter(|d| d.is_absolute())
                    .and_then(Path::to_str)
                    .filter(|s| !s.contains(['{', '}']))
                    .ok_or(
                        "test --with-app needs a literal UTF-8 target directory without braces",
                    )?;
                Some(dir)
            } else {
                None
            };
            let binary = out_dir
                .as_ref()
                .filter(|_| {
                    (action == "home" || (oneiron && matches!(action, "dev" | "release")))
                        && s.target.is_none()
                })
                .map(|dir| dir.join("oneiron"));
            let mode = match action {
                "test" => "test",
                "release" => "release",
                "check" | "check-home" => "check",
                _ => "dev",
            };
            let forced = p.as_ref().is_some_and(|x| !x.incremental);
            let mut overrides = std::collections::BTreeMap::new();
            if forced {
                overrides.insert("CARGO_INCREMENTAL", "0");
            }
            if let Some(dir) = app_dir {
                overrides.insert("CARGO_BUILD_BUILD_DIR", dir);
            }
            let command = |args: &[OsString]| {
                let mut cmd = Command::new(&exe);
                cmd.args(args).envs(&overrides);
                cmd
            };
            let mut cmd = command(&args);
            if c.plan {
                let as_text = |s: &OsString| {
                    s.to_str()
                        .map(str::to_string)
                        .ok_or("a JSON plan needs UTF-8 arguments")
                };
                let prepare = prepare_args
                    .as_ref()
                    .map(|args| args.iter().map(as_text).collect::<Result<Vec<_>, _>>())
                    .transpose()?;
                println!(
                    "{}",
                    json!({
                        "schema":1,"version":env!("CARGO_PKG_VERSION"),"mode":mode,"command":c.action,
                        "stage":c.stage,"preset":c.preset,
                        "for_tests":c.for_tests,
                        "align_tests":c.align_tests,"with_app":c.with_app,"prepare_args":prepare,
                        "production":action=="release","profile":profile,"tuning":p,
                        "jobs":jobs,"limits":limits,"linker":linker,"output_dir":out_dir,"binary":binary,
                        "cargo":as_text(&exe)?,"args":args.iter().map(as_text).collect::<Result<Vec<_>,_>>()?,
                        "env":overrides,
                    })
                );
                return Ok(ExitCode::SUCCESS);
            }
            if c.print {
                if let Some(prepare) = &prepare_args {
                    println!("{:?} &&", command(prepare));
                }
                println!("{cmd:?}");
                return Ok(ExitCode::SUCCESS);
            }
            if !settings::before_separator(tail)
                .iter()
                .any(|v| v == "--quiet" || v == "-q")
            {
                let label = match mode {
                    "release" => "RELEASE · locked, Cargo release profile",
                    "dev" if c.for_tests => "TEST APP · development only",
                    "test" if c.with_app => "TEST WITH APP · test features only · do not ship",
                    "test" => "TEST · development only",
                    "check" => "CHECK · no application binary",
                    _ => "DEV · do not ship",
                };
                let jobs_text = jobs
                    .effective
                    .map_or_else(|| "Cargo".into(), |n| n.to_string());
                eprintln!(
                    "blink: {label} · {profile} · jobs {jobs_text}{} · linker {}",
                    if jobs.limited { " (capped)" } else { "" },
                    linker.name
                );
                if let Some(dir) = app_dir {
                    eprintln!(
                        "blink: --with-app keeps the program and harnesses together in {dir}"
                    );
                }
                if let Some(path) = binary {
                    eprintln!("blink: expected output {}", path.display());
                }
            }
            if let Some(dest) = c.stage.as_deref() {
                return stage::run(&mut cmd, dest, &root);
            }
            if let Some(pair) = &pair {
                pair.preflight(&exe, &root)?;
            }
            if let Some(prepare) = prepare_args {
                let dir = out_dir
                    .as_deref()
                    .ok_or("cannot verify the test app target directory")?;
                if let Some(failed) = app_tests::prepare(&mut command(&prepare), &root, dir)? {
                    return Ok(failed);
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                return Err(format!("could not start Cargo ({})", cmd.exec()));
            }
            #[cfg(not(unix))]
            {
                let status = cmd
                    .status()
                    .map_err(|e| format!("could not start Cargo ({e})"))?;
                return Ok(ExitCode::from(status.code().unwrap_or(1) as u8));
            }
        }
        other => return Err(format!("unknown command {other:?}. Try --help")),
    }
    Ok(ExitCode::SUCCESS)
}
fn main() -> ExitCode {
    // Only the lint snapshot helper calls this. It is not part of the CLI.
    #[cfg(target_os = "linux")]
    if let Some(args) = lint::inventory::arguments() {
        return lint::inventory::run(&args);
    }
    match execute() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("blink: {e}");
            ExitCode::from(2)
        }
    }
}
