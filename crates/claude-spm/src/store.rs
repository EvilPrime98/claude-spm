//! Skill folders, `spm.json`, `.claude/.spm-state.json` and `skillOverrides`: the on-disk formats
//! shared with the Node `spm` CLI.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use icu_collator::options::CollatorOptions;
use icu_collator::{Collator, CollatorBorrowed};
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{Config, Error, Result};

pub(super) fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid regex"))
}

/// Order of two names as the Node CLI's `Intl.Collator("en")` sorts them.
pub fn locale_cmp(a: &str, b: &str) -> Ordering {
    static COLLATOR: OnceLock<CollatorBorrowed<'static>> = OnceLock::new();
    COLLATOR
        .get_or_init(|| {
            Collator::try_new(Default::default(), CollatorOptions::default())
                .expect("the root collation is compiled in")
        })
        .compare(a, b)
        .then_with(|| a.cmp(b))
}

/// Non-hidden directories (or symlinks) of `dir` that hold a `SKILL.md`, sorted.
pub fn list_skills(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<String> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            (!name.starts_with('.') && path.is_dir() && path.join("SKILL.md").exists())
                .then_some(name)
        })
        .collect();
    found.sort_by(|a, b| locale_cmp(a, b));
    found
}

/// Whether `name` can be joined to a skills folder without leaving it: no separators, drive
/// prefixes or control characters, and no trailing dot or space (`.`, `..`, and spellings Windows
/// trims down to another folder).
pub fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(|c: char| matches!(c, '/' | '\\' | ':') || c.is_ascii_control())
        && !name.ends_with(['.', ' '])
}

pub fn check_name(name: &str) -> Result<()> {
    if is_safe_name(name) {
        Ok(())
    } else {
        Err(Error::InvalidName(name.to_string()))
    }
}

const SKIP: [&str; 3] = ["node_modules", "dist", "build"];
const MAX_DEPTH: usize = 6;

/// Skills in `root` and in any `skills/` folder below it, as (name, directory). A `root` that is
/// itself a skill is a single-skill repo. The shallowest match wins when names collide.
pub fn find_skills(root: &Path, root_name: &str) -> Vec<(String, PathBuf)> {
    static NAME: OnceLock<Regex> = OnceLock::new();
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    if root.join("SKILL.md").exists() {
        let declared = read_name(root).unwrap_or_default();
        let name = if re(&NAME, r"^[A-Za-z0-9_.-]+$").is_match(&declared) && is_safe_name(&declared)
        {
            declared
        } else {
            root_name.to_string()
        };
        if is_safe_name(&name) {
            found.push((name, root.to_path_buf()));
        }
        return found;
    }
    let add = |found: &mut Vec<(String, PathBuf)>, dir: &Path| {
        for name in list_skills(dir) {
            if !found.iter().any(|(n, _)| *n == name) {
                let path = dir.join(&name);
                found.push((name, path));
            }
        }
    };
    add(&mut found, root);
    let mut level = vec![root.to_path_buf()];
    for _ in 0..MAX_DEPTH {
        if level.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for dir in &level {
            let Ok(rd) = fs::read_dir(dir) else { continue };
            let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
            entries.sort_by(|a, b| {
                locale_cmp(
                    &a.file_name().to_string_lossy(),
                    &b.file_name().to_string_lossy(),
                )
            });
            for e in entries {
                let name = e.file_name().to_string_lossy().into_owned();
                // `isDirectory()` on a dirent does not follow symlinks.
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if !is_dir || name.starts_with('.') || SKIP.contains(&name.as_str()) {
                    continue;
                }
                let full = e.path();
                if full.join("SKILL.md").exists() {
                    continue;
                }
                if name == "skills" {
                    add(&mut found, &full);
                }
                next.push(full);
            }
        }
        level = next;
    }
    found
}

fn strip_quotes(s: &str) -> &str {
    let s = s.trim();
    let s = s.strip_prefix(['"', '\'']).unwrap_or(s);
    s.strip_suffix(['"', '\'']).unwrap_or(s)
}

/// The `name:` line of a `SKILL.md`.
pub fn read_name(dir: &Path) -> Option<String> {
    static NAME: OnceLock<Regex> = OnceLock::new();
    let text = fs::read_to_string(dir.join("SKILL.md")).ok()?;
    let m = re(&NAME, r"(?m)^name:\s*(.+)$").captures(&text)?;
    Some(strip_quotes(&m[1]).to_string())
}

