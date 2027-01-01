//! End-to-end graph hints from actual Cargo metadata. No fabricated build records.
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let tmp = std::env::temp_dir().join(format!("blink-warm-graph-{}", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        let m = Self(tmp.canonicalize().unwrap());
        for p in ["app", "mid", "leaf", "side"] {
            fs::create_dir_all(m.0.join(p).join("src")).unwrap();
        }
        m.write(
            "Cargo.toml",
            "[workspace]\nmembers=['app','mid','leaf','side']\nresolver='2'\n",
        );
        for (member, deps) in [
            ("leaf", ""),
            ("side", ""),
            ("mid", "leaf={path='../leaf'}"),
            (
                "app",
                "mid={path='../mid'}\nrenamed={path='../side',package='side'}",
            ),
        ] {
            m.write(&format!("{member}/Cargo.toml"),&format!("[package]\nname='{member}'\nversion='0.1.0'\nedition='2021'\n[dependencies]\n{deps}\n"));
        }
        m.write("leaf/src/lib.rs", "pub fn f()->u8 {1}");
        m.write("mid/src/lib.rs", "pub fn f()->u8 {leaf::f()}");
        m.write("side/src/lib.rs", "pub fn f()->u8 {2}");
        m.write(
            "app/src/main.rs",
            "fn main(){assert_eq!(mid::f()+renamed::f(),3);}",
        );
        assert!(
            m.command(env!("CARGO"))
                .args(["generate-lockfile", "--offline"])
                .status()
                .unwrap()
                .success()
        );
        m
    }
    fn write(&self, p: &str, value: &str) {
        fs::write(self.0.join(p), value).unwrap();
    }
    fn command(&self, exe: &str) -> Command {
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
    fn call(&self, options: &[&str], task: &[&str], exit: i32) -> Option<Value> {
        let mut c = self.command(env!("CARGO_BIN_EXE_cargo-blink"));
        c.arg("warm").args(options);
        for src in [
            "leaf/src/lib.rs",
            "mid/src/lib.rs",
            "side/src/lib.rs",
            "app/src/main.rs",
        ] {
            c.args(["--watch", src]);
        }
        c.arg("--")
            .args(task)
            .args(["--locked", "--offline", "--preset", "workspace", "-j1"]);
        let p = c.output().unwrap();
        assert_eq!(
            p.status.code(),
            Some(exit),
            "{c:?} {}",
            String::from_utf8_lossy(&p.stderr)
        );
        if exit == 0 && options.contains(&"--json") {
            return Some(serde_json::from_slice(&p.stdout).unwrap());
        }
        None
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn graph_breaks_ties_but_not_unrelated_or_unknown_cases() {
    let s = Workspace::new();
    for task in [
        &["check", "-p", "app"][..],
        &["dev", "-p", "app", "--bin", "app"][..],
    ] {
        let save = |file: &str| {
            s.call(&["record", file], task, 0);
        };
        let dir = s.0.join(task[0]);
        fs::create_dir(&dir).unwrap();
        let slot = |name: &str| format!("{}/{name}.json", task[0]);
        let leaf = slot("leaf");
        let mid = slot("mid");
        let side = slot("side");
        let app = slot("app");
        for (path, record) in [
            ("leaf/src/lib.rs", &leaf),
            ("mid/src/lib.rs", &mid),
            ("side/src/lib.rs", &side),
            ("app/src/main.rs", &app),
        ] {
            let original = fs::read_to_string(s.0.join(path)).unwrap();
            s.write(path, &format!("{original}\n// local edit\n"));
            save(record);
            s.write(path, &original);
        }
        let pick = |opts: &[&str]| s.call(opts, task, 0).unwrap();
        let baseline = pick(&["pick", "--json", &leaf, &app]);
        assert_eq!(baseline["recommended"], leaf);
        assert!(baseline.get("strategy").is_none());
        let nested = pick(&["pick", "--json", "--graph", &leaf, &mid, &app]);
        assert_eq!(nested["strategy"], "package-subset");
        assert_eq!(nested["recommended"], app);
        assert_eq!(nested["candidates"][0]["affected"]["declared"], 3);
        assert_eq!(nested["candidates"][2]["affected"]["unconditional"], 1);
        let incomparable = pick(&["pick", "--json", "--graph", &leaf, &side]);
        assert_eq!(incomparable["strategy"], "changed-files");
        assert_eq!(incomparable["recommended"], leaf);
        let diamond = pick(&["pick", "--json", "--graph", &side, &app]);
        assert_eq!(diamond["recommended"], app);
        s.call(&["record", "--graph", "unexpected"], task, 2);
        s.call(&["pick", "--graph", "--graph", &app], task, 2);
        assert!(!s.0.join("unexpected").exists());
    }
}
