//! End-to-end tests against rustc, including freshness after unsuccessful builds.
use serde_json::Value;
use std::fs::{self, FileTimes};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Fixture(PathBuf);
impl Fixture {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("blink quick {} {name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let t = Self(path.canonicalize().unwrap());
        t.write("demo.rs", "fn main(){println!(\"ok\")}");
        t
    }

    fn write(&self, name: &str, data: &str) {
        fs::write(self.0.join(name), data).unwrap();
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-blink"));
        cmd.current_dir(&self.0)
            .args(["blink", "quick"])
            .env("CARGO_HOME", self.0.join("home"))
            .env("CARGO_TARGET_DIR", self.0.join("output"))
            .env("CARGO_BUILD_JOBS", "2")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .env_remove("BLINK_QUICK_DIR")
            .env_remove("RUST_TEST_THREADS")
            .env_remove("CARGO_MAKEFLAGS")
            .env_remove("MFLAGS")
            .env_remove("MAKEFLAGS");
        cmd
    }

    fn run(&self, args: &[&str], code: i32) -> Output {
        let out = self.cmd().args(args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn plan_paths_and_guards() {
    let f = Fixture::new("plan");
    let o = f.run(&["demo.rs", "-j1", "--plan", "--", "--release", "-j4"], 0);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["production"], false);
    assert_eq!(v["jobs"], 1);
    assert_eq!(v["program_arguments"], 2);
    assert!(
        PathBuf::from(v["incremental"].as_str().unwrap())
            .starts_with(f.0.join("output/blink-quick"))
    );
    let nested = f
        .cmd()
        .args(["demo.rs", "--plan", "-j3"])
        .env("MAKEFLAGS", "--jobserver-auth=6,7")
        .output()
        .unwrap();
    let q: Value = serde_json::from_slice(&nested.stdout).unwrap();
    assert_eq!(q["jobs"], 1);
    assert_eq!(q["nested_jobserver"], true);
    let cap = f
        .cmd()
        .args(["demo.rs", "--plan", "-j100"])
        .env("BLINK_MEMORY_MIB", "1024")
        .output()
        .unwrap();
    let q: Value = serde_json::from_slice(&cap.stdout).unwrap();
    assert_eq!(q["jobs"], 1);
    for tail in [
        "--release",
        "-r",
        "--preset",
        "--stage",
        "--profile",
        "--config",
        "--opt",
        "--jobs=0",
        "--cache-dir",
        "--check=1",
        "--unknown",
    ] {
        f.run(&["demo.rs", tail], 2);
    }
    f.run(&["demo.rs", "--check", "--test"], 2);
    f.run(&["demo.rs", "--check", "--", "arg"], 2);
    f.run(&["demo.rs", "--cache-dir", "--plan"], 2);
    f.run(&["demo.rs", "--opt", "4"], 2);
    f.run(&["demo.rs", "-j1", "-j3"], 2);
    f.run(&["demo.rs", "other.rs"], 2);
    assert!(!f.0.join("output").exists());
}

#[test]
fn always_compiles_and_reports_real_exit_codes() {
    let f = Fixture::new("fresh");
    f.write("demo.rs",r#"mod word;fn main() {
        println!("{} {} {} {}",word::word(),include_str!("value.txt"),env!("BLINK_PROBE"),std::env::args().nth(1).unwrap());
        std::process::exit(17);
    }"#);
    f.write("value.txt", "A");
    let call = |value: &str, expect: Option<&str>| {
        let out = f
            .cmd()
            .args(["demo.rs", "--timings", "-j1", "--", "--plan"])
            .env("BLINK_PROBE", value)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        let t: Value = serde_json::from_str(
            err.lines()
                .find_map(|s| s.strip_prefix("blink-timing "))
                .unwrap_or_else(|| panic!("{err}")),
        )
        .unwrap();
        assert_eq!(t["jobs"], 1);
        if let Some(line) = expect {
            assert_eq!(out.status.code(), Some(17), "{err}");
            assert_eq!(t["compiler_exit"], 0);
            assert_eq!(t["program_exit"], 17);
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), line);
        } else {
            assert!(!out.status.success());
            assert_ne!(t["compiler_exit"], 0);
            assert!(t["program_exit"].is_null());
            assert!(out.stdout.is_empty(), "stale program");
        }
    };
    call("one", None);
    f.write("word.rs", "pub fn word()->i32{1}");
    call("one", Some("1 A one --plan"));
    let path = f.0.join("word.rs");
    let time = path.metadata().unwrap().modified().unwrap();
    f.write("word.rs", "pub fn word()->i32{2}");
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(time))
        .unwrap();
    call("one", Some("2 A one --plan"));
    call("two", Some("2 A two --plan"));
    f.write("value.txt", "B");
    call("two", Some("2 B two --plan"));
    f.write("word.rs", "compile_error!(\"broken\");");
    call("two", None);
    call("two", None);
    f.write("word.rs", "pub fn word()->i32{3}");
    call("two", Some("3 B two --plan"));
    fs::remove_file(path).unwrap();
    call("two", None);
}

