//! Skill package manager for Claude Code, compatible with the Node `spm` CLI: same `spm.json`,
//! same `.claude/.spm-state.json`, same clone cache, same isolation through `skillOverrides`. A
//! project works with either tool.
//!
//! [`Spm`] is the entry point. Market installs and `update --latest` are two-phase: `prepare_*`
//! fetches the skill and returns a [`Review`] (or finishes when there is nothing to review), and
//! [`Spm::confirm`] copies it once the user has approved.
//!
//! Every call blocks (filesystem, `git`, HTTP); async callers run them on a blocking pool.

mod config;
mod doctor;
mod error;
#[cfg(test)]
mod fixtures;
mod market;
mod repo;
mod review;
mod store;
mod types;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub use config::Config;
pub use doctor::{estimate_tokens, parse_ms};
pub use error::{Error, Result};
pub use market::{Hit, parse_ref as parse_market_ref};
pub use review::{Report as Inspection, Review};
pub use store::{GlobalSkill, InheritedSkill, ParsedSkill, parse_skill};
pub use types::*;

use repo::{Candidate, Pool, entry_spec, load_pool, pick_candidate, repo_key, repo_specs};
use store::{Manifest, State, check_name};

/// Where a prepare step ended up.
#[derive(Debug, Clone)]
pub enum Prepared {
    /// Nothing to approve.
    Done(SkillReport),
    /// Show the review, then call [`Spm::confirm`] if the user approves.
    Review(Box<Review>),
}

#[derive(Debug, Clone)]
pub struct Spm {
    config: Config,
}

struct Paths {
    project: PathBuf,
    skills: PathBuf,
    manifest: PathBuf,
    state: PathBuf,
    settings: PathBuf,
}

impl Paths {
    fn of(project: &Path) -> Self {
        let claude = project.join(".claude");
        Self {
            project: project.to_path_buf(),
            skills: claude.join("skills"),
            manifest: project.join("spm.json"),
            state: claude.join(".spm-state.json"),
            settings: claude.join("settings.json"),
        }
    }
}

struct Loaded {
    manifest: Manifest,
    state: State,
}

fn load(p: &Paths) -> Result<Loaded> {
    Ok(Loaded {
        manifest: store::read_manifest(&p.manifest)?,
        state: store::read_state(&p.state)?,
    })
}

fn find_repo<'a>(repos: &'a [String], spec: &str) -> Option<&'a String> {
    let key = repo_key(spec);
    repos.iter().find(|r| repo_key(r) == key)
}

/// Add `spec` to the pool unless an equivalent one is already there.
fn with_repo(repos: &[String], spec: &str) -> Vec<String> {
    let mut out = repos.to_vec();
    if find_repo(repos, spec).is_none() {
        out.push(spec.to_string());
    }
    out
}

fn is_market(entry: Option<&Value>) -> bool {
    entry.is_some_and(Value::is_object)
}

fn check_names(names: &[String]) -> Result<()> {
    names.iter().try_for_each(|n| check_name(n))
}

fn hash_if_present(dir: &Path) -> Result<Option<String>> {
    Ok(dir.exists().then(|| store::hash_dir(dir)).transpose()?)
}

fn not_found(name: &str, searched: &str, pool: &Pool) -> SkillReport {
    let similar = pool
        .keys()
        .filter(|a| a.contains(name) || name.contains(a.as_str()))
        .take(3)
        .cloned()
        .collect();
    SkillReport::new(
        name,
        Outcome::NotFound {
            searched: searched.to_string(),
            similar,
        },
    )
}

/// The note for a skill that several repos of the pool provide: the first one is used.
fn clash(candidates: Option<&Vec<Candidate>>, used: &Candidate) -> Option<Clash> {
    let others = candidates?.get(1..).filter(|o| !o.is_empty())?;
    Some(Clash {
        used: used.repo.clone(),
        others: others.iter().map(|c| c.repo.clone()).collect(),
    })
}

/// The skill and where it was found, for a market repo: the one named `want`, or the only one.
fn market_entry(pool: &Pool, want: &str, repo: &str) -> Result<(String, Candidate)> {
    let found = pool
        .get_key_value(want)
        .or_else(|| (pool.len() == 1).then(|| pool.iter().next()).flatten());
    let (name, candidates) = found.ok_or_else(|| Error::NotInRepo {
        skill: want.to_string(),
        repo: repo.to_string(),
    })?;
    Ok((name.clone(), candidates[0].clone()))
}

