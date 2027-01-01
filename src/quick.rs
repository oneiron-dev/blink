//! A single native rustc invocation for a std-only binary, with Rust handling all freshness.
//! Each invocation gets a new executable. Only rustc's own incremental state persists.
use crate::{Cli, Jobs, Limits, Settings, settings};
use serde_json::json;
use std::collections::hash_map::DefaultHasher;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};
use std::time::Instant;

const HELP: &str = "cargo blink quick [options] FILE.rs [-- ARGS]

  Run a native std-only Rust program, with ordinary mod files beside the entry point.
  Development only. Direct rustc bypasses Cargo features, dependencies, build scripts,
  wrappers and rustflags. Use RUSTC to specify the host compiler.
  Use cargo blink run for a Cargo package. Use cargo blink release to ship.

  --check               Typecheck only. No executable.
  --test                Compile and run rustc's test harness.
  --opt 0|1|2|3         Optimize the experiment. Default 2, with debug and overflow checks.
  --edition YEAR        Rust edition (2015, 2018, 2021 or 2024). Default 2024.
  --portable            Use rustc's default CPU instead of the current host.
  --dynamic             Prefer shared Rust libraries, with rpath. Linux GNU only.
  --cache-dir PATH      Parent of blink-quick. Falls back to BLINK_QUICK_DIR,
                        then the configured Cargo build/target. Keep it private.
  --timings             One JSON timing line on stderr after an attempted build.
  --plan                Show options and incremental directory. No compilation.
  -j N                  Cap compiler jobs. With a parent jobserver, use one job.
  --                    Pass everything that follows to the program or test harness.";

#[derive(Clone, Copy, Hash, PartialEq)]
enum Mode {
    Run,
    Check,
    Test,
}
impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Check => "check",
            Self::Test => "test",
        }
    }
}

struct Output {
    dir: PathBuf,
    file: PathBuf,
}

impl Output {
    fn create(root: &Path, check: bool) -> Result<Self, String> {
        fs::create_dir_all(root)
            .map_err(|e| format!("cannot create quick directory {} ({e})", root.display()))?;
        for n in 0..100 {
            // The output path affects rustc incremental reuse. An exclusive
            // mkdir keeps it stable without sharing an executable with another run.
            let dir = root.join(format!("run-{n}"));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&dir) {
                Ok(()) => {
                    let file = dir.join(if check {
                        "check.rmeta".to_string()
                    } else {
                        format!("local{}", env::consts::EXE_SUFFIX)
                    });
                    return Ok(Self { dir, file });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("cannot create a private run directory ({e})")),
            }
        }
        Err("no free private run directory".into())
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
        let _ = fs::remove_dir(&self.dir);
    }
}

fn status_code(s: ExitStatus) -> u8 {
    if let Some(n) = s.code() {
        return n as u8;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(n) = s.signal() {
            return (128 + n) as u8;
        }
    }
    1
}

fn directory(
    explicit: Option<PathBuf>,
    settings: &Settings,
    root: &Path,
    cwd: &Path,
) -> Result<PathBuf, String> {
    let value = explicit
        .or_else(|| env::var_os("BLINK_QUICK_DIR").map(PathBuf::from))
        .or_else(|| env::var_os("CARGO_BUILD_BUILD_DIR").map(PathBuf::from));
    if value.is_none() && settings.custom_build_dir {
        return Err("quick needs --cache-dir when Cargo config sets build.build-dir".into());
    }
    let path = value
        .or_else(|| settings.target_dir.clone())
        .unwrap_or_else(|| root.join("target"));
    if path.as_os_str().is_empty() || path.to_string_lossy().contains(['{', '}']) {
        return Err("quick needs a nonempty literal --cache-dir".into());
    }
    Ok(cwd.join(path).join("blink-quick"))
}

