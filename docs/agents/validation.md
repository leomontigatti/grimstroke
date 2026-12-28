# Validation

What a session runs before it commits. CI is the merge gate; a session's job
is to catch its own mistakes cheaply.

## Before committing

```sh
cargo fmt --check                                     # rustfmt's default style
sh scripts/test-lock.sh cargo clippy --all-targets --locked -- -D warnings    # lint, every warning an error
sh scripts/test-lock.sh cargo test --locked           # every test
python3 -I ~/.agents/workflow/skills/domain-modeling/scripts/anchors.py   # every ADR anchor and glossary term is still in the code
```

Run this once, after your edits. Each prints its failures at their file and
line; never pipe them into `tail` or `head`, which hides the failure.

`scripts/test-lock.sh` queues a whole-crate run behind the other sessions on the
laptop, this project's or another's, and says so while it waits. Never run clippy
or the whole suite without it. It can wait 15 minutes, and so can `git commit`,
whose hook uses it: run both in the background or with a longer time limit. Exit
75 means the command did not run: nothing passed and nothing failed, so run it
again later.

## As you go

These take no lock; `.cargo/config.toml` keeps every local build at two jobs.

```sh
cargo test --locked <name>      # the tests whose name holds <name>
cargo check --locked            # types and borrows only, the fastest signal
```

## Heavy

CI runs `cargo test --locked` on Windows too (the `test` job of
`.github/workflows/ci.yml`). A session cannot run that leg: read its result on
the PR. A failure only on Windows is real, never flaky by default:
whatsapp-rust is unqualified there
([ADR-0001](../adr/0001-whatsapp-rust-as-the-protocol-library.md)).

## Ownership

| Command or gate                    | Owns                                                                                                                                                  |
| ---------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cargo fmt`                        | Formatting, rustfmt defaults. The session hook formats each `.rs` file an agent writes.                                                                |
| `cargo clippy`                     | Lint, with `-D warnings`: clippy's default groups, every warning an error.                                                                             |
| `cargo test`                       | The unit tests (`#[cfg(test)]` modules) and `tests/`. Nothing in them reaches WhatsApp.                                                                |
| `scripts/test-lock.sh`             | One heavy run at a time on the laptop, and none while memory is short. In CI it steps aside.                                                          |
| `anchors.py`                       | ADR `Governs:` lines and glossary terms still name something in the tree.                                                                              |
| `scripts/check-pr-title.py`        | A PR title is a conventional commit with an English subject ([pull-requests.md](pull-requests.md)).                                                    |
| `.githooks/pre-commit`             | On commit: gitleaks over the staged diff (warns when missing; CI blocks), then `cargo fmt --check` and `cargo clippy` over the whole crate.            |
| CI `checks`                        | gitleaks over the PR's commits, fmt, clippy and tests on Linux.                                                                                        |
| CI `test`                          | Build and tests on Windows. grimstroke does not run on macOS, so CI has no macOS leg.                                                                  |
| `scripts/windows-test.ps1`         | The README's hand install, update and removal, in the `test` job and on a laptop ([verification.md](verification.md#on-a-windows-computer)).           |
| CI `actions-gate`                  | zizmor and actionlint over the workflows.                                                                                                             |
| Release `build`                    | The Windows program that ships: it builds, starts and carries its own C runtime. On a tag `v<version>`, `publish` attests it and makes the GitHub release.           |
| `pr-title`, `review-record`        | The PR title and the PR body's `## Review` record ([review.md](review.md)).                                                                           |

## Hooks

The project's session hooks run in both harnesses T3 Code starts, Claude Code
and Codex, wired from `.claude/settings.json` and `.codex/hooks.json`:

- `.agents/hooks/format-edited-file.sh` runs `rustfmt` on each `.rs` file the
  agent writes;
- `.agents/hooks/stop-clippy.sh` blocks the end of a turn while
  `cargo clippy --all-targets --locked -- -D warnings` fails, when a `.rs`,
  `Cargo.toml`, `Cargo.lock` or `rust-toolchain.toml` changed. When clippy gave
  no verdict (the lock gave up, exit 75), the turn ends and the user is told.

The Stop hook is a backstop, not a substitute for running § Before committing.
`SKIP_STOP_CHECKS=1` turns it off for local work, never to get a red branch
committed.

The git hook is `.githooks/pre-commit`. `t3.json`'s worktree setup sets
`core.hooksPath` to `.githooks`; in a checkout made another way, run
`git config core.hooksPath .githooks` once.
