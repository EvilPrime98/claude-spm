use std::fs;
use std::process::Command;

use super::*;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("claude-spm-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// An spm that stays inside `root`.
fn spm(root: &Path) -> Spm {
    Spm::new(Config {
        cache_dir: root.join("cache"),
        global_dir: root.join("global"),
        claude_dir: root.join("claude"),
        repo_override: None,
        path: None,
        skillsmp_api_key: None,
        user_agent: "claude-spm tests".into(),
    })
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn commit(repo: &Path, message: &str) {
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", message]);
}

fn write_skill(dir: &Path, name: &str, description: &str) {
    let d = dir.join(name);
    fs::create_dir_all(&d).unwrap();
    fs::write(
        d.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\nbody of {name}\n"),
    )
    .unwrap();
}

/// A repo at `root/<folder>` holding `skills`, and its spec.
fn upstream(root: &Path, folder: &str, skills: &[&str]) -> (PathBuf, String) {
    let repo = root.join(folder);
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    for name in skills {
        write_skill(&repo.join("skills"), name, &format!("About {name}"));
    }
    commit(&repo, "one");
    let spec = repo.to_string_lossy().replace('\\', "/");
    (repo, spec)
}

fn json(file: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn review(prepared: Result<Prepared>) -> Review {
    match prepared.unwrap() {
        Prepared::Review(r) => *r,
        Prepared::Done(r) => panic!("expected a review, got {r}"),
    }
}

fn done(prepared: Result<Prepared>) -> Outcome {
    match prepared.unwrap() {
        Prepared::Done(r) => r.outcome,
        Prepared::Review(r) => panic!("expected no review for {}", r.name),
    }
}

#[test]
fn full_lifecycle_against_a_local_repo() {
    let root = scratch("lifecycle");
    let spm = spm(&root);
    write_skill(&root.join("global"), "noisy", "A global skill");
    let (_, spec) = upstream(&root, "upstream", &["alpha", "beta"]);
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    let skill = |name: &str| project.join(".claude/skills").join(name);
    let settings = project.join(".claude/settings.json");
    let plain = InstallOptions::default();

    spm.init(&project, Some(&spec), true).unwrap();
    assert_eq!(json(&project.join("spm.json"))["repos"][0], spec.as_str());
    assert_eq!(json(&settings)["skillOverrides"]["noisy"], "off");

    let rows = spm.list_available(&project).unwrap();
    let found: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(found, ["alpha", "beta"]);
    assert_eq!(rows[0].description, "About alpha");

    // A failure does not hide what did install.
    let report = spm
        .install(&project, &names(&["alpha", "alph"]), &plain)
        .unwrap();
    assert!(report.has_failures());
    assert_eq!(
        report.skills[0].outcome,
        Outcome::Installed { global: false }
    );
    assert!(skill("alpha").join("SKILL.md").is_file());

    fs::write(skill("alpha").join("extra.txt"), "mine").unwrap();
    fs::create_dir_all(skill("own")).unwrap();
    fs::write(skill("own").join("SKILL.md"), "hand written").unwrap();
    let tracking: Vec<_> = spm
        .list(&project)
        .unwrap()
        .into_iter()
        .map(|s| (s.name, s.tracking))
        .collect();
    assert_eq!(
        tracking,
        [
            ("alpha".to_string(), Tracking::Modified),
            ("own".to_string(), Tracking::Untracked)
        ]
    );
    fs::remove_dir_all(skill("own")).unwrap();

    let out = spm.install(&project, &names(&["alpha"]), &plain).unwrap();
    assert_eq!(out.to_string(), "• alpha: already installed");
    assert!(skill("alpha").join("extra.txt").is_file());
    let force = InstallOptions {
        force: true,
        from: None,
    };
    spm.install(&project, &names(&["alpha"]), &force).unwrap();
    assert!(!skill("alpha").join("extra.txt").exists());

    // Update reports an edit it overwrites, and takes several names.
    spm.install(&project, &names(&["beta"]), &plain).unwrap();
    for name in ["alpha", "beta"] {
        fs::write(skill(name).join("extra.txt"), "mine").unwrap();
    }
    let out = spm.update(&project, &names(&["alpha"])).unwrap();
    assert_eq!(
        out.to_string(),
        "✓ alpha: updated (local edits overwritten)"
    );
    assert!(skill("beta").join("extra.txt").is_file());
    let out = spm
        .update(&project, &names(&["alpha", "beta", "missing"]))
        .unwrap();
    assert_eq!(
        out.to_string(),
        "• alpha: up to date\n✓ beta: updated (local edits overwritten)\n✗ missing: not installed"
    );

    // Reinstalling from spm.json recreates a deleted folder.
    fs::remove_dir_all(skill("alpha")).unwrap();
    spm.install(&project, &[], &plain).unwrap();
    assert!(skill("alpha").join("SKILL.md").is_file());

    let err = spm.repo_rm(&project, &spec, false).unwrap_err();
    assert!(err.to_string().contains("is used by alpha, beta"), "{err}");
    spm.repo_rm(&project, &spec, true).unwrap();
    assert_eq!(
        json(&project.join("spm.json"))["skills"]["alpha"],
        Value::Null
    );
    assert_eq!(
        spm.repo_add(&project, &spec).unwrap(),
        RepoAdded::Added { skills: 2 }
    );

    let out = spm.uninstall(&project, &names(&["beta", "ghost"])).unwrap();
    assert_eq!(out.to_string(), "✓ removed beta\n✗ ghost: not installed");

    // Pruning removes project skills and turns global ones off.
    spm.init(&project, None, false).unwrap();
    assert!(json(&settings).get("skillOverrides").is_none());
    let report = spm.doctor(&project, 60).unwrap();
    assert_eq!(report.days, 60);
    assert!(report.body_tokens() > 0);
    spm.prune(&project, &report.skills).unwrap();
    assert!(!skill("alpha").exists());
    assert_eq!(json(&settings)["skillOverrides"]["noisy"], "off");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn from_picks_a_repo_of_the_pool() {
    let root = scratch("from");
    let spm = spm(&root);
    let (_, first) = upstream(&root, "first", &["demo"]);
    let (_, second) = upstream(&root, "second", &["demo"]);
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    spm.init(&project, Some(&first), false).unwrap();
    spm.repo_add(&project, &second).unwrap();
    let demo = names(&["demo"]);

    let out = spm
        .install(&project, &demo, &InstallOptions::default())
        .unwrap();
    assert!(out.skills[0].clash.is_some(), "{out}");
    let from = InstallOptions {
        force: true,
        from: Some(second.clone()),
    };
    let out = spm.install(&project, &demo, &from).unwrap();
    assert_eq!(out.to_string(), "✓ demo");
    assert_eq!(
        json(&project.join("spm.json"))["skills"]["demo"],
        second.as_str()
    );

    let outside = InstallOptions {
        force: false,
        from: Some("o/r".into()),
    };
    assert!(matches!(
        spm.install(&project, &demo, &outside),
        Err(Error::NotInPool(_))
    ));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn market_install_update_latest_and_global() {
    let root = scratch("market");
    let spm = spm(&root);
    let (repo, spec) = upstream(&root, "upstream", &["alpha"]);
    fs::write(repo.join("skills/alpha/run.sh"), "echo hi").unwrap();
    commit(&repo, "script");
    let hit = Hit {
        name: "alpha".into(),
        author: "me".into(),
        description: String::new(),
        repo: spec.clone(),
        stars: 0,
    };
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    let alpha = project.join(".claude/skills/alpha");
    let manifest = || json(&project.join("spm.json"));

    // Review first: nothing is copied until it is confirmed.
    let first = review(spm.prepare_install_hit(&project, &hit, false, false));
    assert!(!alpha.exists());
    assert!(
        first.text().contains("script or binary: run.sh"),
        "{}",
        first.text()
    );
    let first_sha = first.sha.clone();
    spm.confirm(&project, first.clone()).unwrap();
    assert!(alpha.join("run.sh").is_file());
    assert_eq!(
        manifest()["skills"]["alpha"],
        serde_json::json!({"repo": spec, "ref": first_sha, "market": "skillsmp"})
    );
    let state = json(&project.join(".claude/.spm-state.json"));
    assert_eq!(state["skills"]["alpha"]["hash"], first.hash.as_str());
    assert_eq!(
        done(spm.prepare_install_hit(&project, &hit, false, false)),
        Outcome::AlreadyInstalled
    );
    review(spm.prepare_install_hit(&project, &hit, false, true));

    // Nothing new upstream: edits are kept, a deleted folder comes back.
    assert_eq!(
        done(spm.prepare_update_latest(&project, "alpha")),
        Outcome::UpToDate
    );
    fs::write(alpha.join("mine.txt"), "mine").unwrap();
    assert_eq!(
        done(spm.prepare_update_latest(&project, "alpha")),
        Outcome::EditsKept
    );
    assert!(alpha.join("mine.txt").is_file());
    fs::remove_dir_all(&alpha).unwrap();
    assert_eq!(
        done(spm.prepare_update_latest(&project, "alpha")),
        Outcome::Installed { global: false }
    );
    assert!(spm.outdated(&project).unwrap().is_empty());

    // A new upstream commit asks for a review, and only confirming moves the pin.
    fs::write(repo.join("skills/alpha/extra.md"), "more").unwrap();
    commit(&repo, "two");
    assert_eq!(spm.outdated(&project).unwrap(), ["alpha"]);
    let next = review(spm.prepare_update_latest(&project, "alpha"));
    assert_eq!(next.from.as_deref(), Some(first_sha.as_str()));
    assert_ne!(next.sha, first_sha);
    assert!(!alpha.join("extra.md").exists());
    let out = spm.confirm(&project, next.clone()).unwrap();
    assert_eq!(out.to_string(), "✓ alpha: updated");
    assert!(alpha.join("extra.md").is_file());
    assert_eq!(manifest()["skills"]["alpha"]["ref"], next.sha.as_str());

    // A plain update stays on the pinned commit.
    let out = spm.update(&project, &[]).unwrap();
    assert_eq!(out.to_string(), "• alpha: up to date");
    assert!(matches!(
        spm.prepare_update_latest(&project, "nope"),
        Err(Error::NotInstalled(_))
    ));

    // A clone that changes after the review is not installed.
    let stale = review(spm.prepare_install_hit(&project, &hit, true, false));
    fs::write(stale.src.join("sneaky.sh"), "rm -rf /").unwrap();
    assert!(matches!(
        spm.confirm(&project, stale),
        Err(Error::ChangedSinceReview(_))
    ));
    fs::remove_dir_all(root.join("cache")).unwrap();

    // Global installs: reviewed market ones and pool ones, nothing recorded.
    let global = root.join("global");
    let reviewed = review(spm.prepare_install_hit(&project, &hit, true, false));
    spm.confirm(&project, reviewed).unwrap();
    assert!(global.join("alpha/SKILL.md").is_file());
    spm.init(&project, Some(&spec), false).unwrap();
    fs::remove_dir_all(global.join("alpha")).unwrap();
    let plain = InstallOptions::default();
    let out = spm
        .install_global(&project, &names(&["alpha", "zzz"]), &plain)
        .unwrap();
    assert!(out.to_string().contains("✓ alpha (global)"), "{out}");
    assert!(out.has_failures());
    assert!(global.join("alpha/SKILL.md").is_file());
    assert!(
        manifest()["skills"]["alpha"].is_object(),
        "global installs record nothing"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stop_inheritance_and_use_global() {
    let root = scratch("inherit");
    let spm = spm(&root);
    let project = root.join("app");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    write_skill(&root.join(".claude/skills"), "parent", "From above");
    fs::write(project.join("spm.json"), "{}").unwrap();
    let enabled = || spm.snapshot(&project).inherited[0].enabled;

    assert!(enabled());
    spm.set_stop_inheritance(&project, true).unwrap();
    assert!(!enabled());
    assert!(spm.snapshot(&project).manifest.unwrap().stop_inheritance);
    spm.set_stop_inheritance(&project, false).unwrap();
    assert!(enabled());

    write_skill(&root.join("global"), "both", "Global copy");
    write_skill(&project.join(".claude/skills"), "both", "Project copy");
    spm.init(&project, None, true).unwrap();
    let out = spm.use_global(&project, "both").unwrap();
    assert_eq!(out.to_string(), "✓ removed both");
    let globals = spm.snapshot(&project).globals;
    assert!(globals[0].enabled, "{globals:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn unsafe_names_are_refused_before_anything_is_touched() {
    let root = scratch("unsafe");
    let spm = spm(&root);
    let project = root.join("project");
    fs::create_dir_all(project.join(".claude/skills")).unwrap();
    let bad = names(&["../../.."]);
    assert!(matches!(
        spm.uninstall(&project, &bad),
        Err(Error::InvalidName(_))
    ));
    assert!(spm.update(&project, &bad).is_err());
    assert!(
        spm.install(&project, &bad, &InstallOptions::default())
            .is_err()
    );
    fs::write(project.join("spm.json"), r#"{"skills":{"..":"o/r"}}"#).unwrap();
    assert!(spm.update(&project, &[]).is_err());
    assert!(project.join(".claude").is_dir());
    let _ = fs::remove_dir_all(&root);
}
