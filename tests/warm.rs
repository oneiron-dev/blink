//! Exercise the scheduler's advisory boundaries using a real locked, offline Cargo package.
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Slot(PathBuf);
const WATCH: &[&str] = &["--watch", "src/lib.rs", "--watch", "src/next.rs"];
const TASK: &[&str] = &[
    "--",
    "check",
    "--locked",
    "--offline",
    "--preset",
    "workspace",
    "-j1",
];

impl Slot {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("blink-slot-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let s = Self(path.canonicalize().unwrap());
        fs::create_dir(s.0.join("src")).unwrap();
        s.write(
            "Cargo.toml",
            "[package]\nname='sample'\nversion='0.1.0'\nedition='2021'\n",
        );
        s.write("src/lib.rs", "pub fn demo()->u8{1}");
        assert!(
            s.setup(env!("CARGO"))
                .args(["generate-lockfile", "--offline"])
                .status()
                .unwrap()
                .success()
        );
        s
    }
    fn write(&self, f: &str, v: &str) {
        fs::write(self.0.join(f), v).unwrap();
    }
    fn setup(&self, exe: &str) -> Command {
        let mut c = Command::new(exe);
        c.current_dir(&self.0)
            .env("CARGO", env!("CARGO"))
            .env("CARGO_HOME", self.0.join("home"))
            .env("CARGO_TARGET_DIR", self.0.join("target"))
            .env("CARGO_BUILD_BUILD_DIR", self.0.join("intermediate"))
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS");
        c
    }
    fn cmd(&self) -> Command {
        let mut c = self.setup(env!("CARGO_BIN_EXE_cargo-blink"));
        c.arg("warm");
        c
    }
    fn invoke(c: &mut Command, expect: i32) -> Output {
        let output = c.output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(expect),
            "{c:?} {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }
    fn save(&self, p: &str, expect: i32) {
        Self::invoke(
            self.cmd().args(["record", p]).args(WATCH).args(TASK),
            expect,
        );
    }
    fn pick(&self, paths: &[&str]) -> Command {
        let mut c = self.cmd();
        c.args(["pick", "--json"])
            .args(paths)
            .args(WATCH)
            .args(TASK);
        c
    }
    fn json(c: &mut Command, expect: i32) -> Value {
        serde_json::from_slice(&Self::invoke(c, expect).stdout).unwrap()
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn closest_source_absence_and_stable_order() {
    let f = Slot::new("closest");
    f.save("first.json", 0);
    let original = fs::read(f.0.join("first.json")).unwrap();
    f.write("src/lib.rs", "pub fn demo()->u8{2}");
    f.save("second.json", 0);
    let d = Slot::json(&mut f.pick(&["first.json", "second.json"]), 0);
    assert_eq!(d["recommended"], "second.json");
    assert_eq!(d["candidates"][0]["changed"], 1);
    assert_eq!(d["candidates"][1]["changed"], 0);
    f.write("src/next.rs", "pub fn created(){}");
    let d = Slot::json(&mut f.pick(&["second.json"]), 0);
    assert_eq!(d["candidates"][0]["changed"], 1);
    f.write("src/lib.rs", "compile_error!(\"bad edit\");");
    f.save("broken.json", 101);
    assert!(!f.0.join("broken.json").exists());
    let d = Slot::json(&mut f.pick(&["first.json", "second.json"]), 0);
    assert_eq!(d["recommended"], "first.json");
    assert_eq!(d["candidates"][0]["changed"], 2);
    f.save("first.json", 2);
    assert_eq!(fs::read(f.0.join("first.json")).unwrap(), original);
}

#[test]
fn reject_drift_and_keep_flags_private() {
    let f = Slot::new("drift");
    let args = ["one.json"];
    f.save("one.json", 0);
    for (key, value, reason) in [
        ("CARGO_TARGET_DIR", "elsewhere", "target_directory"),
        ("CARGO_BUILD_BUILD_DIR", "different", "build_directory"),
        ("RUSTFLAGS", "-Cdebuginfo=1", "environment"),
        ("CARGO_PROFILE_DEV_DEBUG", "true", "environment"),
    ] {
        let d = Slot::json(f.pick(&args).env(key, value), 1);
        assert!(d["recommended"].is_null());
        assert!(
            d["candidates"][0]["incompatible"]
                .as_array()
                .unwrap()
                .contains(&Value::from(reason))
        );
    }
    for (flag, reason) in [("--tests", "plan"), ("--no-default-features", "plan")] {
        let d = Slot::json(f.pick(&args).arg(flag), 1);
        assert_eq!(d["candidates"][0]["incompatible"][0], reason);
    }
    let d = Slot::json(f.cmd().args(["pick", "--json", "one.json"]).args(TASK), 1);
    assert_eq!(d["candidates"][0]["incompatible"][0], "watch_list");
    fs::create_dir_all(f.0.join(".cargo")).unwrap();
    f.write(".cargo/config.toml", "# local-only-sentinel\n");
    let d = Slot::json(&mut f.pick(&args), 1);
    assert_eq!(d["candidates"][0]["incompatible"][0], "config");
    f.save("two.json", 0);
    assert!(
        !fs::read_to_string(f.0.join("two.json"))
            .unwrap()
            .contains("local-only-sentinel")
    );
    fs::remove_file(f.0.join(".cargo/config.toml")).unwrap();
    f.write(
        "Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\nedition='2021'\n# changed\n",
    );
    let d = Slot::json(&mut f.pick(&args), 1);
    assert_eq!(d["candidates"][0]["incompatible"][0], "manifests");
    f.write("broken.json", "{}");
    Slot::invoke(&mut f.pick(&["broken.json"]), 2);
}

#[test]
fn no_nested_shipping_or_partial_record() {
    let f = Slot::new("unsupported");
    for bad in [
        vec!["release", "--locked"],
        vec!["run", "--locked"],
        vec!["check"],
        vec!["check", "--locked", "--target-dir", "somewhere"],
        vec!["check", "--locked", "--manifest-path=Cargo.toml"],
        vec!["build", "--locked", "--profile", "release"],
        vec!["build", "--release", "--locked"],
        vec!["build", "--locked", "-qr"],
        vec!["build", "--locked", "--plan"],
        vec!["check", "--locked", "--config", "build.jobs=4"],
        vec!["check", "--locked", "--", "--help"],
    ] {
        Slot::invoke(f.cmd().args(["record", "bad.json", "--"]).args(bad), 2);
    }
    for path in [
        "/tmp/outside.rs",
        "../sibling.rs",
        "./demo.rs",
        "Cargo.toml",
    ] {
        Slot::invoke(
            f.cmd()
                .args(["record", "bad.json", "--watch", path])
                .args(TASK),
            2,
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("lib.rs", f.0.join("src/link.rs")).unwrap();
        Slot::invoke(
            f.cmd()
                .args(["record", "bad.json", "--watch", "src/link.rs"])
                .args(TASK),
            2,
        );
    }
    assert!(!f.0.join("bad.json").exists());
    assert!(!f.0.join("target/release").exists());
}

#[test]
fn measured_history_needs_compatible_independent_runs() {
    let f = Slot::new("measured");
    let observe = |previous: &str, output: &str, expected: i32| {
        Slot::invoke(
            f.cmd()
                .args(["record", output, "--previous", previous])
                .args(WATCH)
                .args(TASK),
            expected,
        );
    };
    f.save("base.json", 0);
    f.write("src/lib.rs", "pub fn demo()->u8{2}");
    observe("base.json", "slow.json", 0);
    f.write("src/lib.rs", "pub fn demo()->u8{1}");
    f.save("back.json", 0);
    f.write("src/next.rs", "pub fn new_item(){}");
    observe("back.json", "fast.json", 0);
    fs::remove_file(f.0.join("src/next.rs")).unwrap();

    let a = ["slow.json", "fast.json"];
    let pick = |samples: &[&str]| {
        let mut c = f.cmd();
        c.args(["pick", "--json"]).args(a);
        for p in samples {
            c.args(["--history", p]);
        }
        Slot::json(c.args(WATCH).args(TASK), 0)
    };
    assert_eq!(pick(&[])["recommended"], a[0]);
    // Use synthetic elapsed values for deterministic ranking, never sleep in a test.
    for (source, base) in [("slow", 5000), ("fast", 200)] {
        let txt = fs::read_to_string(f.0.join(format!("{source}.json"))).unwrap();
        assert!(!txt.contains("src/next.rs") && !txt.contains("src/lib.rs"));
        let mut v: Value = serde_json::from_str(&txt).unwrap();
        assert!(v["observation"]["elapsed_ms"].as_u64().unwrap() > 0);
        assert_eq!(v["observation"]["pattern"].as_array().unwrap().len(), 1);
        for i in 1..=3 {
            v["observation"]["elapsed_ms"] = Value::from(base + i);
            v["observation"]["event"] = Value::from(format!("{source}-{i}"));
            f.write(&format!("{source}{i}"), &v.to_string());
        }
    }
    let h = ["fast1", "fast2", "fast3", "slow1", "slow2", "slow3"];
    let m = pick(&h);
    assert_eq!(m["strategy"], "observed-range");
    assert_eq!(m["recommended"], a[1]);
    assert_eq!(m["candidates"][1]["timing"]["median_ms"], 202);
    assert_eq!(pick(&h[..5])["recommended"], a[0]);
    assert_eq!(pick(&h[..3])["recommended"], a[0]);
    fs::copy(f.0.join("slow2"), f.0.join("slow3")).unwrap();
    assert_eq!(pick(&h)["strategy"], "changed-files");
    let mut r: Value = serde_json::from_slice(&fs::read(f.0.join("slow3")).unwrap()).unwrap();
    r["observation"]["event"] = Value::from("other");
    r["inputs"]["tools"] = Value::from("different toolchain");
    f.write("slow3", &r.to_string());
    assert_eq!(pick(&h)["recommended"], a[0]);
    observe("slow3", "mismatch", 2);
    assert!(!f.0.join("mismatch").exists());
    f.write("src/lib.rs", "compile_error!(\"broken\");");
    observe("base.json", "broken", 101);
    assert!(!f.0.join("broken").exists());
}
