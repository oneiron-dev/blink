//! Derive a standalone catalog from Cargo's selected packages. The two modes
//! share selection and validation, but use different optimization strategies.
use crate::profile::{Catalog, safe_name, validate_preset};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::process::Command;

type Names = BTreeSet<String>;
type Graph<'a> = BTreeMap<&'a str, BTreeSet<&'a str>>;
const INVALID_TREE: &str = "unrecognized cargo tree output, no profile produced";
const TEST_USAGE: &str = "usage: cargo blink profiles --derive-test NAME (-p PACKAGE ... | --workspace) [--offline] [--json]";
const TUNE_USAGE: &str = "usage: cargo blink profiles --derive NAME (-p PACKAGE ... | --workspace) (--optimize PACKAGE | --also PACKAGE) ... [--base test|dev|once] [--level 1|2|3] [--json]";

struct Options<'a> {
    name: &'a str,
    selection: Vec<&'a str>,
    offline: bool,
    json: bool,
    base: &'a str,
    level: u8,
    roots: Vec<&'a str>,
    extra: Vec<&'a str>,
}

impl<'a> Options<'a> {
    fn parse(args: &'a [OsString], tuning: bool) -> Result<Self, String> {
        let usage = if tuning { TUNE_USAGE } else { TEST_USAGE };
        let (raw, tail) = args.split_first().ok_or(usage)?;
        let name = raw.to_str().ok_or(usage)?;
        // Reject invalid and reserved names before starting Cargo.
        validate_preset(name)?;
        let mut opts = Self {
            name,
            selection: Vec::new(),
            offline: tuning,
            json: false,
            base: "test",
            level: 1,
            roots: Vec::new(),
            extra: Vec::new(),
        };
        let mut workspace = false;
        let mut packages = false;
        let mut args = tail.iter();
        while let Some(arg) = args.next() {
            let raw = arg.to_str().ok_or(usage)?;
            // Accept -p NAME, -pNAME, -p=NAME and --package=NAME. Keep
            // values intact, including feature lists and package ID specs.
            let (key, inline) = if raw.starts_with("-p") || raw.starts_with("-F") {
                let (k, v) = raw.split_at(2);
                (
                    k,
                    (!v.is_empty()).then_some(v.strip_prefix('=').unwrap_or(v)),
                )
            } else {
                raw.split_once('=')
                    .map_or((raw, None), |(k, v)| (k, Some(v)))
            };
            let mut value = || {
                inline
                    .or_else(|| args.next()?.to_str())
                    .filter(|s| !s.is_empty() && !s.starts_with('-'))
                    .ok_or_else(|| format!("{key} requires a value"))
            };
            match key {
                "--offline" | "--frozen" if inline.is_none() => opts.offline = true,
                "--locked" if inline.is_none() => {}
                "--json" if inline.is_none() => opts.json = true,
                "--workspace" if inline.is_none() && !workspace => {
                    workspace = true;
                    opts.selection.push(key);
                }
                "-p" | "--package" | "-F" | "--features" | "--target" => {
                    packages |= matches!(key, "-p" | "--package");
                    opts.selection.extend([key, value()?]);
                }
                "--all-features" | "--no-default-features" if inline.is_none() => {
                    opts.selection.push(key);
                }
                "--base" if tuning => {
                    opts.base = value()?;
                    if !matches!(opts.base, "test" | "dev" | "once") {
                        return Err("--base must be test, dev or once".into());
                    }
                }
                "--level" if tuning => {
                    opts.level = value()?
                        .parse()
                        .ok()
                        .filter(|n| (1..=3).contains(n))
                        .ok_or("--level must be 1, 2 or 3")?;
                }
                "--optimize" if tuning => opts.roots.push(value()?),
                "--also" if tuning => opts.extra.push(value()?),
                _ => return Err(usage.into()),
            }
        }
        if packages == workspace || (tuning && opts.roots.is_empty() && opts.extra.is_empty()) {
            return Err(usage.into());
        }
        Ok(opts)
    }

    fn query(&self, action: &str) -> Command {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut cmd = Command::new(cargo);
        cmd.args([action, "--locked", "--color=never"]);
        if self.offline {
            cmd.arg("--offline");
        }
        cmd
    }

    fn tree(&self, edges: &str, depth: bool) -> Result<Vec<u8>, String> {
        let (prefix, format) = if depth {
            ("depth", "|{p}")
        } else {
            ("none", "{p}")
        };
        let mut cmd = self.query("tree");
        cmd.args(&self.selection)
            .args(["--prefix", prefix, "--format", format, "--edges", edges]);
        capture(cmd)
    }
}

