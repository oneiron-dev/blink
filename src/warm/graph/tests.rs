use super::*;
use serde_json::json;

fn file(name: &str) -> PathBuf {
    Path::new(name).join("src/lib.rs")
}
fn changed(names: &[&str]) -> Candidate<'static> {
    Candidate {
        record: Path::new("slot.json"),
        changed: Some(names.len()),
        incompatible: vec![],
        pattern: Some(names.iter().map(|name| digest(&file(name))).collect()),
        timing: None,
        affected: None,
    }
}
fn fixture(edge: &str, plan: &Value) -> Option<Graph> {
    let root = std::env::current_dir().unwrap().join("test-workspace");
    let watch = ["app", "left", "right", "base", "inactive", "devonly"]
        .map(file)
        .into_iter()
        .collect();
    let node = |name: &str, deps: Vec<Value>| {
        json!({
            "name":name, "manifest_path":root.join(name).join("Cargo.toml"),
            "dependencies":deps, "targets":[{"kind":["bin"],"name":name}]
        })
    };
    let dep =
        |name: &str| json!({"path":root.join(name),"optional":false,"target":null,"kind":null});
    let mut extra = dep("left");
    match edge {
        "optional" => extra["optional"] = json!(true),
        "target" => extra["target"] = json!("cfg(unix)"),
        "build" => extra["kind"] = json!("build"),
        "dev" => extra["kind"] = json!("dev"),
        _ => (),
    }
    let mut dev = dep("devonly");
    dev["kind"] = json!("dev");
    let data = json!({"packages":[node("app",vec![dep("left"),dep("right"),dev]),
        node("left",vec![dep("base")]),node("right",vec![dep("base"),extra]),
        node("base",vec![]),node("inactive",vec![]),node("devonly",vec![])]});
    Graph::new(&serde_json::to_vec(&data).unwrap(), plan, &root, &watch)
}
fn graph(kind: &str) -> Graph {
    fixture(kind,&json!({"mode":"dev","args":["rustc","-p","app","--bin","app","--locked","--","-Clinker=cc"]})).unwrap()
}
#[test]
fn impact_is_a_set_and_not_a_sum() {
    let mut c = [changed(&["base", "left"]), changed(&["app", "right"])];
    assert_eq!(graph("normal").advise(&mut c), Some(1));
    assert_eq!(c[0].affected.unwrap().declared, 4);
    assert_eq!(c[1].affected.unwrap().unconditional, 2);
}
#[test]
fn no_comparison_for_disjoint_branches_or_equal_costs() {
    let mut c = [changed(&["left"]), changed(&["right"])];
    assert_eq!(graph("dev").advise(&mut c), None);
    let mut d = [changed(&["left"]), changed(&["left"])];
    assert_eq!(graph("normal").advise(&mut d), None);
}
#[test]
fn uncertain_edge_cannot_prove_the_subset() {
    for kind in ["optional", "build", "target"] {
        let mut c = [changed(&["left"]), changed(&["right"])];
        assert_eq!(graph(kind).advise(&mut c), None);
        assert_eq!(
            c[0].affected,
            Some(Count {
                unconditional: 2,
                declared: 3
            })
        );
        assert_eq!(
            c[1].affected,
            Some(Count {
                unconditional: 2,
                declared: 2
            })
        );
    }
    let mut c = [changed(&["left"]), changed(&["right"])];
    assert_eq!(graph("normal").advise(&mut c), Some(1));
}
#[test]
fn no_ordering_if_an_owner_is_missing_or_unreachable() {
    for unknown in ["unknown", "inactive", "devonly"] {
        let mut c = [changed(&["base"]), changed(&["app"]), changed(&[unknown])];
        assert_eq!(graph("normal").advise(&mut c), None);
        assert!(c.iter().all(|v| v.affected.is_none()));
    }
}
#[test]
fn never_overrides_fewer_changes_or_incompatible_slots() {
    let mut c = [changed(&["base"]), changed(&["app", "right"])];
    let g = graph("normal");
    assert_eq!(g.advise(&mut c), None);
    let mut a = changed(&["app"]);
    a.changed = None;
    a.pattern = None;
    assert_eq!(
        g.advise(&mut [a, changed(&["left"]), changed(&["right"])]),
        Some(2)
    );
    assert_eq!(g.advise(&mut [changed(&["base"]), changed(&[])]), None);
}
#[test]
fn roots_and_recipe_are_explicit() {
    for plan in [
        json!({"mode":"test","args":["test","-p","app"]}),
        json!({"mode":"check","args":["check","--workspace"]}),
        json!({"mode":"dev","args":["build","--locked"]}),
        json!({"mode":"dev","args":["build","--bin","app","--bin","app"]}),
        json!({"mode":"dev","args":["build","-p","base","--bin","app"]}),
        json!({"mode":"check","args":["check","-p","missing"]}),
    ] {
        assert!(fixture("normal", &plan).is_none());
    }
    let plan = json!({"mode":"check","args":["check","-p","left","-p","right","--tests"]});
    let mut c = [changed(&["base"]), changed(&["right"])];
    assert_eq!(fixture("normal", &plan).unwrap().advise(&mut c), Some(1));
}
