# claude-spm

The library behind [spm](https://github.com/EvilPrime98/claude-spm), a skill package manager for Claude Code: install skills from git repos into a project's `.claude/skills`. It reads and writes the same files as the Node CLI (`spm.json`, `.claude/.spm-state.json`, `skillOverrides`, the `~/.cache/spm` clones), so a project works with either.

```rust,no_run
use std::path::Path;
use claude_spm::{Config, InstallOptions, Spm};

fn main() -> claude_spm::Result<()> {
    let spm = Spm::new(Config::from_env());
    let project = Path::new(".");
    spm.init(project, Some("owner/repo"), true)?;
    let report = spm.install(project, &["graphify".into()], &InstallOptions::default())?;
    println!("{report}");
    Ok(())
}
```

- Every call blocks (filesystem, `git`, HTTP). Async callers run it on a blocking pool.
- `git` must be available; `Config::path` sets the `PATH` it is looked up in.
- Operations over several skills return a `Report` with one outcome per skill. An `Err` means the operation failed as a whole.
- Market installs are two-phase: `prepare_install` returns a `Review` to show the user, and `confirm` copies it.

Minimum Rust version: 1.88. Licence: MIT.