fn capture(mut cmd: Command) -> Result<Vec<u8>, String> {
    let output = cmd
        .output()
        .map_err(|e| format!("could not start Cargo ({e})"))?;
    if !output.status.success() {
        return Err(format!(
            "could not derive a profile. Cargo reported\n{}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

fn package(line: &str) -> Result<&str, String> {
    // {p} gives "name v1.2.3 (optional path)" with possible annotations.
    let (name, version) = line.split_once(" v").ok_or(INVALID_TREE)?;
    if name.is_empty()
        || name.contains('|')
        || name.contains(char::is_whitespace)
        || !version.starts_with(|c: char| c.is_ascii_digit())
    {
        return Err(INVALID_TREE.into());
    }
    Ok(name)
}

fn tree_names(output: &[u8]) -> Result<Names, String> {
    let body = std::str::from_utf8(output).map_err(|_| "expected UTF-8 Cargo output")?;
    let mut names = Names::new();
    for line in body.lines().filter(|line| !line.trim().is_empty()) {
        // Collapse versions by name because a bare package override applies to all.
        names.insert(package(line)?.to_owned());
    }
    if names.is_empty() {
        return Err("Cargo reported an empty package graph".into());
    }
    Ok(names)
}

fn catalog(
    name: &str,
    base: &str,
    dependencies: Option<u8>,
    packages: BTreeMap<&str, u8>,
    json_mode: bool,
) -> Result<String, String> {
    let mut toml = format!("version = 1\n\n[profiles.{name}]\ninherits = \"{base}\"\n");
    if let Some(n) = dependencies {
        toml += &format!("dependencies = {n}\n");
    }
    if !packages.is_empty() {
        toml += &format!("\n[profiles.{name}.packages]\n");
        for (k, n) in &packages {
            toml += &format!("{k} = {n}\n");
        }
    }
    // Use exactly the validation and reserved-name rules used when reading a catalog.
    Catalog::parse(&toml)?;
    if json_mode {
        let mut spec = json!({"inherits":base,"packages":packages});
        if let Some(n) = dependencies {
            spec["dependencies"] = json!(n);
        }
        return Ok(json!({"version":1,"profiles":{(name):spec}}).to_string() + "\n");
    }
    Ok(toml)
}

fn render(
    name: &str,
    full: &Names,
    runtime: &Names,
    local: &Names,
    json_mode: bool,
) -> Result<String, String> {
    validate_preset(name)?;
    if !runtime.is_subset(full) {
        return Err("package selection changed during inspection".into());
    }
    // Cargo's package."*" takes precedence over build-override, even for
    // proc macros. Exempt only external packages outside the runtime graph.
    let packages = full
        .difference(runtime)
        .filter(|k| !local.contains(*k) && safe_name(k) && *k != "leaf-crypto")
        .map(|k| (k.as_str(), 0))
        .collect();
    catalog(name, "test", None, packages, json_mode)
}

pub fn run(args: &[OsString]) -> Result<(), String> {
    let opts = Options::parse(args, false)?;
    let mut meta = opts.query("metadata");
    meta.args(["--format-version=1", "--no-deps"]);
    let meta: Value =
        serde_json::from_slice(&capture(meta)?).map_err(|e| format!("Cargo metadata ({e})"))?;
    let local = meta["packages"]
        .as_array()
        .ok_or("missing packages")?
        .iter()
        .map(|p| {
            p["name"]
                .as_str()
                .map(String::from)
                .ok_or("missing package name")
        })
        .collect::<Result<Names, _>>()?;
    let full = tree_names(&opts.tree("normal,build,dev", false)?)?;
    let runtime = tree_names(&opts.tree("normal,dev,no-proc-macro", false)?)?;
    print!("{}", render(opts.name, &full, &runtime, &local, opts.json)?);
    Ok(())
}

fn graph(output: &[u8]) -> Result<Graph<'_>, String> {
    let body = std::str::from_utf8(output).map_err(|_| "expected UTF-8 Cargo output")?;
    let mut edges = Graph::new();
    let mut path = Vec::new();
    for line in body.lines().filter(|line| !line.trim().is_empty()) {
        let (depth, item) = line.split_once('|').ok_or(INVALID_TREE)?;
        if !depth.bytes().all(|b| b.is_ascii_digit()) {
            return Err(INVALID_TREE.into());
        }
        let depth = depth.parse::<usize>().map_err(|_| INVALID_TREE)?;
        if depth > path.len() {
            return Err("missing parent in cargo tree".into());
        }
        path.truncate(depth);
        let name = package(item)?;
        edges.entry(name).or_default();
        if let Some(&parent) = path.last() {
            edges.entry(parent).or_default().insert(name);
        }
        path.push(name);
    }
    if edges.is_empty() {
        return Err("the selection has no normal packages".into());
    }
    Ok(edges)
}

fn choose<'a>(
    edges: &Graph<'a>,
    roots: &[&'a str],
    extra: &[&'a str],
) -> Result<BTreeSet<&'a str>, String> {
    let missing: BTreeSet<_> = roots
        .iter()
        .chain(extra)
        .copied()
        .filter(|name| !edges.contains_key(name))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "outside this package selection: {}",
            missing.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    // Cargo abbreviates repeated subtrees with (*). Follow the merged graph
    // only after collecting edges from every occurrence and version.
    let mut selected = BTreeSet::new();
    let mut todo = roots.to_vec();
    while let Some(name) = todo.pop() {
        if selected.insert(name) {
            todo.extend(edges[name].iter().copied());
        }
    }
    selected.extend(extra.iter().copied());
    if selected.is_empty() || selected.iter().any(|k| !safe_name(k)) {
        return Err("expected at least one package and ASCII names supported by Blink".into());
    }
    Ok(selected)
}

pub fn tune(args: &[OsString]) -> Result<(), String> {
    let opts = Options::parse(args, true)?;
    let kinds = if opts.base == "test" {
        "normal,dev,no-proc-macro"
    } else {
        "normal,no-proc-macro"
    };
    let output = opts.tree(kinds, true)?;
    let edges = graph(&output)?;
    let packages = choose(&edges, &opts.roots, &opts.extra)?
        .into_iter()
        .map(|k| (k, opts.level))
        .collect();
    print!(
        "{}",
        catalog(opts.name, opts.base, Some(0), packages, opts.json)?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_shared_versions_and_cycles_without_following_individual_additions() {
        let edges = graph(
            b"0|first v1.0.0
1|shared v0.5.0+test
2|other v1.0.0
0|second v1.0.1
1|shared v0.5.0+test (*)
0|third v1.0.0
1|shared v0.6.0
2|another v1.0.1
3|shared v0.5.0+test (*)
0|dev-only v0.0.1 (a b)
1|unused v0.0.1
",
        )
        .unwrap();
        assert_eq!(
            choose(&edges, &["second"], &["dev-only"]).unwrap(),
            BTreeSet::from(["another", "dev-only", "other", "second", "shared"])
        );
        assert_eq!(
            choose(&edges, &["first", "second"], &["shared"]).unwrap(),
            BTreeSet::from(["another", "first", "other", "second", "shared"])
        );
        assert!(choose(&edges, &["missing"], &[]).is_err());
        assert!(choose(&edges, &[], &["missing"]).is_err());
        assert!(choose(&graph(b"0|a.b v1.0.0").unwrap(), &["a.b"], &[]).is_err());
    }

    #[test]
    fn malformed_depth_or_package_never_produces_a_partial_graph() {
        for body in [
            "",
            " ",
            "1|missing v1.0",
            "0|root v1.0\n2|orphan v1.0",
            "0|root v1.0\nbroken",
            "+0|root v1.0",
            "0|missing-version",
            "0|bad|name v1.0",
        ] {
            assert!(graph(body.as_bytes()).is_err(), "{body:?}");
        }
        assert!(graph(&[0xff]).is_err());
    }

    #[test]
    fn cargo_flags_are_equivalent_in_both_generators() {
        for (pkg, feature) in [
            ("-papp", "-Faddon"),
            ("-p=app", "-F=addon"),
            ("--package=app", "--features=addon"),
        ] {
            for tuning in [true, false] {
                let mut args = vec!["fast", pkg, feature, "--target=wasm32-unknown-unknown"];
                if tuning {
                    args.extend(["--also", "app"]);
                }
                let args = args.into_iter().map(OsString::from).collect::<Vec<_>>();
                let opts = Options::parse(&args, tuning).unwrap();
                let flags = opts.selection.as_slice();
                assert!(matches!(flags[0], "-p" | "--package"));
                assert_eq!(flags[1], "app");
                assert!(matches!(flags[2], "-F" | "--features"));
                assert_eq!(
                    &flags[3..],
                    &["addon", "--target", "wasm32-unknown-unknown"]
                );
                let query = opts.query("tree");
                assert!(query.get_args().any(|v| v == "--locked"));
                assert_eq!(query.get_args().any(|v| v == "--offline"), tuning);
            }
        }
    }

    #[test]
    fn names_preserve_dual_use_packages_and_workspace_overrides() {
        let full = tree_names(
            b"tool v1.0.0 (proc-macro)
shared v2.0.0
shared v3.0.0 (*)
local v1.0.0 (a b)
leaf-crypto v1.0.0
",
        )
        .unwrap();
        let runtime = tree_names(b"shared v2.0.0\n").unwrap();
        let local = Names::from(["local".to_string()]);
        let text = render("suite", &full, &runtime, &local, false).unwrap();
        let p = Catalog::parse(&text)
            .unwrap()
            .resolve("suite", true)
            .unwrap();
        assert_eq!(
            p.packages,
            BTreeMap::from([("leaf-crypto".into(), 1), ("tool".into(), 0)])
        );
        assert_eq!(p.dependencies, 1);
        assert_eq!(p.opt_level, 0);
        let result: Value =
            serde_json::from_str(&render("suite", &full, &runtime, &local, true).unwrap()).unwrap();
        assert_eq!(result["profiles"]["suite"]["packages"], json!({"tool":0}));
    }

    #[test]
    fn refuse_ambiguous_inputs() {
        let names = Names::new();
        for bad in ["release", "once", "a.b", "A", "dev", "", "a]\n[profiles.x"] {
            assert!(render(bad, &names, &names, &names, false).is_err());
        }
        assert!(tree_names(b"").is_err());
        assert!(tree_names(b"not a package\n").is_err());
        assert!(
            render(
                "tuned",
                &names,
                &Names::from(["missing".into()]),
                &names,
                false
            )
            .is_err()
        );
    }
}