pub fn run(c: &Cli, root: &Path, cwd: &Path) -> Result<ExitCode, String> {
    let mut args = c.tail.clone();
    let requested = settings::take_jobs(&mut args)?;
    let mut mode = Mode::Run;
    let mut opt = None;
    let mut edition = None;
    let mut cache = None;
    let mut dynamic = false;
    let mut native = true;
    let mut timings = false;
    let mut plan = c.plan;
    let mut src = None;
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--") => {
                rest.extend(it);
                break;
            }
            Some("--help" | "-h") => {
                println!("{HELP}");
                return Ok(ExitCode::SUCCESS);
            }
            Some("--check") if mode == Mode::Run => mode = Mode::Check,
            Some("--test") if mode == Mode::Run => mode = Mode::Test,
            Some("--timings") if !timings => timings = true,
            Some("--plan") if !plan => plan = true,
            Some("--dynamic") if !dynamic => dynamic = true,
            Some("--portable") if native => native = false,
            Some("--cache-dir") if cache.is_none() => {
                cache = Some(PathBuf::from(
                    it.next()
                        .filter(|v| !v.to_string_lossy().starts_with('-'))
                        .ok_or("--cache-dir needs a path")?,
                ));
            }
            Some("--opt") if opt.is_none() => {
                opt = Some(
                    it.next()
                        .and_then(|x| x.into_string().ok())
                        .filter(|x| matches!(x.as_str(), "0" | "1" | "2" | "3"))
                        .ok_or("--opt expects 0, 1, 2 or 3")?,
                );
            }
            Some("--edition") if edition.is_none() => {
                edition = Some(
                    it.next()
                        .and_then(|x| x.into_string().ok())
                        .filter(|x| matches!(x.as_str(), "2015" | "2018" | "2021" | "2024"))
                        .ok_or("unsupported --edition")?,
                );
            }
            _ if src.is_none() && !arg.to_string_lossy().starts_with('-') => {
                src = Some(PathBuf::from(arg))
            }
            _ => {
                return Err(
                    "unknown, duplicate or conflicting quick option. See cargo blink quick --help"
                        .into(),
                );
            }
        }
    }
    if mode == Mode::Check && !rest.is_empty() {
        return Err("--check cannot run a program".into());
    }
    if dynamic && !cfg!(all(target_os = "linux", target_env = "gnu")) {
        return Err("--dynamic requires the Linux GNU toolchain".into());
    }
    let path = src.ok_or("quick needs a Rust entry point. Try cargo blink quick --help")?;
    if !path.is_file() || path.extension() != Some(OsStr::new("rs")) {
        return Err("quick expects an existing .rs file".into());
    }
    let path = cwd.join(path);
    let settings = Settings::read(cwd, &[]);
    let limits = Limits::detect()?;
    let jobs = Jobs::choose(&settings, &limits, requested, None)?;
    // Do not borrow unbounded tokens from a parent pool or create a second
    // independent pool in a nested build. Just use this process's own slot.
    let nested = ["CARGO_MAKEFLAGS", "MAKEFLAGS", "MFLAGS"]
        .iter()
        .filter_map(env::var_os)
        .any(|x| x.to_string_lossy().contains("--jobserver-"));
    let n = if nested {
        1
    } else {
        jobs.effective.unwrap_or(1).min(limits.cpu).clamp(1, 64)
    };
    let tool = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let edition = edition.unwrap_or_else(|| "2024".to_owned());
    let opt = opt.unwrap_or_else(|| "2".to_owned());
    let base = directory(cache, &settings, root, cwd)?;
    // This namespace is only a performance hint. A hit never authorizes running an old binary.
    let mut hasher = DefaultHasher::new();
    (&path, &tool, &edition, &opt, mode, native, dynamic).hash(&mut hasher);
    let dir = base.join(format!("{:016x}", hasher.finish()));
    let incremental = dir.join("incremental");
    let mut incremental_flag = OsString::from("-Cincremental=");
    incremental_flag.push(&incremental);
    let mut cmd = Command::new(&tool);
    cmd.arg(&path);
    // Keep rustc's ordinary crate name when possible. A scratch file can have
    // spaces and punctuation in its name even though a crate cannot.
    if path
        .file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            name.starts_with('-')
                || name
                    .chars()
                    .any(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-')))
        })
    {
        cmd.arg("--crate-name=blink_quick");
    }
    cmd.arg(format!("--edition={edition}"))
        .arg(format!("-Copt-level={opt}"))
        .args([
            "-Cdebuginfo=0",
            "-Cdebug-assertions=yes",
            "-Coverflow-checks=yes",
            "-Ccodegen-units=64",
            "-Clto=off",
        ])
        .arg(incremental_flag);
    if native {
        cmd.arg("-Ctarget-cpu=native");
    }
    if dynamic {
        cmd.args(["-Cprefer-dynamic", "-Crpath"]);
    }
    match mode {
        Mode::Check => {
            cmd.arg("--emit=metadata");
        }
        Mode::Test => {
            cmd.arg("--test");
        }
        Mode::Run => {}
    }
    if plan {
        let flags = cmd
            .get_args()
            .map(|a| a.to_str().ok_or("plan requires UTF-8"))
            .collect::<Result<Vec<_>, _>>()?;
        println!(
            "{}",
            json!({"schema":1,"mode":"quick","action":mode.name(),"production":false,"compiler":tool.to_str().ok_or("plan requires a UTF-8 compiler path")?,"args":flags,"jobs":n,"incremental":incremental,"nested_jobserver":nested,"program_arguments":rest.len(),"cargo":false,"native":native,"dynamic":dynamic})
        );
        return Ok(ExitCode::SUCCESS);
    }
    let output = Output::create(&dir, mode == Mode::Check)?;
    cmd.arg("-o").arg(&output.file);
    // rustc already owns the first token. Only the compiler subprocess gets
    // this private limit. Drop both the command and pipe before running user code.
    let tokens =
        jobserver::Client::new(n - 1).map_err(|e| format!("cannot create jobserver ({e})"))?;
    cmd.env_remove("MAKEFLAGS").env_remove("MFLAGS");
    tokens.configure(&mut cmd);
    let start = Instant::now();
    let compiled = cmd
        .status()
        .map_err(|e| format!("could not run rustc ({e})"))?;
    let built = Instant::now();
    drop(cmd);
    drop(tokens);
    let mut program = None;
    if compiled.success() && mode != Mode::Check {
        // No shell, no lookup by name, no fallback to a previous output.
        let mut execution = Command::new(&output.file);
        execution.args(rest).env("BLINK_JOBS", n.to_string());
        if mode == Mode::Test && env::var_os("RUST_TEST_THREADS").is_none() {
            execution.env("RUST_TEST_THREADS", n.to_string());
        }
        program = Some(
            execution
                .status()
                .map_err(|e| format!("could not run fresh output ({e})"))?,
        );
    }
    let done = Instant::now();
    if timings {
        eprintln!(
            "blink-timing {}",
            json!({"schema":1,"compile_ms":(built-start).as_secs_f64()*1000.,
              "run_ms":program.map(|_|(done-built).as_secs_f64()*1000.),"compiler_exit":status_code(compiled),
              "program_exit":program.map(status_code),"jobs":n})
        );
    }
    Ok(ExitCode::from(status_code(program.unwrap_or(compiled))))
}
