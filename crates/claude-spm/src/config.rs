use std::ffi::OsString;
use std::path::PathBuf;

/// Where spm keeps things and how it reaches the outside. Nothing else is read from the
/// environment.
#[derive(Debug, Clone)]
pub struct Config {
    /// Where repos are cloned.
    pub cache_dir: PathBuf,
    /// The global skills folder.
    pub global_dir: PathBuf,
    /// Claude Code's folder, whose `projects` holds the transcripts.
    pub claude_dir: PathBuf,
    /// A single repo that replaces every project's pool and pins.
    pub repo_override: Option<String>,
    /// `PATH` for `git`; `None` inherits the process's.
    pub path: Option<OsString>,
    /// Raises the SkillsMP quota.
    pub skillsmp_api_key: Option<String>,
    /// Sent with market requests.
    pub user_agent: String,
}

impl Config {
    /// The configuration of the Node CLI: `SPM_CACHE_DIR`, `SPM_GLOBAL_DIR`, `SPM_CLAUDE_DIR`,
    /// `SPM_REPO` and `SKILLSMP_API_KEY`, with defaults under the home folder.
    pub fn from_env() -> Self {
        let dir = |var: &str| std::env::var_os(var).map(PathBuf::from);
        let text = |var: &str| std::env::var(var).ok().filter(|v| !v.is_empty());
        let home = dirs::home_dir();
        let claude = home.as_ref().map(|h| h.join(".claude"));
        Self {
            cache_dir: dir("SPM_CACHE_DIR")
                .or_else(|| home.as_ref().map(|h| h.join(".cache").join("spm")))
                .unwrap_or_else(|| PathBuf::from(".spm-cache")),
            global_dir: dir("SPM_GLOBAL_DIR")
                .or_else(|| claude.as_ref().map(|c| c.join("skills")))
                .unwrap_or_default(),
            claude_dir: dir("SPM_CLAUDE_DIR").or(claude).unwrap_or_default(),
            repo_override: text("SPM_REPO"),
            path: None,
            skillsmp_api_key: text("SKILLSMP_API_KEY"),
            user_agent: concat!("claude-spm/", env!("CARGO_PKG_VERSION")).to_string(),
        }
    }
}
