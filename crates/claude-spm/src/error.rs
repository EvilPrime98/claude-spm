use std::path::PathBuf;

/// Why an operation failed as a whole. Per-skill failures are in a [`Report`](crate::Report).
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("✗ {0}: not a valid skill name")]
    InvalidName(String),
    #[error("invalid subdirectory \"{0}\": \"..\" is not allowed")]
    InvalidSubdir(String),
    #[error("no skills repo configured: add one to the repo pool first")]
    NoRepo,
    #[error("git is required but was not found in PATH")]
    GitMissing,
    #[error("could not run git: {0}")]
    GitSpawn(std::io::Error),
    #[error("git {command} failed: {message}")]
    Git { command: String, message: String },
    #[error("path \"{path}\" not found in {url}")]
    PathNotFound { path: String, url: String },
    #[error("could not parse {}: {source}", file.display())]
    Parse {
        file: PathBuf,
        source: serde_json::Error,
    },
    #[error("could not read {}: {source}", file.display())]
    Read {
        file: PathBuf,
        source: std::io::Error,
    },
    #[error("could not write {}: {source}", file.display())]
    Write {
        file: PathBuf,
        source: std::io::Error,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The market refused, failed or had no single match.
    #[error("skillsmp: {0}")]
    Market(String),
    #[error("unknown market \"{0}\" (available: skillsmp)")]
    UnknownMarket(String),
    #[error("{skill} not found in {repo}")]
    NotInRepo { skill: String, repo: String },
    #[error("✗ {0}: not installed")]
    NotInstalled(String),
    #[error("✗ {0}: not installed from a market")]
    NotFromMarket(String),
    #[error("✗ {0}: no repo recorded in spm.json")]
    NoRepoRecorded(String),
    #[error("✗ {skill}: no longer in the repo ({repo})")]
    Gone { skill: String, repo: String },
    #[error("✗ {skill}: contains symlinks ({}), not installing", files.join(", "))]
    Symlinks { skill: String, files: Vec<String> },
    #[error("✗ {0}: changed since it was reviewed, not installing")]
    ChangedSinceReview(String),
    #[error("{0} is not in the repo pool")]
    NotInPool(String),
    #[error("{repo} is used by {}", skills.join(", "))]
    RepoInUse { repo: String, skills: Vec<String> },
    #[error("fetch thread panicked")]
    FetchPanicked,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