fn build_review(
    name: &str,
    found: &Candidate,
    market: &str,
    from: Option<String>,
    global: bool,
) -> Result<Review> {
    check_name(name)?;
    let report = review::inspect_skill(&found.src)?;
    if !report.symlinks.is_empty() {
        return Err(Error::Symlinks {
            skill: name.to_string(),
            files: report.symlinks,
        });
    }
    Ok(Review {
        name: name.to_string(),
        repo: found.repo.clone(),
        sha: found.sha.clone(),
        hash: store::hash_dir(&found.src)?,
        market: market.to_string(),
        from,
        global,
        report,
        src: found.src.clone(),
    })
}

impl Spm {
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    fn save(&self, p: &Paths, loaded: &Loaded) -> Result<()> {
        store::write_manifest(&p.manifest, &loaded.manifest)?;
        store::write_state(&p.state, &loaded.state)?;
        if loaded.manifest.isolate() {
            store::sync_overrides(&p.settings, &self.config.global_dir, &p.skills)?;
        }
        if loaded.manifest.stop_inheritance() {
            self.sync_inherited(p)?;
        }
        Ok(())
    }

    fn sync_inherited(&self, p: &Paths) -> Result<()> {
        store::sync_inherited(&self.config, &p.settings, &p.project, &p.skills)
    }

    fn enable_project_copy(&self, p: &Paths, name: &str) -> Result<()> {
        store::restore_inherited(&self.config, &p.settings, &p.project, Some(name))
    }

    /// The repo a skill is pinned to in the manifest; the override wins over pins.
    fn pinned_repo(&self, m: &Manifest, name: &str) -> Option<String> {
        if self.config.repo_override.is_some() {
            return None;
        }
        m.skills.get(name).and_then(entry_spec)
    }

    /// Repos to fetch for `names`: those the skills are pinned to, or the whole pool when any is
    /// unpinned. Market entries carry their own repo, so they need no pool.
    fn repos_for(&self, m: &Manifest, names: &[String]) -> Result<Vec<String>> {
        if self.config.repo_override.is_some() {
            return repo_specs(&self.config, &m.repos);
        }
        let mut pins: Vec<String> = Vec::new();
        for n in names {
            let pin = match m.skills.get(n) {
                Some(e @ Value::Object(_)) => entry_spec(e),
                Some(Value::String(s)) => find_repo(&m.repos, s).cloned(),
                _ => None,
            };
            match pin {
                Some(p) if !pins.contains(&p) => pins.push(p),
                Some(_) => {}
                None => return repo_specs(&self.config, &m.repos),
            }
        }
        Ok(pins)
    }

