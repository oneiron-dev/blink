//! Small, data-only overlays on the dev and test profiles. Cargo receives the
//! effective settings on its command line. Production never enters this path.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Base {
    Dev,
    Test,
    Once,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Overlay {
    inherits: String,
    opt_level: Option<u8>,
    dependencies: Option<u8>,
    debug: Option<String>,
    incremental: Option<bool>,
    codegen_units: Option<u32>,
    max_jobs: Option<usize>,
    #[serde(default)]
    packages: BTreeMap<String, u8>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    version: u32,
    profiles: BTreeMap<String, Overlay>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct Profile {
    pub name: String,
    pub base: Base,
    pub opt_level: u8,
    pub dependencies: u8,
    pub debug: String,
    pub incremental: bool,
    pub codegen_units: Option<u32>,
    pub max_jobs: Option<usize>,
    pub packages: BTreeMap<String, u8>,
}

pub(crate) fn safe_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub(crate) fn validate_preset(name: &str) -> Result<(), String> {
    if !safe_name(name)
        || !name.as_bytes()[0].is_ascii_lowercase()
        || name
            .bytes()
            .any(|b| !b.is_ascii_lowercase() && !b.is_ascii_digit() && b != b'-')
        || matches!(
            name,
            "dev"
                | "workspace"
                | "test"
                | "once"
                | "balanced"
                | "release"
                | "prod"
                | "production"
                | "debug"
                | "build"
                | "check"
                | "bench"
                | "doc"
        )
    {
        return Err(format!(
            "invalid or reserved profile name {name:?}. Use lowercase letters, digits and hyphens, starting with a letter"
        ));
    }
    Ok(())
}

impl Profile {
    pub fn builtin(base: Base, oneiron: bool) -> Self {
        let mut p = Self {
            name: match base {
                Base::Dev => "blink",
                Base::Once => "blink-once",
                Base::Test => "blink-balanced",
            }
            .into(),
            base,
            opt_level: 0,
            dependencies: 0,
            debug: if cfg!(target_os = "macos") && base != Base::Once {
                "line-tables-only"
            } else {
                "none"
            }
            .into(),
            incremental: base != Base::Once,
            codegen_units: None,
            max_jobs: None,
            packages: BTreeMap::new(),
        };
        if base == Base::Test {
            p.dependencies = 1;
            if oneiron {
                p.packages.insert("leaf-crypto".into(), 1);
            }
        }
        p
    }

    pub fn append(&self, args: &mut Vec<OsString>) {
        let mut config = |key: &str, value: &str| {
            args.extend([
                "--config".into(),
                format!("profile.{}.{key}={value}", self.name).into(),
            ]);
        };
        config("inherits", r#""dev""#);
        let debug = match self.debug.as_str() {
            "none" => "0".into(),
            "limited" => "1".into(),
            "full" => "2".into(),
            named => format!(r#""{named}""#),
        };
        config("debug", &debug);
        config("opt-level", &self.opt_level.to_string());
        config("incremental", &self.incremental.to_string());
        if let Some(units) = self.codegen_units {
            config("codegen-units", &units.to_string());
        }
        config(r#"package."*".opt-level"#, &self.dependencies.to_string());
        for (name, n) in &self.packages {
            config(&format!("package.{name}.opt-level"), &n.to_string());
        }
        args.extend(["--profile".into(), self.name.clone().into()]);
    }
}

impl Catalog {
    pub fn load(file: &Path) -> Result<Self, String> {
        let body = fs::read_to_string(file)
            .map_err(|e| format!("cannot read {} ({e})", file.display()))?;
        Self::parse(&body).map_err(|e| format!("{} ({e})", file.display()))
    }
    pub fn empty() -> Self {
        Self {
            version: 1,
            profiles: BTreeMap::new(),
        }
    }
    pub(crate) fn parse(body: &str) -> Result<Self, String> {
        let c: Self = toml::from_str(body).map_err(|e| e.message().to_owned())?;
        if c.version != 1 {
            return Err("expected version = 1".into());
        }
        for name in c.profiles.keys() {
            validate_preset(name)?;
            c.resolve(name, false)?;
        }
        Ok(c)
    }

    pub fn resolve(&self, name: &str, oneiron: bool) -> Result<Profile, String> {
        let mut at = name;
        let mut chain = Vec::new();
        let mut seen = BTreeSet::new();
        let mut p = loop {
            match at {
                "dev" => break Profile::builtin(Base::Dev, oneiron),
                "test" => break Profile::builtin(Base::Test, oneiron),
                "once" => break Profile::builtin(Base::Once, oneiron),
                "release" | "prod" | "production" => {
                    return Err(
                        "release is reserved for ordinary Cargo. Use cargo blink release".into(),
                    );
                }
                _ => {}
            }
            if !seen.insert(at) {
                return Err(format!("profile inheritance cycle at {at}"));
            }
            let spec = self
                .profiles
                .get(at)
                .ok_or_else(|| format!("unknown profile {at:?}. Use profiles to list names"))?;
            chain.push((at, spec));
            at = &spec.inherits;
        };
        for (n, s) in chain.into_iter().rev() {
            if s.opt_level
                .into_iter()
                .chain(s.dependencies)
                .chain(s.packages.values().copied())
                .any(|l| l > 3)
            {
                return Err(format!(
                    "profile {n} needs integer optimization levels between 0 and 3"
                ));
            }
            if s.packages.keys().any(|k| !safe_name(k)) {
                return Err(format!("profile {n} has an invalid Cargo package name"));
            }
            if let Some(debug) = &s.debug {
                if !matches!(
                    debug.as_str(),
                    "none" | "line-tables-only" | "line-directives-only" | "limited" | "full"
                ) {
                    return Err(format!("invalid debug setting in profile {n}"));
                }
                p.debug = debug.clone();
            }
            if let Some(units) = s.codegen_units {
                if !(1..=65536).contains(&units) {
                    return Err(format!("invalid codegen-units in profile {n}"));
                }
                p.codegen_units = Some(units);
            }
            if let Some(max) = s.max_jobs {
                if max == 0 {
                    return Err(format!("max-jobs must be positive in profile {n}"));
                }
                p.max_jobs = Some(max);
            }
            p.opt_level = s.opt_level.unwrap_or(p.opt_level);
            p.dependencies = s.dependencies.unwrap_or(p.dependencies);
            p.incremental = s.incremental.unwrap_or(p.incremental);
            p.packages.extend(s.packages.clone());
            p.name = format!("blink-{n}");
        }
        Ok(p)
    }

    pub fn list(&self, oneiron: bool) -> Result<BTreeMap<String, Profile>, String> {
        ["dev", "test", "once"]
            .into_iter()
            .chain(self.profiles.keys().map(String::as_str))
            .map(|k| Ok((k.to_string(), self.resolve(k, oneiron)?)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inherits_and_keeps_crypto() {
        let c = Catalog::parse(
            r#"
version = 1
[profiles.smoke]
inherits="test"
max-jobs=3
opt-level=1
[profiles.deep]
inherits="smoke"
debug="limited"
[profiles.deep.packages]
host-node=2
"#,
        )
        .unwrap();
        let p = c.resolve("deep", true).unwrap();
        assert_eq!(p.name, "blink-deep");
        assert_eq!(p.max_jobs, Some(3));
        assert_eq!(p.dependencies, 1);
        assert_eq!(p.packages["leaf-crypto"], 1);
        assert_eq!(p.packages["host-node"], 2);
        assert_eq!(p.opt_level, 1);
        let mut a = Vec::new();
        p.append(&mut a);
        assert!(a.contains(&"profile.blink-deep.debug=1".into()));
        assert!(a.contains(&"profile.blink-deep.package.host-node.opt-level=2".into()));
    }

    #[test]
    fn no_profile_injection_or_production_overlay() {
        for v in [
            "[profiles.dev]\ninherits='test'",
            "[profiles.workspace]\ninherits='dev'",
            "[profiles.release]\ninherits='dev'",
            "[profiles.fast]\ninherits='release'",
            "[profiles.other]\ninherits='dev'\nopt-level=4",
            "[profiles.a]\ninherits='b'\n[profiles.b]\ninherits='a'",
            "[profiles.a]\ninherits='test'\nmax-jobs=0",
            "[profiles.a]\ninherits='dev'\nlinker='id'",
            "[profiles.a]\ninherits='test'\npackages={'a.b'=1}",
            "[profiles.a]\ninherits='dev'\ndebug='invalid'",
        ] {
            assert!(Catalog::parse(&format!("version=1\n{v}")).is_err(), "{v}");
        }
    }
}