/// The folder name plus the `name:` field of its `SKILL.md`.
pub fn skill_names(dir: &Path, folder: &str) -> Vec<String> {
    let mut names = vec![folder.to_string()];
    if let Some(n) = read_name(&dir.join(folder))
        && !names.contains(&n)
    {
        names.push(n);
    }
    names
}

/// Fields of a `SKILL.md` front matter plus its body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedSkill {
    pub name: String,
    pub description: String,
    pub argument_hint: String,
    pub body: String,
}

/// Split a `SKILL.md` into the always-loaded front matter fields and the rest. Folded (`>`) and
/// literal (`|`) YAML scalars are joined into one line.
pub fn parse_skill(text: &str) -> ParsedSkill {
    static FRONT: OnceLock<Regex> = OnceLock::new();
    static MARKER: OnceLock<Regex> = OnceLock::new();
    let m = re(&FRONT, r"(?s)\A---\r?\n(.*?)\r?\n---\r?\n?").captures(text);
    let front = m.as_ref().map_or("", |m| m.get(1).unwrap().as_str());
    let field = |key: &str| -> String {
        let pattern = format!(r"(?m)^{key}:[ \t]*(.*)$((?:\r?\n[ \t]+.*)*)");
        let Some(c) = Regex::new(&pattern).unwrap().captures(front) else {
            return String::new();
        };
        let first = if re(&MARKER, r"^[>|][+-]?$").is_match(c[1].trim()) {
            ""
        } else {
            &c[1]
        };
        let joined = std::iter::once(first)
            .chain(c[2].split('\n'))
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        strip_quotes(&joined).to_string()
    };
    let body_at = m.map_or(0, |m| m.get(0).unwrap().end());
    ParsedSkill {
        name: field("name"),
        description: field("description"),
        argument_hint: field("argument-hint"),
        body: text[body_at..].to_string(),
    }
}

/// First 16 hex characters of a SHA-256 over the relative paths and contents under `dir`
/// (sorted, `.git` ignored, symlinks hashed by target).
pub fn hash_dir(dir: &Path) -> std::io::Result<String> {
    fn walk(root: &Path, d: &Path, h: &mut Sha256) -> std::io::Result<()> {
        let mut entries: Vec<_> = fs::read_dir(d)?.collect::<Result<_, _>>()?;
        entries.sort_by(|a, b| {
            locale_cmp(
                &a.file_name().to_string_lossy(),
                &b.file_name().to_string_lossy(),
            )
        });
        for e in entries {
            if e.file_name() == ".git" {
                continue;
            }
            let full = e.path();
            let ty = e.file_type()?;
            if ty.is_dir() {
                walk(root, &full, h)?;
            } else {
                let rel = full.strip_prefix(root).unwrap_or(&full);
                h.update(rel.to_string_lossy().replace('\\', "/").as_bytes());
                if ty.is_symlink() {
                    let target = fs::read_link(&full)?;
                    h.update(format!("-> {}", target.to_string_lossy()).as_bytes());
                } else {
                    h.update(fs::read(&full)?);
                }
            }
        }
        Ok(())
    }
    let mut h = Sha256::new();
    walk(dir, dir, &mut h)?;
    Ok(hex(&h.finalize())[..16].to_string())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Copy a skill folder over `dest`, replacing it. Symlinks are followed, `.git` is left out.
pub fn copy_skill(src: &Path, dest: &Path) -> std::io::Result<()> {
    fn copy(src: &Path, dest: &Path) -> std::io::Result<()> {
        fs::create_dir_all(dest)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            if e.file_name() == ".git" {
                continue;
            }
            let (from, to) = (e.path(), dest.join(e.file_name()));
            if from.is_dir() {
                copy(&from, &to)?;
            } else {
                fs::copy(&from, &to)?;
            }
        }
        Ok(())
    }
    if dest.exists() {
        fs::remove_dir_all(dest)?;
    }
    copy(src, dest)
}

// ---- spm.json ------------------------------------------------------------------------------

/// `spm.json`. Keys other than `repos` and `skills` (`isolate`, `stopInheritance`, anything a newer
/// CLI adds) are kept in `rest` and written back untouched.
#[derive(Debug, Clone, Default)]
pub struct Manifest {
    pub repos: Vec<String>,
    /// Skill name to its source: a repo spec, `null`, or a market entry object.
    pub skills: BTreeMap<String, Value>,
    pub rest: Map<String, Value>,
}

