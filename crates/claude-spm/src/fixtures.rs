//! The cases in the repository's `fixtures/`, which the Node CLI's tests run too.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{Config, doctor, repo, store};

fn fixture(name: &str) -> Vec<Value> {
    serde_json::from_value(object(name)).unwrap()
}

fn object(name: &str) -> Value {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(format!("{name}.json"));
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// A folder holding the fixture's `tree`.
fn plant(tag: &str, tree: &Value) -> PathBuf {
    let root = std::env::temp_dir().join(format!("claude-spm-fx-{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    for (rel, content) in tree.as_object().into_iter().flatten() {
        let file = root.join(rel);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text(content)).unwrap();
    }
    root
}

#[test]
fn specs() {
    for case in fixture("specs") {
        let spec = text(&case["spec"]);
        match repo::parse_repo(spec) {
            Ok(r) => assert_eq!(
                json!({"spec": spec, "url": r.url, "ref": r.r#ref, "subdir": r.subdir}),
                case
            ),
            Err(_) => assert_eq!(case["error"], true, "{spec}"),
        }
    }
}

#[test]
fn cache_folders() {
    let cfg = Config {
        cache_dir: PathBuf::from("cache"),
        ..Config::from_env()
    };
    for case in fixture("cache-folders") {
        let spec = text(&case["spec"]);
        let path = repo::cache_path(&cfg, &repo::parse_repo(spec).unwrap());
        assert_eq!(path, cfg.cache_dir.join(text(&case["folder"])), "{spec}");
    }
}

#[test]
fn order() {
    let sorted: Vec<String> = serde_json::from_value(object("order")["sorted"].clone()).unwrap();
    let mut shuffled = sorted.clone();
    shuffled.reverse();
    shuffled.sort_by(|a, b| store::locale_cmp(a, b));
    assert_eq!(shuffled, sorted);
}

#[test]
fn hashes() {
    for (i, case) in fixture("hashes").iter().enumerate() {
        let root = plant(&format!("hash{i}"), &case["tree"]);
        assert_eq!(
            store::hash_dir(&root).unwrap(),
            text(&case["hash"]),
            "{}",
            case["name"]
        );
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn manifests() {
    for (i, case) in fixture("manifests").iter().enumerate() {
        let root = plant(&format!("manifest{i}"), &Value::Null);
        let file = root.join("spm.json");
        fs::write(&file, case["input"].to_string()).unwrap();
        store::write_manifest(&file, &store::read_manifest(&file).unwrap()).unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            text(&case["written"]),
            "{}",
            case["name"]
        );
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn overrides() {
    for (i, case) in fixture("overrides").iter().enumerate() {
        let root = plant(&format!("override{i}"), &case["tree"]);
        let project = root.join("project/.claude");
        fs::create_dir_all(&project).unwrap();
        let settings = project.join("settings.json");
        fs::write(&settings, case["settings"].to_string()).unwrap();
        let global = root.join("global");
        store::sync_overrides(&settings, &global, &project.join("skills")).unwrap();
        let read = || fs::read_to_string(&settings).unwrap();
        assert_eq!(read(), text(&case["isolated"]), "{}", case["name"]);
        store::remove_overrides(&settings, &global).unwrap();
        assert_eq!(read(), text(&case["restored"]), "{}", case["name"]);
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn inheritance() {
    for (i, case) in fixture("inheritance").iter().enumerate() {
        let root = plant(&format!("inherit{i}"), &case["tree"]);
        let project = root.join(text(&case["project"]));
        let claude = project.join(".claude");
        fs::create_dir_all(&claude).unwrap();
        let settings = claude.join("settings.json");
        fs::write(&settings, case["settings"].to_string()).unwrap();
        let cfg = Config {
            global_dir: root.join("global"),
            claude_dir: root.join("claude"),
            ..Config::from_env()
        };
        let skills = claude.join("skills");
        let overrides = || json!(store::read_overrides(&settings));
        let listed: Vec<Value> = store::list_inherited(&cfg, &settings, &project, &skills)
            .iter()
            .map(|s| {
                let source = s.source.strip_prefix(&root).unwrap();
                json!({
                    "name": s.name,
                    "description": s.description,
                    "source": source.to_string_lossy().replace('\\', "/"),
                    "enabled": s.enabled,
                    "globalClash": s.global_clash,
                })
            })
            .collect();
        let name = &case["name"];
        assert_eq!(json!(listed), case["listed"], "{name}");
        store::sync_inherited(&cfg, &settings, &project, &skills).unwrap();
        assert_eq!(overrides(), case["stopped"], "{name}");
        store::restore_inherited(&cfg, &settings, &project, None).unwrap();
        assert_eq!(overrides(), case["restored"], "{name}");
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn doctor_reports() {
    for (i, case) in fixture("doctor").iter().enumerate() {
        let root = plant(&format!("doctor{i}"), &case["tree"]);
        let manifest_file = root.join("spm.json");
        fs::write(&manifest_file, case["manifest"].to_string()).unwrap();
        let counts: HashMap<String, u32> = serde_json::from_value(case["counts"].clone()).unwrap();
        let report = doctor::build_report(&doctor::Input {
            manifest: &store::read_manifest(&manifest_file).unwrap(),
            skills_dir: &root.join("project/.claude/skills"),
            global_dir: &root.join("global"),
            overrides: &serde_json::from_value(case["overrides"].clone()).unwrap(),
            counts: &counts,
            has_usage: case["hasUsage"].as_bool().unwrap(),
        });
        let skills: Vec<Value> = report
            .skills
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "source": s.source,
                    "descriptionTokens": s.description_tokens,
                    "bodyTokens": s.body_tokens,
                    "uses": s.uses,
                    "reasons": s.reasons,
                })
            })
            .collect();
        assert_eq!(
            json!({"skills": skills, "advised": !report.advice.is_empty()}),
            case["expected"],
            "{}",
            case["name"]
        );
        let _ = fs::remove_dir_all(root);
    }
}
