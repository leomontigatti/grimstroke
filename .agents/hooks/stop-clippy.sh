#!/usr/bin/env bash
#
# Stop hook, blocking. Wired from both `.claude/settings.json` and
# `.codex/hooks.json`.
#
# A turn may not end on a red `cargo clippy --all-targets --locked -- -D warnings`,
# which also catches a type or borrow error. Formatting is not in it: the
# PostToolUse hook formats every `.rs` file the agent writes. Tests are not in
# it; they are the agent's to run (docs/agents/validation.md).
#
# It exits early where it buys nothing:
#
# - `SKIP_STOP_CHECKS` set: the documented local bypass.
# - Inside a GitHub Actions workflow: CI runs its own checks.
# - No changed path, tracked or untracked, that clippy reads: `.rs`,
#   `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`.
# - No `cargo` on PATH: the check-tool-path hook already warned.
#
# It runs under the laptop's lock (scripts/test-lock.sh), whose 15-minute limit is why
# both harnesses give this hook 20 minutes.
#
# On failure it exits 2 with the output on stderr, which both harnesses feed
# back to the agent. Every other failure is fail-open on purpose: a broken
# project dir must not wedge the session, which is also why `set -e` is absent.

set -uo pipefail

input="$(cat)"

[ -z "${SKIP_STOP_CHECKS:-}" ] || exit 0
[ -z "${GITHUB_WORKFLOW:-}" ] || exit 0

cd "${CLAUDE_PROJECT_DIR:-$(git rev-parse --show-toplevel 2>/dev/null || pwd)}" || exit 0
command -v cargo >/dev/null 2>&1 || exit 0

# `--untracked-files=all` so an untracked directory's files are listed; `-z` so
# paths arrive unquoted.
changed="$(git status --porcelain --untracked-files=all -z 2>/dev/null | tr '\0' '\n')"
if ! grep -Eq '\.rs$|(^|/| )(Cargo\.(toml|lock)|rust-toolchain\.toml)$' <<<"$changed"; then
  exit 0
fi

if output="$(sh scripts/test-lock.sh cargo clippy --all-targets --locked --quiet --color never -- -D warnings 2>&1)"; then
  exit 0
# cargo fails with 101. Anything else means clippy gave no verdict: 75 is the lock giving up.
elif [ $? -ne 101 ]; then
  jq -n --arg said "$output" '{systemMessage: ("The Stop hook has no clippy verdict. " + $said)}'
  exit 0
fi

if [ "$(printf '%s' "$input" | jq -r '.stop_hook_active // false' 2>/dev/null)" = "true" ]; then
  instruction="If you cannot fix this, say so explicitly and report the work as blocked."
else
  instruction="Fix this before ending the turn."
fi

printf '%s\n\n%s\n' "$output" "$instruction" >&2
exit 2