impl Manifest {
    pub fn isolate(&self) -> bool {
        self.rest
            .get("isolate")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn set_isolate(&mut self, on: bool) {
        self.rest.insert("isolate".into(), Value::Bool(on));
    }

    pub fn stop_inheritance(&self) -> bool {
        self.rest
            .get("stopInheritance")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn set_stop_inheritance(&mut self, on: bool) {
        self.rest.insert("stopInheritance".into(), Value::Bool(on));
    }
}

fn read_json(file: &Path) -> Result<Option<Value>> {
    match fs::read_to_string(file) {
        Ok(s) => serde_json::from_str(&s)
            .map(Some)
            .map_err(|source| Error::Parse {
                file: file.to_path_buf(),
                source,
            }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Read {
            file: file.to_path_buf(),
            source,
        }),
    }
}

fn write_json(file: &Path, data: &Value) -> Result<()> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(file, format!("{data:#}\n")).map_err(|source| Error::Write {
        file: file.to_path_buf(),
        source,
    })
}

/// The entries of a map in the order the Node CLI writes them.
fn sorted(map: &BTreeMap<String, Value>) -> Map<String, Value> {
    let mut entries: Vec<_> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    entries.sort_by(|a, b| locale_cmp(&a.0, &b.0));
    entries.into_iter().collect()
}

/// Read `spm.json`; a missing file is an empty manifest. The legacy format (`repo` string and a
/// `skills` array) is migrated on read.
pub fn read_manifest(file: &Path) -> Result<Manifest> {
    let Some(Value::Object(mut obj)) = read_json(file)? else {
        return Ok(Manifest::default());
    };
    let repo = obj.remove("repo");
    let repos = obj.remove("repos");
    let skills = obj.remove("skills");
    let mut pool: Vec<String> = Vec::new();
    let listed = repo
        .into_iter()
        .chain(repos.into_iter().flat_map(|r| match r {
            Value::Array(a) => a,
            _ => Vec::new(),
        }))
        .filter_map(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.is_empty());
    for r in listed {
        if !pool.contains(&r) {
            pool.push(r);
        }
    }
    let skills = match skills {
        Some(Value::Array(names)) => names
            .into_iter()
            .filter_map(|n| n.as_str().map(str::to_string))
            .map(|n| {
                (
                    n,
                    pool.first()
                        .map_or(Value::Null, |r| Value::String(r.clone())),
                )
            })
            .collect(),
        Some(Value::Object(o)) => o.into_iter().collect(),
        _ => BTreeMap::new(),
    };
    for name in skills.keys() {
        check_name(name)?;
    }
    Ok(Manifest {
        repos: pool,
        skills,
        rest: obj,
    })
}

pub fn write_manifest(file: &Path, m: &Manifest) -> Result<()> {
    let mut out = Map::new();
    let mut repos: Vec<&String> = Vec::new();
    for r in &m.repos {
        if !repos.contains(&r) {
            repos.push(r);
        }
    }
    out.insert(
        "repos".into(),
        repos.into_iter().cloned().map(Value::String).collect(),
    );
    out.insert("skills".into(), Value::Object(sorted(&m.skills)));
    for (k, v) in &m.rest {
        out.insert(k.clone(), v.clone());
    }
    write_json(file, &Value::Object(out))
}

// ---- .claude/.spm-state.json ---------------------------------------------------------------

/// What `spm` last copied for a skill, to tell later whether it was edited by hand.
pub type State = BTreeMap<String, Value>;

pub fn read_state(file: &Path) -> Result<State> {
    Ok(match read_json(file)? {
        Some(Value::Object(mut o)) => match o.remove("skills") {
            Some(Value::Object(s)) => s.into_iter().collect(),
            _ => State::new(),
        },
        _ => State::new(),
    })
}

pub fn write_state(file: &Path, state: &State) -> Result<()> {
    let mut out = Map::new();
    out.insert("skills".into(), Value::Object(sorted(state)));
    write_json(file, &Value::Object(out))
}

pub fn state_entry(hash: &str, sha: &str) -> Value {
    serde_json::json!({ "hash": hash, "sha": sha })
}

pub fn state_hash(state: &State, name: &str) -> Option<String> {
    state.get(name)?.get("hash")?.as_str().map(str::to_string)
}

// ---- .claude/settings.json ----------------------------------------------------------------

fn read_settings(file: &Path) -> Result<Map<String, Value>> {
    match read_json(file)? {
        Some(Value::Object(o)) => Ok(o),
        _ => Ok(Map::new()),
    }
}

/// Hide global skills in the project: each gets `"off"` in `skillOverrides`, unless a local skill
/// has the same name (an existing `"off"` is then removed).
pub fn sync_overrides(settings_file: &Path, global_dir: &Path, local_dir: &Path) -> Result<()> {
    let mut settings = read_settings(settings_file)?;
    let mut keep: Vec<String> = Vec::new();
    for folder in list_skills(local_dir) {
        keep.extend(skill_names(local_dir, &folder));
    }
    let mut overrides = match settings.get("skillOverrides") {
        Some(Value::Object(o)) => o.clone(),
        _ => Map::new(),
    };
    for folder in list_skills(global_dir) {
        for n in skill_names(global_dir, &folder) {
            if keep.contains(&n) {
                if overrides.get(&n).and_then(Value::as_str) == Some("off") {
                    overrides.shift_remove(&n);
                }
            } else {
                overrides.insert(n, Value::String("off".into()));
            }
        }
    }
    settings.insert("skillOverrides".into(), Value::Object(overrides));
    write_json(settings_file, &Value::Object(settings))
}

/// Undo `sync_overrides`: drop the `"off"` entries for global skills, and `skillOverrides`
/// itself once empty. Does nothing when the file is missing or unreadable.
pub fn remove_overrides(settings_file: &Path, global_dir: &Path) -> Result<()> {
    let Ok(Some(Value::Object(mut settings))) = read_json(settings_file) else {
        return Ok(());
    };
    let Some(Value::Object(overrides)) = settings.get_mut("skillOverrides") else {
        return Ok(());
    };
    for folder in list_skills(global_dir) {
        for n in skill_names(global_dir, &folder) {
            if overrides.get(&n).and_then(Value::as_str) == Some("off") {
                overrides.shift_remove(&n);
            }
        }
    }
    if overrides.is_empty() {
        settings.shift_remove("skillOverrides");
    }
    write_json(settings_file, &Value::Object(settings))
}

/// `skillOverrides` of the project settings; empty when missing or unreadable.
pub fn read_overrides(settings_file: &Path) -> BTreeMap<String, String> {
    let Ok(Some(Value::Object(mut s))) = read_json(settings_file) else {
        return BTreeMap::new();
    };
    match s.remove("skillOverrides") {
        Some(Value::Object(o)) => o
            .into_iter()
            .filter_map(|(k, v)| v.as_str().map(|v| (k, v.to_string())))
            .collect(),
        _ => BTreeMap::new(),
    }
}

// ---- skills inherited from parent folders ---------------------------------------------------

fn parent_folders<'a>(cfg: &Config, project: &'a Path) -> Vec<&'a Path> {
    let Some(root) = project.ancestors().find(|d| d.join(".git").exists()) else {
        return Vec::new();
    };
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let globals = [real(&cfg.global_dir), real(&cfg.claude_dir.join("skills"))];
    project
        .ancestors()
        .skip(1)
        .take_while(|d| d.starts_with(root))
        .filter(|d| !globals.contains(&real(&d.join(".claude").join("skills"))))
        .collect()
}