    pub fn snapshot(&self, project: &Path) -> Snapshot {
        let p = Paths::of(project);
        let manifest = std::fs::read_to_string(&p.manifest)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        let mut installed: Vec<String> = std::fs::read_dir(&p.skills)
            .map(|rd| {
                rd.filter_map(std::result::Result::ok)
                    .filter(|e| e.path().is_dir())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        installed.sort();
        let global_dir = &self.config.global_dir;
        let globals = store::list_globals(&p.settings, global_dir, &p.skills);
        let shadowed = store::shadowed_globals(global_dir, &p.skills);
        let inherited = store::list_inherited(&self.config, &p.settings, project, &p.skills);
        let hints = installed
            .iter()
            .filter_map(|name| {
                let text = std::fs::read_to_string(p.skills.join(name).join("SKILL.md")).ok()?;
                let hint = parse_skill(&text).argument_hint;
                (!hint.is_empty()).then(|| (name.clone(), hint))
            })
            .collect();
        Snapshot {
            manifest,
            installed,
            globals,
            shadowed,
            inherited,
            hints,
        }
    }

    /// Turn skills on or off for the project through `skillOverrides`.
    pub fn set_enabled(&self, project: &Path, names: &[String], enabled: bool) -> Result<()> {
        let p = Paths::of(project);
        for name in names {
            store::set_override(&p.settings, name, !enabled)?;
        }
        if store::read_manifest(&p.manifest)?.stop_inheritance() {
            self.sync_inherited(&p)?;
        }
        Ok(())
    }

    /// Whether skills of parent folders are kept out of the project.
    pub fn set_stop_inheritance(&self, project: &Path, stop: bool) -> Result<()> {
        let p = Paths::of(project);
        let mut loaded = load(&p)?;
        loaded.manifest.set_stop_inheritance(stop);
        self.save(&p, &loaded)?;
        if !stop {
            store::restore_inherited(&self.config, &p.settings, &p.project, None)?;
        }
        Ok(())
    }

    /// Drop the project copy of a skill and enable the global one.
    pub fn use_global(&self, project: &Path, skill: &str) -> Result<Report> {
        let report = self.uninstall(project, &[skill.to_string()])?;
        if !report.has_failures() {
            store::set_override(&Paths::of(project).settings, skill, false)?;
        }
        Ok(report)
    }

    /// Create `spm.json` and `.claude/skills`, optionally seeding the pool with `repo`. Re-running
    /// it on an existing manifest switches isolation.
    pub fn init(&self, project: &Path, repo: Option<&str>, isolate: bool) -> Result<()> {
        let p = Paths::of(project);
        std::fs::create_dir_all(&p.skills)?;
        let mut loaded = load(&p)?;
        if let Some(r) = repo {
            loaded.manifest.repos = with_repo(&loaded.manifest.repos, r);
        }
        loaded.manifest.set_isolate(isolate);
        self.save(&p, &loaded)?;
        if !isolate {
            store::remove_overrides(&p.settings, &self.config.global_dir)?;
        }
        Ok(())
    }

    /// Add `names` to `spm.json` and copy them into `.claude/skills` from the first repo of the
    /// pool that has them. With no names, recreate `.claude/skills` from `spm.json`.
    pub fn install(
        &self,
        project: &Path,
        names: &[String],
        options: &InstallOptions,
    ) -> Result<Report> {
        check_names(names)?;
        let p = Paths::of(project);
        let mut loaded = load(&p)?;
        let targets: Vec<String> = if names.is_empty() {
            loaded.manifest.skills.keys().cloned().collect()
        } else {
            names.to_vec()
        };
        let mut report = Report::default();
        if targets.is_empty() {
            return Ok(report);
        }
        let overridden = self.config.repo_override.is_some();
        // A project made only of market installs has no pool, and does not need one to reinstall.
        let specs = if !names.is_empty() || options.from.is_some() || overridden {
            repo_specs(&self.config, &loaded.manifest.repos)?
        } else {
            loaded.manifest.repos.clone()
        };
        let source = match &options.from {
            Some(from) => Some(
                find_repo(&specs, from)
                    .cloned()
                    .ok_or_else(|| Error::NotInPool(from.clone()))?,
            ),
            None => None,
        };
        let fetch = match &source {
            Some(s) => vec![s.clone()],
            None if names.is_empty() => self.repos_for(&loaded.manifest, &targets)?,
            None => specs.clone(),
        };
        let pool = load_pool(&self.config, &fetch)?;
        std::fs::create_dir_all(&p.skills)?;

        for name in &targets {
            let candidates = pool.get(name);
            // Reinstalling from spm.json keeps the repo each skill came from.
            let wanted = source.clone().or_else(|| {
                names
                    .is_empty()
                    .then(|| self.pinned_repo(&loaded.manifest, name))
                    .flatten()
            });
            let Some(found) = pick_candidate(candidates, wanted.as_deref()) else {
                let searched = wanted.unwrap_or_else(|| specs.join(", "));
                report.skills.push(not_found(name, &searched, &pool));
                continue;
            };
            let current = loaded.manifest.skills.get(name).cloned();
            if overridden {
                loaded
                    .manifest
                    .skills
                    .insert(name.clone(), current.unwrap_or(Value::Null));
            } else if !names.is_empty() || !is_market(current.as_ref()) {
                loaded
                    .manifest
                    .skills
                    .insert(name.clone(), Value::String(found.repo.clone()));
            }
            let dest = p.skills.join(name);
            let outcome = if dest.exists() && !options.force {
                if !loaded.state.contains_key(name) {
                    let hash = store::hash_dir(&dest)?;
                    loaded
                        .state
                        .insert(name.clone(), store::state_entry(&hash, &found.sha));
                }
                Outcome::AlreadyInstalled
            } else {
                store::copy_skill(&found.src, &dest)?;
                let hash = store::hash_dir(&dest)?;
                loaded
                    .state
                    .insert(name.clone(), store::state_entry(&hash, &found.sha));
                self.enable_project_copy(&p, name)?;
                Outcome::Installed { global: false }
            };
            report.skills.push(SkillReport {
                clash: wanted.is_none().then(|| clash(candidates, found)).flatten(),
                ..SkillReport::new(name, outcome)
            });
        }
        self.save(&p, &loaded)?;
        Ok(report)
    }

    /// Copy `names` from the pool into the global skills folder. Nothing is recorded; the project
    /// manifest is only read, for its pool.
    pub fn install_global(
        &self,
        project: &Path,
        names: &[String],
        options: &InstallOptions,
    ) -> Result<Report> {
        check_names(names)?;
        let loaded = load(&Paths::of(project))?;
        let specs = repo_specs(&self.config, &loaded.manifest.repos)?;
        let source = match &options.from {
            Some(from) => Some(
                find_repo(&specs, from)
                    .cloned()
                    .ok_or_else(|| Error::NotInPool(from.clone()))?,
            ),
            None => None,
        };
        let fetch = source.clone().map_or_else(|| specs.clone(), |s| vec![s]);
        let pool = load_pool(&self.config, &fetch)?;
        let dir = &self.config.global_dir;
        std::fs::create_dir_all(dir)?;
        let mut report = Report::default();
        for name in names {
            let candidates = pool.get(name);
            let Some(found) = pick_candidate(candidates, source.as_deref()) else {
                let searched = source.clone().unwrap_or_else(|| specs.join(", "));
                report.skills.push(not_found(name, &searched, &pool));
                continue;
            };
            let dest = dir.join(name);
            let outcome = if dest.exists() && !options.force {
                Outcome::AlreadyInstalled
            } else {
                store::copy_skill(&found.src, &dest)?;
                Outcome::Installed { global: true }
            };
            report.skills.push(SkillReport {
                clash: source.is_none().then(|| clash(candidates, found)).flatten(),
                ..SkillReport::new(name, outcome)
            });
        }
        Ok(report)
    }

    /// Search the skill markets by keyword.
    pub fn search_market(&self, term: &str) -> Result<Vec<Hit>> {
        let term = term.trim();
        if term.is_empty() {
            return Ok(Vec::new());
        }
        market::search(&self.config, term)
    }

    /// First phase of `install <market>:<id>`: resolve it on the market, fetch the repo at its
    /// current commit and inspect the skill. `force` replaces an installed copy.
    pub fn prepare_install(
        &self,
        project: &Path,
        market: &str,
        id: &str,
        global: bool,
        force: bool,
    ) -> Result<Prepared> {
        if market != market::SKILLSMP {
            return Err(Error::UnknownMarket(market.to_string()));
        }
        let hit = market::resolve(&self.config, id)?;
        self.prepare_install_hit(project, &hit, global, force)
    }

    /// [`Spm::prepare_install`] for a search result.
    pub fn prepare_install_hit(
        &self,
        project: &Path,
        hit: &Hit,
        global: bool,
        force: bool,
    ) -> Result<Prepared> {
        let pool = load_pool(&self.config, std::slice::from_ref(&hit.repo))?;
        let (name, found) = market_entry(&pool, &hit.name, &hit.repo)?;
        let skills_dir = if global {
            self.config.global_dir.clone()
        } else {
            Paths::of(project).skills
        };
        if skills_dir.join(&name).exists() && !force {
            return Ok(Prepared::Done(SkillReport::new(
                name,
                Outcome::AlreadyInstalled,
            )));
        }
        let review = build_review(&name, &found, market::SKILLSMP, None, global)?;
        Ok(Prepared::Review(Box::new(review)))
    }

    /// First phase of `update --latest` for one market skill: fetch the newest commit of its repo.
    /// When the content is unchanged only the recorded commit moves and nothing is asked. Without
    /// a newer commit, local edits are kept.
    pub fn prepare_update_latest(&self, project: &Path, skill: &str) -> Result<Prepared> {
        check_name(skill)?;
        let p = Paths::of(project);
        let mut loaded = load(&p)?;
        let (repo, pinned, market) = match loaded.manifest.skills.get(skill) {
            Some(Value::Object(o)) => {
                let text = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
                (
                    text("repo"),
                    text("ref"),
                    text("market").unwrap_or_else(|| market::SKILLSMP.to_string()),
                )
            }
            Some(_) => return Err(Error::NotFromMarket(skill.to_string())),
            None => return Err(Error::NotInstalled(skill.to_string())),
        };
        let repo = repo.ok_or_else(|| Error::NoRepoRecorded(skill.to_string()))?;
        let pool = load_pool(&self.config, std::slice::from_ref(&repo))?;
        let Some(found) = pick_candidate(pool.get(skill), Some(&repo)) else {
            return Err(Error::Gone {
                skill: skill.to_string(),
                repo,
            });
        };
        let dest = p.skills.join(skill);
        let repo_hash = store::hash_dir(&found.src)?;
        let local_hash = hash_if_present(&dest)?;
        let moved = pinned.as_deref() != Some(found.sha.as_str());
        let done = |outcome| Ok(Prepared::Done(SkillReport::new(skill, outcome)));
        let outcome = if local_hash.as_deref() == Some(repo_hash.as_str()) {
            Outcome::UpToDate
        } else if !moved {
            if local_hash.is_some() {
                return done(Outcome::EditsKept);
            }
            store::copy_skill(&found.src, &dest)?;
            self.enable_project_copy(&p, skill)?;
            Outcome::Installed { global: false }
        } else {
            let review = build_review(skill, found, &market, pinned, false)?;
            return Ok(Prepared::Review(Box::new(review)));
        };
        if moved && let Some(Value::Object(o)) = loaded.manifest.skills.get_mut(skill) {
            o.insert("ref".into(), Value::String(found.sha.clone()));
        }
        loaded.state.insert(
            skill.to_string(),
            store::state_entry(&repo_hash, &found.sha),
        );
        self.save(&p, &loaded)?;
        done(outcome)
    }

    /// Second phase: copy a reviewed skill. A global install records nothing; a project install
    /// pins the manifest entry to the reviewed commit.
    pub fn confirm(&self, project: &Path, review: Review) -> Result<SkillReport> {
        let name = &review.name;
        check_name(name)?;
        // The clone is shared; make sure what is copied is what was shown.
        if store::hash_dir(&review.src)? != review.hash {
            return Err(Error::ChangedSinceReview(name.clone()));
        }
        if review.global {
            let dir = &self.config.global_dir;
            std::fs::create_dir_all(dir)?;
            store::copy_skill(&review.src, &dir.join(name))?;
            return Ok(SkillReport::new(name, Outcome::Installed { global: true }));
        }
        let p = Paths::of(project);
        let mut loaded = load(&p)?;
        let dest = p.skills.join(name);
        let edited = review.from.is_some()
            && dest.exists()
            && Some(store::hash_dir(&dest)?) != store::state_hash(&loaded.state, name);
        std::fs::create_dir_all(&p.skills)?;
        store::copy_skill(&review.src, &dest)?;
        if review.from.is_none() {
            self.enable_project_copy(&p, name)?;
        }
        match loaded.manifest.skills.get_mut(name) {
            Some(Value::Object(o)) if review.from.is_some() => {
                o.insert("ref".into(), Value::String(review.sha.clone()));
            }
            _ => {
                loaded.manifest.skills.insert(
                    name.clone(),
                    serde_json::json!({ "repo": review.repo, "ref": review.sha, "market": review.market }),
                );
            }
        }
        loaded
            .state
            .insert(name.clone(), store::state_entry(&review.hash, &review.sha));
        self.save(&p, &loaded)?;
        let outcome = if review.from.is_some() {
            Outcome::Updated {
                edits_overwritten: edited,
            }
        } else {
            Outcome::Installed { global: false }
        };
        Ok(SkillReport::new(name, outcome))
    }

    /// Market skills whose repo has moved past the pinned commit. A repo that cannot be reached is
    /// logged and skipped.
    pub fn outdated(&self, project: &Path) -> Result<Vec<String>> {
        let loaded = load(&Paths::of(project))?;
        let mut heads: BTreeMap<&str, Option<String>> = BTreeMap::new();
        let mut out = Vec::new();
        for (name, entry) in &loaded.manifest.skills {
            let Value::Object(o) = entry else { continue };
            let (Some(repo), Some(pinned)) = (
                o.get("repo").and_then(Value::as_str),
                o.get("ref").and_then(Value::as_str),
            ) else {
                continue;
            };
            let head = heads.entry(repo).or_insert_with(|| {
                repo::remote_head(&self.config, repo)
                    .inspect_err(|e| tracing::warn!("update check for {repo} failed: {e}"))
                    .ok()
                    .flatten()
            });
            if head
                .as_deref()
                .is_some_and(|h| !h.eq_ignore_ascii_case(pinned))
            {
                out.push(name.clone());
            }
        }
        Ok(out)
    }

    /// Every skill in the repo pool with its full description, by name.
    pub fn list_available(&self, project: &Path) -> Result<Vec<AvailableSkill>> {
        let loaded = load(&Paths::of(project))?;
        let specs = repo_specs(&self.config, &loaded.manifest.repos)?;
        let pool = load_pool(&self.config, &specs)?;
        let mut names: Vec<&String> = pool.keys().collect();
        names.sort_by(|a, b| store::locale_cmp(a, b));
        Ok(names
            .into_iter()
            .flat_map(|name| pool[name].iter().map(move |c| (name, c)))
            .map(|(name, c): (&String, &Candidate)| AvailableSkill {
                name: name.clone(),
                description: std::fs::read_to_string(c.src.join("SKILL.md"))
                    .map(|t| parse_skill(&t).description)
                    .unwrap_or_default(),
                repo: c.repo.clone(),
            })
            .collect())
    }

    /// The project's skills, each marked as unchanged, edited or not installed by spm.
    pub fn list(&self, project: &Path) -> Result<Vec<InstalledSkill>> {
        let p = Paths::of(project);
        let state = store::read_state(&p.state)?;
        store::list_skills(&p.skills)
            .into_iter()
            .map(|name| {
                let tracking = if !state.contains_key(&name) {
                    Tracking::Untracked
                } else if store::state_hash(&state, &name)
                    != Some(store::hash_dir(&p.skills.join(&name))?)
                {
                    Tracking::Modified
                } else {
                    Tracking::Unchanged
                };
                Ok(InstalledSkill { name, tracking })
            })
            .collect()
    }

    /// Remove skills from the project.
    pub fn uninstall(&self, project: &Path, names: &[String]) -> Result<Report> {
        check_names(names)?;
        let p = Paths::of(project);
        let mut loaded = load(&p)?;
        let mut report = Report::default();
        for name in names {
            let dest = p.skills.join(name);
            let outcome = if !dest.exists() && !loaded.manifest.skills.contains_key(name) {
                Outcome::NotInstalled
            } else {
                if dest.exists() {
                    std::fs::remove_dir_all(&dest)?;
                }
                loaded.manifest.skills.remove(name);
                loaded.state.remove(name);
                Outcome::Removed
            };
            report.skills.push(SkillReport::new(name, outcome));
        }
        if report.skills.iter().any(|s| s.outcome == Outcome::Removed) {
            self.save(&p, &loaded)?;
        }
        Ok(report)
    }

    /// Re-copy installed skills from their repo: those in `names`, or all of them. Market entries
    /// stay on their pinned commit.
    pub fn update(&self, project: &Path, names: &[String]) -> Result<Report> {
        check_names(names)?;
        let p = Paths::of(project);
        let mut loaded = load(&p)?;
        let targets: Vec<String> = if names.is_empty() {
            loaded.manifest.skills.keys().cloned().collect()
        } else {
            names.to_vec()
        };
        let installed: Vec<String> = targets
            .iter()
            .filter(|n| loaded.manifest.skills.contains_key(*n))
            .cloned()
            .collect();
        let pool = if installed.is_empty() {
            Pool::new()
        } else {
            load_pool(&self.config, &self.repos_for(&loaded.manifest, &installed)?)?
        };
        let mut report = Report::default();
        for name in &targets {
            if !loaded.manifest.skills.contains_key(name) {
                report
                    .skills
                    .push(SkillReport::new(name, Outcome::NotInstalled));
                continue;
            }
            let dest = p.skills.join(name);
            let wanted = self.pinned_repo(&loaded.manifest, name);
            let Some(found) = pick_candidate(pool.get(name), wanted.as_deref()) else {
                report
                    .skills
                    .push(SkillReport::new(name, Outcome::Gone { repo: wanted }));
                continue;
            };
            let market = is_market(loaded.manifest.skills.get(name));
            if self.config.repo_override.is_none() && !market {
                loaded
                    .manifest
                    .skills
                    .insert(name.clone(), Value::String(found.repo.clone()));
            }
            let repo_hash = store::hash_dir(&found.src)?;
            let local_hash = hash_if_present(&dest)?;
            let outcome = if local_hash.as_deref() == Some(repo_hash.as_str()) {
                Outcome::UpToDate
            } else {
                let edited =
                    local_hash.is_some() && local_hash != store::state_hash(&loaded.state, name);
                store::copy_skill(&found.src, &dest)?;
                Outcome::Updated {
                    edits_overwritten: edited,
                }
            };
            loaded
                .state
                .insert(name.clone(), store::state_entry(&repo_hash, &found.sha));
            report.skills.push(SkillReport::new(name, outcome));
        }
        if !installed.is_empty() {
            self.save(&p, &loaded)?;
        }
        Ok(report)
    }

    pub fn repo_add(&self, project: &Path, spec: &str) -> Result<RepoAdded> {
        let p = Paths::of(project);
        let mut loaded = load(&p)?;
        if find_repo(&loaded.manifest.repos, spec).is_some() {
            return Ok(RepoAdded::AlreadyInPool);
        }
        let skills = load_pool(&self.config, &[spec.to_string()])?.len();
        loaded.manifest.repos = with_repo(&loaded.manifest.repos, spec);
        self.save(&p, &loaded)?;
        Ok(RepoAdded::Added { skills })
    }

    /// Remove a repo from the pool and return its spec as recorded. With `force`, skills that came
    /// from it are left unpinned instead of blocking the removal.
    pub fn repo_rm(&self, project: &Path, spec: &str, force: bool) -> Result<String> {
        let p = Paths::of(project);
        let mut loaded = load(&p)?;
        let existing = find_repo(&loaded.manifest.repos, spec)
            .cloned()
            .ok_or_else(|| Error::NotInPool(spec.to_string()))?;
        let users: Vec<String> = loaded
            .manifest
            .skills
            .iter()
            .filter(|(_, v)| v.as_str() == Some(existing.as_str()))
            .map(|(k, _)| k.clone())
            .collect();
        if !users.is_empty() && !force {
            return Err(Error::RepoInUse {
                repo: existing,
                skills: users,
            });
        }
        for name in users {
            loaded.manifest.skills.insert(name, Value::Null);
        }
        loaded.manifest.repos.retain(|r| *r != existing);
        self.save(&p, &loaded)?;
        Ok(existing)
    }

    /// Context cost, usage over the last `days` days and overlaps of the skills Claude sees here.
    pub fn doctor(&self, project: &Path, days: u32) -> Result<DoctorReport> {
        doctor::report(&self.config, project, days)
    }

    /// Remove what a doctor report flagged, or any other of its skills: project ones are
    /// uninstalled, global ones turned off for the project.
    pub fn prune(&self, project: &Path, skills: &[DoctorSkill]) -> Result<Report> {
        let (globals, local): (Vec<&DoctorSkill>, Vec<&DoctorSkill>) =
            skills.iter().partition(|s| s.source == "global");
        let names: Vec<String> = local.iter().map(|s| s.name.clone()).collect();
        let mut report = if names.is_empty() {
            Report::default()
        } else {
            self.uninstall(project, &names)?
        };
        for skill in globals {
            self.set_enabled(project, &skill.names, false)?;
            report
                .skills
                .push(SkillReport::new(&skill.name, Outcome::TurnedOff));
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests;
