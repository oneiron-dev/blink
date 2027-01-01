//! Never mutate the invoking shell, Cargo config or production linker.
//! A single executable can take final-only flags via cargo rustc. All uses of
//! the test profile share compatible flags so a dev build can warm the tests.
use crate::settings::{Settings, before_separator};
use serde::Serialize;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Default)]
pub struct Options {
    pub strip: bool,
    pub linker: Option<OsString>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Home,
    BalancedHome,
    Balanced,
    Generic,
    None,
}

#[derive(Debug, Serialize)]
pub struct Choice {
    pub name: String,
    pub scope: &'static str,
    pub reason: &'static str,
    pub path: Option<PathBuf>,
    pub driver: Option<String>,
    pub strip: bool,
    #[serde(skip)]
    flags: Vec<String>,
}
fn executable(name: &OsStr) -> Result<PathBuf, String> {
    let path = Path::new(name);
    let candidates: Vec<_> = if path.components().count() > 1 || path.is_absolute() {
        vec![path.to_path_buf()]
    } else {
        env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join(path))
            .collect()
    };
    for candidate in candidates {
        if let Ok(m) = candidate.metadata() {
            if !m.is_file() {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if m.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            // Keep symlink names because some linker drivers inspect argv[0].
            return std::path::absolute(&candidate).map_err(|e| e.to_string());
        }
    }
    Err(format!(
        "cannot find executable {name:?}. Supply its path or put it on PATH"
    ))
}

fn native() -> bool {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return false;
    }
    // The portable Blink binary uses musl but manages a GNU Rust toolchain.
    let Ok(v) = Command::new("rustc").arg("-vV").output() else {
        return false;
    };
    if !v.status.success() {
        return false;
    }
    let body = String::from_utf8_lossy(&v.stdout);
    body.lines().any(|l| l == "host: x86_64-unknown-linux-gnu")
        && body
            .lines()
            .filter_map(|l| l.strip_prefix("release: 1."))
            .any(|s| {
                s.split('.')
                    .next()
                    .and_then(|n| n.parse::<u32>().ok())
                    .is_some_and(|n| n >= 90)
            })
}

fn installed(name: &str) -> Option<PathBuf> {
    let aliases: &[&str] = match name {
        "mold" => &["mold", "ld.mold"],
        "lld" | "ld.lld" => &["ld.lld"],
        other => return executable(OsStr::new(other)).ok(),
    };
    for alias in aliases {
        let Ok(path) = executable(OsStr::new(alias)) else {
            continue;
        };
        // The generic 'lld' multicall binary cannot serve as the ELF linker
        // when invoked as 'lld'. Preserve the ld.lld symlink's basename.
        if let Ok(v) = Command::new(&path).arg("--version").output() {
            let text = String::from_utf8_lossy(&v.stdout).to_ascii_lowercase();
            if v.status.success() && text.contains(if name == "mold" { "mold" } else { "lld" }) {
                return Some(path);
            }
        }
    }
    None
}

fn candidate(name: &str) -> Option<(PathBuf, String, String)> {
    let mut path = installed(name)?;
    let driver;
    let flag;
    if executable(OsStr::new("clang")).is_ok() {
        driver = "clang".to_string();
        flag = format!("--ld-path={}", path.to_str()?);
    } else {
        if !matches!(name, "mold" | "lld" | "ld.lld") {
            return None;
        }
        let gcc = executable(OsStr::new("gcc")).ok()?;
        let ver = Command::new(gcc)
            .args(["-dumpfullversion", "-dumpversion"])
            .output()
            .ok()?;
        let major = String::from_utf8_lossy(&ver.stdout)
            .trim()
            .split('.')
            .next()?
            .parse::<u32>()
            .ok()?;
        let flavor = if name == "mold" { "mold" } else { "lld" };
        if major < if flavor == "mold" { 12 } else { 9 } {
            return None;
        }
        let alias = executable(OsStr::new(&format!("ld.{flavor}"))).ok()?;
        if path.canonicalize().ok()? != alias.canonicalize().ok()? {
            return None;
        }
        path = alias;
        driver = "gcc".to_string();
        flag = format!("-fuse-ld={flavor}");
    }
    Some((path, driver, flag))
}

impl Options {
    pub fn active(&self) -> bool {
        self.strip || self.linker.is_some()
    }