fn parent_skills(cfg: &Config, project: &Path) -> BTreeMap<String, (PathBuf, PathBuf)> {
    let mut found = BTreeMap::new();
    for parent in parent_folders(cfg, project) {
        let dir = parent.join(".claude").join("skills");
        for folder in list_skills(&dir) {
            for name in skill_names(&dir, &folder) {
                found
                    .entry(name)
                    .or_insert_with(|| (parent.to_path_buf(), dir.join(&folder)));
            }
        }
    }
    found
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InheritedSkill {
    pub name: String,
    pub description: String,
    pub source: PathBuf,
    pub enabled: bool,
    pub global_clash: bool,
}

pub fn list_inherited(
    cfg: &Config,
    settings_file: &Path,
    project: &Path,
    local_dir: &Path,
) -> Vec<InheritedSkill> {
    let local = names_in(local_dir);
    let global = names_in(&cfg.global_dir);
    let overrides = read_overrides(settings_file);
    let mut out: Vec<InheritedSkill> = parent_skills(cfg, project)
        .into_iter()
        .filter(|(name, _)| !local.contains(name))
        .map(|(name, (source, dir))| {
            let global_clash = global.contains(&name);
            InheritedSkill {
                description: fs::read_to_string(dir.join("SKILL.md"))
                    .map(|t| parse_skill(&t).description)
                    .unwrap_or_default(),
                enabled: !global_clash && overrides.get(&name).map(String::as_str) != Some("off"),
                global_clash,
                source,
                name,
            }
        })
        .collect();
    out.sort_by(|a, b| locale_cmp(&a.name, &b.name));
    out
}

pub fn sync_inherited(
    cfg: &Config,
    settings_file: &Path,
    project: &Path,
    local_dir: &Path,
) -> Result<()> {
    let local = names_in(local_dir);
    let global = names_in(&cfg.global_dir);
    let overrides = read_overrides(settings_file);
    for name in parent_skills(cfg, project).into_keys() {
        let off = !local.contains(&name);
        let is_off = overrides.get(&name).map(String::as_str) == Some("off");
        if off != is_off && !global.contains(&name) {
            set_override(settings_file, &name, off)?;
        }
    }
    Ok(())
}

pub fn restore_inherited(
    cfg: &Config,
    settings_file: &Path,
    project: &Path,
    only: Option<&str>,
) -> Result<()> {
    let global = names_in(&cfg.global_dir);
    let overrides = read_overrides(settings_file);
    for name in parent_skills(cfg, project).into_keys() {
        if only.is_none_or(|n| n == name)
            && !global.contains(&name)
            && overrides.get(&name).map(String::as_str) == Some("off")
        {
            set_override(settings_file, &name, false)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalSkill {
    pub name: String,
    pub description: String,
    pub enabled: bool,
}

fn names_in(dir: &Path) -> Vec<String> {
    list_skills(dir)
        .iter()
        .flat_map(|folder| skill_names(dir, folder))
        .collect()
}

pub fn shadowed_globals(global_dir: &Path, local_dir: &Path) -> BTreeSet<String> {
    let local = names_in(local_dir);
    names_in(global_dir)
        .into_iter()
        .filter(|n| local.contains(n))
        .collect()
}

pub fn list_globals(settings_file: &Path, global_dir: &Path, local_dir: &Path) -> Vec<GlobalSkill> {
    let shadowed = names_in(local_dir);
    let overrides = read_overrides(settings_file);
    let mut out: Vec<GlobalSkill> = Vec::new();
    for folder in list_skills(global_dir) {
        let description = fs::read_to_string(global_dir.join(&folder).join("SKILL.md"))
            .map(|t| parse_skill(&t).description)
            .unwrap_or_default();
        for name in skill_names(global_dir, &folder) {
            if shadowed.contains(&name) || out.iter().any(|g| g.name == name) {
                continue;
            }
            let enabled = overrides.get(&name).map(String::as_str) != Some("off");
            out.push(GlobalSkill {
                name,
                description: description.clone(),
                enabled,
            });
        }
    }
    out
}

pub fn set_override(settings_file: &Path, name: &str, off: bool) -> Result<()> {
    let mut settings = read_settings(settings_file)?;
    let mut overrides = match settings.get("skillOverrides") {
        Some(Value::Object(o)) => o.clone(),
        _ => Map::new(),
    };
    if off {
        overrides.insert(name.to_string(), Value::String("off".into()));
    } else if overrides.get(name).and_then(Value::as_str) == Some("off") {
        overrides.shift_remove(name);
    }
    if overrides.is_empty() {
        settings.shift_remove("skillOverrides");
    } else {
        settings.insert("skillOverrides".into(), Value::Object(overrides));
    }
    write_json(settings_file, &Value::Object(settings))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("claude-spm-store-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn skill(dir: &Path, name: &str) {
        fs::create_dir_all(dir.join(name)).unwrap();
        fs::write(
            dir.join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: about {name}\n---\nbody\n"),
        )
        .unwrap();
    }

    #[test]
    fn names_that_leave_the_skills_folder_are_refused() {
        for name in [
            "", ".", "..", "...", "a/b", "a\\b", "../x", "C:x", "name.", "name ",
        ] {
            assert!(!is_safe_name(name), "{name:?}");
        }
        for name in ["a", "my-skill", "v1.2", ".hidden", "notes 2"] {
            assert!(is_safe_name(name), "{name:?}");
        }
        let d = tmp("names");
        fs::write(d.join("SKILL.md"), "---\nname: ..\n---\n").unwrap();
        assert_eq!(find_skills(&d, "repo")[0].0, "repo");
        assert!(find_skills(&d, "..").is_empty());
        let manifest = d.join("spm.json");
        fs::write(&manifest, r#"{"skills":{"..":"o/r"}}"#).unwrap();
        assert!(read_manifest(&manifest).is_err());
    }

    #[test]
    fn set_override_preserves_other_keys_and_values() {
        let d = tmp("set");
        let f = d.join("settings.json");
        fs::write(
            &f,
            r#"{"theme":"x","skillOverrides":{"keep":"name-only","a":"off"}}"#,
        )
        .unwrap();
        set_override(&f, "b", true).unwrap();
        let o = read_overrides(&f);
        assert_eq!(o.get("b").map(String::as_str), Some("off"));
        assert_eq!(o.get("keep").map(String::as_str), Some("name-only"));
        set_override(&f, "a", false).unwrap();
        set_override(&f, "keep", false).unwrap();
        let o = read_overrides(&f);
        assert!(!o.contains_key("a"));
        assert_eq!(o.get("keep").map(String::as_str), Some("name-only"));
        let v: Value = serde_json::from_str(&fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["theme"], "x");
    }

    #[test]
    fn set_override_removes_empty_overrides() {
        let d = tmp("empty");
        let f = d.join("settings.json");
        set_override(&f, "a", true).unwrap();
        set_override(&f, "a", false).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&f).unwrap()).unwrap();
        assert!(v.get("skillOverrides").is_none());
    }

    #[test]
    fn list_globals_hides_shadowed_and_reports_state() {
        let d = tmp("globals");
        let (g, l) = (d.join("g"), d.join("l"));
        skill(&g, "one");
        skill(&g, "two");
        skill(&l, "two");
        let f = d.join("settings.json");
        fs::write(&f, r#"{"skillOverrides":{"one":"off"}}"#).unwrap();
        let list = list_globals(&f, &g, &l);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "one");
        assert!(!list[0].enabled);
        assert_eq!(list[0].description, "about one");
    }

    #[test]
    fn shadowed_globals_lists_names_in_both_folders() {
        let d = tmp("shadowed");
        let (g, l) = (d.join("g"), d.join("l"));
        skill(&g, "one");
        skill(&g, "two");
        skill(&l, "two");
        skill(&l, "three");
        let s = shadowed_globals(&g, &l);
        assert_eq!(s.into_iter().collect::<Vec<_>>(), vec!["two".to_string()]);
    }

    #[test]
    fn inherited_skills_come_from_parents_up_to_the_git_root() {
        let d = tmp("inherited");
        let repo = d.join("repo");
        let project = repo.join("mid").join("app");
        let (g, l) = (d.join("g"), project.join(".claude").join("skills"));
        skill(&d.join(".claude/skills"), "above-root");
        skill(&repo.join(".claude/skills"), "far");
        skill(&repo.join(".claude/skills"), "dup");
        skill(&repo.join(".claude/skills"), "shared");
        skill(&repo.join("mid/.claude/skills"), "dup");
        skill(&repo.join("mid/.claude/skills"), "own");
        skill(&l, "own");
        skill(&g, "shared");
        let cfg = Config {
            global_dir: g.clone(),
            claude_dir: d.join("claude"),
            ..Config::from_env()
        };
        let f = project.join(".claude").join("settings.json");
        assert!(list_inherited(&cfg, &f, &project, &l).is_empty(), "no repo");

        fs::create_dir_all(repo.join(".git")).unwrap();
        assert!(
            list_inherited(&cfg, &f, &repo, &l).is_empty(),
            "at the root"
        );
        let list = list_inherited(&cfg, &f, &project, &l);
        let names: Vec<_> = list.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["dup", "far", "shared"]);
        assert_eq!(list[0].source, repo.join("mid"));
        assert!(list[1].enabled && !list[1].global_clash);
        assert!(!list[2].enabled && list[2].global_clash);

        set_override(&f, "own", true).unwrap();
        sync_inherited(&cfg, &f, &project, &l).unwrap();
        let o = read_overrides(&f);
        assert_eq!(o.keys().collect::<Vec<_>>(), ["dup", "far"]);

        set_override(&f, "shared", true).unwrap();
        restore_inherited(&cfg, &f, &project, Some("far")).unwrap();
        assert_eq!(
            read_overrides(&f).keys().collect::<Vec<_>>(),
            ["dup", "shared"]
        );
        restore_inherited(&cfg, &f, &project, None).unwrap();
        assert_eq!(read_overrides(&f).keys().collect::<Vec<_>>(), ["shared"]);
    }
}
