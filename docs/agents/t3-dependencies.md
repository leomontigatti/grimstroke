# T3 Code dependencies

What grimstroke's own workflows assume about T3 Code, beyond what the shared workflow's
`t3-dependencies.md` (in `leomontigatti/agent-workflow`) records for the shared skills, agents
and hooks. The `t3-update-review` skill reads both after every T3 update; agents don't need it for
everyday work.

Status of an entry:

- **active**: we rely on T3 behaving this way; an update that changes it breaks us.
- **watching**: a workaround for something T3 can't do (yet), or a workflow T3
  could do natively better, faster or cheaper. "Would improve if" is the exact
  condition that lets us simplify.
- **ready**: the condition is met in the installed T3, but we haven't adopted it yet.
- **resolved**: adopted; kept as history.

grimstroke has no T3 scheduled task or Labs workflow (checked 2026-12-21).

## Active

### setup-script-cwd

- **Relies on:** T3 runs `t3.json`'s `runOnWorktreeCreate` script,
  `git config core.hooksPath .githooks && rustup toolchain install && cargo fetch --locked --quiet`,
  with the thread's worktree as its working directory. `rustup toolchain install` with no
  argument installs the release `rust-toolchain.toml` in that directory pins, and `cargo fetch`
  reads that directory's `Cargo.lock`. The one case that runs the script in the main checkout is
  a thread launched as `existing_worktree` on the project root, where all three commands are
  harmless.
- **Used by:** `t3.json`; `.githooks/pre-commit` and
  [validation.md](validation.md) § Hooks (the git hook is on because setup set `core.hooksPath`)
- **Breaks if:** T3 runs the script from a directory outside the repository: `git config` and
  `rustup` fail there (this machine has no default toolchain), and the `&&` chain stops. The
  effect is smaller than in a Node project. `core.hooksPath` lives in the repository's shared
  `.git/config`, and the toolchain and crates in `~/.rustup` and `~/.cargo`, so one earlier
  successful setup covers later worktrees. Where none has run (a fresh clone), commits skip the
  local gitleaks, `cargo fmt --check` and `cargo clippy` gate until CI's `checks` job catches
  them. After `main` bumps `rust-toolchain.toml` or `Cargo.lock`, a worktree without setup
  installs the release and fetches the crates on its first cargo call (in a check or a hook),
  not before the agent starts.

## Watching

None.

## Ready

None.

## Resolved

None.