    pub fn select(&self, scope: Scope, s: &Settings) -> Result<Choice, String> {
        if self.strip && !matches!(scope, Scope::Home | Scope::BalancedHome) {
            return Err("--strip needs one build-only executable. For a standalone package, use dev --bin NAME".into());
        }
        if scope == Scope::None && self.linker.is_some() {
            return Err(
                "--linker needs a build-only Oneiron dev/home command or a balanced test".into(),
            );
        }
        let default = |reason| Choice {
            name: "cargo".into(),
            scope: "cargo",
            reason,
            path: None,
            driver: None,
            strip: self.strip,
            flags: Vec::new(),
        };
        if scope == Scope::None {
            return Ok(default("normal Cargo settings"));
        }
        let choice = self.linker.as_deref().unwrap_or_else(|| OsStr::new("auto"));
        let name = choice.to_str().ok_or("--linker must be UTF-8")?;
        if matches!(name, "cargo" | "default") {
            return Ok(default("explicit Cargo linker"));
        }
        if scope == Scope::Generic {
            if name == "auto" {
                return Ok(default("Cargo target selection"));
            }
            return Err("use dev --bin NAME in a standalone package or test --balanced for a test-wide linker. Otherwise use --linker cargo".into());
        }
        // The test app and its harnesses must accept the same profile-wide flags.
        let test_profile = matches!(scope, Scope::BalancedHome | Scope::Balanced);
        if test_profile && !matches!(name, "auto" | "mold" | "ld.lld" | "lld") {
            return Err("test profiles accept --linker auto, cargo, mold, or lld".into());
        }
        let auto = name == "auto";
        let skip = |why: &'static str| {
            if auto {
                Ok(default(why))
            } else {
                Err(format!(
                    "cannot override the linker ({why}). Use --linker cargo"
                ))
            }
        };
        if s.target.is_some() {
            return skip("explicit or configured target");
        }
        if s.unknown {
            return skip("additional Cargo configuration");
        }
        if s.custom_link {
            return skip("existing compiler, linker or Rust flags");
        }
        if !native() {
            return skip("requires native x86-64 GNU/Linux rustc 1.90 or later");
        }
        let choices = if auto {
            vec!["mold", "lld"]
        } else {
            vec![name]
        };
        for item in choices {
            let Some((path, driver, flag)) = candidate(item) else {
                continue;
            };
            let mut flags = vec![
                "-Clinker-features=-lld".to_string(),
                format!("-Clinker={driver}"),
                format!("-Clink-arg={flag}"),
            ];
            // Several harnesses may link at once. Keep the same flags when
            // changing -j to avoid invalidating the entire test cache.
            if test_profile {
                flags.push("-Clink-arg=-Wl,--threads=2".into());
            }
            return Ok(Choice {
                name: item.to_string(),
                scope: if test_profile {
                    "test-profile"
                } else {
                    "final-executable"
                },
                reason: if auto { "auto" } else { "explicit" },
                path: Some(path),
                driver: Some(driver),
                strip: self.strip,
                flags,
            });
        }
        if auto {
            return Ok(default("no compatible driver and mold/ld.lld pair"));
        }
        Err(format!(
            "no usable {name:?} with Clang or a compatible GCC linker driver"
        ))
    }
}

impl Choice {
    pub fn apply(&self, args: &mut Vec<OsString>) -> Result<(), String> {
        if self.flags.is_empty() && !self.strip {
            return Ok(());
        }
        if self.scope == "test-profile" {
            let flags = serde_json::to_string(&self.flags).map_err(|e| e.to_string())?;
            let n = before_separator(args).len();
            args.splice(
                n..n,
                [
                    "--config".into(),
                    format!("target.x86_64-unknown-linux-gnu.rustflags={flags}").into(),
                ],
            );
            if !self.strip {
                return Ok(());
            }
        }
        debug_assert_eq!(args[0], "build");
        args[0] = "rustc".into();
        args.push("--".into());
        if self.scope != "test-profile" {
            args.extend(self.flags.iter().map(OsString::from));
        }
        if self.strip {
            args.push("-Cstrip=symbols".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scope_is_one_build_only() {
        let o = Options {
            strip: true,
            linker: Some("cargo".into()),
        };
        let s = Settings::default();
        assert!(o.select(Scope::None, &s).is_err());
        assert!(o.select(Scope::Balanced, &s).is_err());
        let mut a = vec!["build".into(), "--bin".into(), "oneiron".into()];
        o.select(Scope::Home, &s).unwrap().apply(&mut a).unwrap();
        assert_eq!(a, ["rustc", "--bin", "oneiron", "--", "-Cstrip=symbols"]);
    }
    #[test]
    fn test_app_and_harnesses_reject_custom_linkers_before_probing() {
        for name in ["wild", "/usr/bin/mold"] {
            let options = Options {
                linker: Some(name.into()),
                ..Options::default()
            };
            for scope in [Scope::BalancedHome, Scope::Balanced] {
                let error = options.select(scope, &Settings::default()).unwrap_err();
                assert!(error.contains("test profiles"), "{error}");
            }
        }
    }
    #[test]
    fn skip_overrides_and_targets() {
        for s in [
            Settings {
                target: Some("other".into()),
                ..Settings::default()
            },
            Settings {
                custom_link: true,
                ..Settings::default()
            },
        ] {
            let o = Options::default();
            assert_eq!(o.select(Scope::Home, &s).unwrap().name, "cargo");
            let manual = Options {
                linker: Some("mold".into()),
                strip: false,
            };
            assert!(manual.select(Scope::Home, &s).is_err());
        }
    }
    #[test]
    fn explicit_path_and_missing_executable() {
        let here = env::current_exe().unwrap();
        assert_eq!(executable(here.as_os_str()).unwrap(), here);
        assert!(executable(here.parent().unwrap().as_os_str()).is_err());
        assert!(executable(OsStr::new("foo/blink-test-does-not-exist")).is_err());
    }
}