#[test]
fn scratch_file_names() {
    let f = Fixture::new("names");
    f.write(
        "scratch file.rs",
        "fn main(){println!(\"{}\",module_path!())}",
    );
    assert_eq!(f.run(&["scratch file.rs"], 0).stdout, b"blink_quick\n");
    f.write("demo.rs", "fn main(){println!(\"{}\",module_path!())}");
    assert_eq!(f.run(&["demo.rs"], 0).stdout, b"demo\n");
}

#[test]
fn modes_and_arguments() {
    let f = Fixture::new("modes");
    f.write(
        "demo.rs",
        r#"
        fn main(){println!("{}", std::env::args().skip(1).collect::<Vec<_>>().join("|"));}
        #[test] fn check_me(){assert!(cfg!(debug_assertions));}
        #[test] fn deliberate_failure(){panic!("intentional")}
    "#,
    );
    let o = f.run(
        &[
            "--check",
            "demo.rs",
            "--cache-dir",
            "cache choice",
            "--timings",
        ],
        0,
    );
    assert!(o.stdout.is_empty());
    assert!(f.0.join("cache choice/blink-quick").is_dir());
    assert!(!f.0.join("output").exists());
    f.run(&["--test", "demo.rs", "--", "--exact", "check_me"], 0);
    f.run(&["--test", "demo.rs"], 101);
    let o = f.run(
        &[
            "demo.rs",
            "--portable",
            "--edition",
            "2021",
            "--opt",
            "0",
            "--",
            "foo bar",
            "*.rs",
            "--release",
            "-j1",
        ],
        0,
    );
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).trim(),
        "foo bar|*.rs|--release|-j1"
    );
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    f.run(&["demo.rs", "--dynamic"], 0);
}

#[test]
fn overlapping_commands_have_private_executables() {
    let f = Fixture::new("overlap");
    f.write(
        "demo.rs",
        r#"fn main(){
        std::fs::write("started",b"").unwrap();
        for _ in 0..2000{if std::path::Path::new("done").is_file(){println!("first");return;}
            std::thread::sleep(std::time::Duration::from_millis(10));}
        panic!("test timeout");
    }"#,
    );
    let mut first = f
        .cmd()
        .args(["demo.rs", "-j1"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !f.0.join("started").exists() {
        assert!(first.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(15));
        std::thread::sleep(Duration::from_millis(10));
    }
    f.write("demo.rs", "fn main(){println!(\"second\")}");
    let second = f.cmd().args(["demo.rs", "-j1"]).output().unwrap();
    f.write("done", "");
    let first = first.wait_with_output().unwrap();
    assert!(first.status.success() && second.status.success());
    assert_eq!(String::from_utf8_lossy(&first.stdout).trim(), "first");
    assert_eq!(String::from_utf8_lossy(&second.stdout).trim(), "second");
    for ns in fs::read_dir(f.0.join("output/blink-quick")).unwrap() {
        for dir in fs::read_dir(ns.unwrap().path()).unwrap() {
            assert!(
                !dir.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("run-")
            );
        }
    }
}
