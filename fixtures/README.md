# Shared fixtures

Cases that both implementations run: the Node CLI in `test/fixtures.test.js`, the crate in `crates/claude-spm/src/fixtures.rs`. A behaviour both must share gets its case here.

A `tree` maps paths, relative to an empty folder, to file contents. In it, `global` is the global skills folder and `claude` is Claude Code's folder.
