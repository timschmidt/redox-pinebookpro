# Repository rules

## Prefer pure Rust utilities

- When a Rust utility and a non-Rust one (GNU, BSD, busybox, ...) do the
  same job, ship the Rust one. Examples: uutils coreutils, extrautils
  (`less`, `gzip`, `tar`, ...), findutils, Redox's own tools.
- If a Rust utility is missing a feature or has a bug, fix it in the
  Rust utility (a patch in its recipe, or a branch of its repository).
  Do not replace it with a C implementation.
- Non-Rust software is fine where no Rust equivalent exists (compilers,
  editors like neovim, language runtimes, games, libraries).
- Bugs found while testing a utility that are really OS bugs (kernel,
  relibc, schemes and daemons) are fixed in the OS, whichever utility
  found them.
