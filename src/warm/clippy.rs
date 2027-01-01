//! Only caller-authenticated records are meaningful. Keys are private routing
//! hints, never authentication, evidence of lint success or permission to skip Cargo.
use crate::paths::Layout;
use crate::settings::before_separator;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Component, Path};

const OPTIONS: &str = "unsupported warm Clippy options. Use cargo blink clippy directly";
const PLAN: &str = "warm needs a locked, isolated workspace Clippy plan without a check primer";

fn positive(s: &str) -> bool {
    s.parse::<usize>().is_ok_and(|n| n > 0)
}

// Validate the original argv before even asking Blink for a plan. In particular,
// neither a value nor anything after -- can satisfy the lock requirement.
pub(super) fn validate(tail: &[OsString]) -> Result<(), String> {
    let cargo = before_separator(tail);
    match &tail[cargo.len()..] {
        [] => (),
        [_, a, b] if (a == "--cap-lints" && b == "warn") || (a == "-D" && b == "warnings") => (),
        _ => return Err(OPTIONS.into()),
    }
    let mut locked = false;
    let mut it = cargo.iter();
    while let Some(arg) = it.next() {
        let raw = arg.to_str().ok_or(OPTIONS)?;
        match raw {
            "--locked" | "--frozen" => locked = true,
            "--no-deps"
            | "--offline"
            | "--workspace"
            | "--lib"
            | "--bins"
            | "--tests"
            | "--benches"
            | "--examples"
            | "--all-targets"
            | "--all-features"
            | "--no-default-features"
            | "-q"
            | "--quiet" => (),
            _ if raw.strip_prefix("-j").is_some_and(positive) => (),
            _ => {
                let (flag, inline) = raw
                    .split_once('=')
                    .map_or((raw, None), |(k, v)| (k, Some(v)));
                let value = inline
                    .or_else(|| it.next().and_then(|x| x.to_str()))
                    .filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or(OPTIONS)?;
                match flag {
                    "-p" | "--package" | "--bin" | "--example" | "--test" | "--bench"
                    | "--exclude" | "-F" | "--features" => (),
                    "--preset" if value == "workspace" => (),
                    "-j" | "--jobs" if positive(value) => (),
                    "--message-format" if presentation(value) => (),
                    _ => return Err(OPTIONS.into()),
                }
            }
        }
    }
    if !locked {
        return Err("pass --locked or --frozen to the nested command".into());
    }
    Ok(())
}

fn presentation(value: &str) -> bool {
    matches!(
        value,
        "short" | "human" | "json" | "json-render-diagnostics"
    )
}

fn fingerprint(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// Clippy's plan has its own shape. Include every field, even when the cache
// scope normalizes argument order or ignores a change in presentation.
pub(super) fn plan_key(plan: &Value, tail: &[OsString]) -> Result<String, String> {
    if plan["mode"] != "clippy"
        || plan["version"] != env!("CARGO_PKG_VERSION")
        || plan["production"] != false
        || plan["isolated"] != true
        || plan["profile"] != "dev"
        || plan["preset"] != "workspace"
        || plan["no_deps"] != before_separator(tail).iter().any(|v| v == "--no-deps")
        || plan.get("check_primer") != Some(&Value::Null)
        || plan.get("lint_snapshot") != Some(&Value::Null)
        || !plan["stage"].is_null()
        || !plan["binary"].is_null()
        || !plan["prepare_args"].as_array().is_some_and(Vec::is_empty)
        || plan["args"][0] != "clippy"
        || plan["args"][1] != "--target-dir"
    {
        return Err(PLAN.into());
    }
    let forwarded = plan["args"]
        .as_array()
        .ok_or(PLAN)?
        .iter()
        .skip(3)
        .map(|s| s.as_str().map(OsString::from).ok_or(PLAN))
        .collect::<Result<Vec<_>, _>>()?;
    validate(&forwarded)?;
    let bytes = serde_json::to_vec(plan).map_err(|e| e.to_string())?;
    Ok(fingerprint(&bytes))
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct LayoutKey {
    workspace_hash: String,
    target_hash: String,
    build_hash: String,
    profile: String,
    cache_scope: String,
}

fn path_key(path: &Path) -> Result<String, String> {
    let s = path.to_str().ok_or(PLAN)?;
    if !path.is_absolute()
        || s.contains(['{', '}'])
        || path.components().any(|p| p == Component::ParentDir)
    {
        return Err("warm Clippy requires stable absolute Cargo paths".into());
    }
    Ok(fingerprint(s.as_bytes()))
}

impl LayoutKey {
    pub(super) fn new(base: &Layout, plan: &Value) -> Result<Self, String> {
        let scope = plan["cache_scope"].as_str().ok_or(PLAN)?;
        if !scope.strip_prefix("v2-").is_some_and(|s| {
            s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        }) {
            return Err(PLAN.into());
        }
        // The metadata describes the caller's base. The actual process must
        // override both Cargo paths to exactly this isolated child of that base.
        let output = base.target_directory.join("blink-clippy").join(scope);
        let dir = output.to_str().ok_or(PLAN)?;
        if plan["args"][2] != dir
            || plan["output_dir"] != dir
            || plan["env"]["CARGO_TARGET_DIR"] != dir
            || plan["env"]["CARGO_BUILD_BUILD_DIR"] != dir
        {
            return Err(PLAN.into());
        }
        Ok(Self {
            workspace_hash: path_key(&base.workspace_root)?,
            target_hash: path_key(&base.target_directory)?,
            build_hash: path_key(base.build_directory.as_deref().ok_or(PLAN)?)?,
            profile: plan["profile"].as_str().ok_or(PLAN)?.to_owned(),
            cache_scope: scope.to_owned(),
        })
    }

    pub(super) fn compare(&self, old: &Self) -> Vec<&'static str> {
        [
            (self.workspace_hash != old.workspace_hash, "workspace_root"),
            (self.target_hash != old.target_hash, "target_directory"),
            (self.build_hash != old.build_hash, "build_directory"),
            (self.profile != old.profile, "profile"),
            (self.cache_scope != old.cache_scope, "cache_scope"),
        ]
        .into_iter()
        .filter_map(|(changed, name)| changed.then_some(name))
        .collect()
    }
}
