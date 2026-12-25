use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{GlobalSkill, InheritedSkill};

/// `spm.json` as a project declares it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpmManifest {
    pub repos: Vec<String>,
    pub skills: BTreeMap<String, serde_json::Value>,
    /// Whether global skills are hidden in this project. A missing key counts as off.
    pub isolate: bool,
    #[serde(rename = "stopInheritance")]
    pub stop_inheritance: bool,
}

impl SpmManifest {
    /// Where a declared skill comes from, for display.
    pub fn source_of(&self, skill: &str) -> Option<String> {
        match self.skills.get(skill)? {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Object(o) => o
                .get("source")
                .or_else(|| o.get("repo"))
                .and_then(|v| v.as_str())
                .map(str::to_string),
            _ => None,
        }
    }
}

/// What is on disk for a project.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// `None` when the project has no `spm.json`.
    pub manifest: Option<SpmManifest>,
    /// Folder names under `.claude/skills`.
    pub installed: Vec<String>,
    pub globals: Vec<GlobalSkill>,
    pub shadowed: BTreeSet<String>,
    pub inherited: Vec<InheritedSkill>,
    pub hints: BTreeMap<String, String>,
}

/// How [`Spm::install`](crate::Spm::install) chooses and overwrites.
#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    /// Overwrite a skill that already exists.
    pub force: bool,
    /// Take the skills from this repo of the pool only.
    pub from: Option<String>,
}

/// What happened to one skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Installed {
        global: bool,
    },
    AlreadyInstalled,
    Updated {
        edits_overwritten: bool,
    },
    UpToDate,
    /// A market skill already at the newest commit, whose local edits were left alone.
    EditsKept,
    Removed,
    /// A global skill turned off for the project.
    TurnedOff,
    NotInstalled,
    NotFound {
        searched: String,
        similar: Vec<String>,
    },
    Gone {
        repo: Option<String>,
    },
}

impl Outcome {
    pub fn is_failure(&self) -> bool {
        matches!(
            self,
            Self::NotInstalled | Self::NotFound { .. } | Self::Gone { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillReport {
    pub name: String,
    pub outcome: Outcome,
    /// Set when several repos of the pool provide the skill and the first one was used.
    pub clash: Option<Clash>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clash {
    pub used: String,
    pub others: Vec<String>,
}

impl SkillReport {
    pub(crate) fn new(name: impl Into<String>, outcome: Outcome) -> Self {
        Self {
            name: name.into(),
            outcome,
            clash: None,
        }
    }
}

impl fmt::Display for SkillReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = &self.name;
        if let Some(c) = &self.clash {
            writeln!(
                f,
                "! {n}: also in {}; using {}",
                c.others.join(", "),
                c.used
            )?;
        }
        match &self.outcome {
            Outcome::Installed { global: false } => write!(f, "✓ {n}"),
            Outcome::Installed { global: true } => write!(f, "✓ {n} (global)"),
            Outcome::AlreadyInstalled => write!(f, "• {n}: already installed"),
            Outcome::Updated { edits_overwritten } => {
                let note = if *edits_overwritten {
                    " (local edits overwritten)"
                } else {
                    ""
                };
                write!(f, "✓ {n}: updated{note}")
            }
            Outcome::UpToDate => write!(f, "• {n}: up to date"),
            Outcome::EditsKept => {
                write!(f, "• {n}: already at the latest commit, local edits kept")
            }
            Outcome::Removed => write!(f, "✓ removed {n}"),
            Outcome::TurnedOff => write!(f, "✓ turned off {n}"),
            Outcome::NotInstalled => write!(f, "✗ {n}: not installed"),
            Outcome::NotFound { searched, similar } => {
                write!(f, "✗ {n}: not found in {searched}")?;
                if !similar.is_empty() {
                    write!(f, "\n  did you mean: {}?", similar.join(", "))?;
                }
                Ok(())
            }
            Outcome::Gone { repo: Some(r) } => write!(f, "✗ {n}: no longer in the repo ({r})"),
            Outcome::Gone { repo: None } => write!(f, "✗ {n}: no longer in the repo pool"),
        }
    }
}

/// The result of an operation over several skills. Skills that succeeded stay done when others
/// fail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub skills: Vec<SkillReport>,
}

impl Report {
    pub fn has_failures(&self) -> bool {
        self.skills.iter().any(|s| s.outcome.is_failure())
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, s) in self.skills.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            s.fmt(f)?;
        }
        Ok(())
    }
}

/// A skill in the repo pool, as `spm available` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableSkill {
    pub name: String,
    /// Empty when the pool has no usable description.
    pub description: String,
    pub repo: String,
}

/// Whether an installed skill still matches what spm copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tracking {
    Unchanged,
    Modified,
    Untracked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledSkill {
    pub name: String,
    pub tracking: Tracking,
}

/// What adding a repo to the pool did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoAdded {
    AlreadyInPool,
    Added { skills: usize },
}

/// One skill of the context-cost report.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DoctorSkill {
    pub name: String,
    /// `spm` (declared in `spm.json`), `project` (hand-written) or `global`.
    pub source: String,
    /// The folder name and the front matter name, which `skillOverrides` may use.
    pub names: Vec<String>,
    pub description_tokens: u32,
    pub body_tokens: u32,
    /// Invocations in the transcripts window.
    pub uses: u32,
    /// Why it is worth removing: `unused`, `overlaps <skill> (<pct>%)`.
    pub reasons: Vec<String>,
    pub flagged: bool,
}

/// Two skills whose descriptions say much the same.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DoctorOverlap {
    pub a: String,
    pub b: String,
    pub score: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DoctorReport {
    /// Ranked by cost, highest first.
    pub skills: Vec<DoctorSkill>,
    pub overlaps: Vec<DoctorOverlap>,
    /// Days of transcripts the usage counts cover.
    pub days: u32,
    /// Transcripts read; without any, nothing is flagged as unused.
    pub transcripts: u32,
    pub advice: Vec<String>,
}

impl DoctorReport {
    /// Tokens Claude pays up front for every session: all descriptions.
    pub fn description_tokens(&self) -> u32 {
        self.skills.iter().map(|s| s.description_tokens).sum()
    }

    /// Tokens paid on top when skills trigger: all bodies.
    pub fn body_tokens(&self) -> u32 {
        self.skills.iter().map(|s| s.body_tokens).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_parses_partial_files() {
        let m: SpmManifest = serde_json::from_str(
            r#"{"repos":["a/b"],"skills":{"x":"https://github.com/a/b","y":{"source":"m:y"}},"isolate":false}"#,
        )
        .unwrap();
        assert_eq!(m.repos, vec!["a/b"]);
        assert_eq!(m.source_of("x").as_deref(), Some("https://github.com/a/b"));
        assert_eq!(m.source_of("y").as_deref(), Some("m:y"));
        let empty: SpmManifest = serde_json::from_str("{}").unwrap();
        assert!(empty.skills.is_empty());
    }

    #[test]
    fn doctor_report_sums_description_tokens() {
        let r: DoctorReport = serde_json::from_str(
            r#"{"days":60,"skills":[{"name":"a","descriptionTokens":10,"bodyTokens":5},{"name":"b","descriptionTokens":7}]}"#,
        )
        .unwrap();
        assert_eq!(r.description_tokens(), 17);
    }
}
