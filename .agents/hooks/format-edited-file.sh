#!/usr/bin/env bash
#
# PostToolUse hook (matcher: Write|Edit), wired from both `.claude/settings.json`
# and `.codex/hooks.json`.
#
# Formats the Rust files the tool just wrote with `rustfmt`, through the
# toolchain `rust-toolchain.toml` pins, so formatting stops being anyone's job.
#
# The two harnesses describe the edit differently. Claude Code's `Write`/`Edit`
# send `tool_input.file_path`. Codex matches `Write|Edit` against `apply_patch`,
# whose `tool_input.command` is the patch itself; its `*** Add File:`,
# `*** Update File:` and `*** Move to:` headers name the files, relative to the
# payload's `cwd`.
#
# It always exits 0 and never writes to stderr: PostToolUse stderr is fed back
# to the agent, and a reformat is not something the agent should react to. Only
# `.rs` files are touched. See docs/agents/validation.md § Hooks.

set -uo pipefail

input="$(cat)"
cwd="$(printf '%s' "$input" | jq -r '.cwd // ""' 2>/dev/null)"

files="$(
  printf '%s' "$input" | jq -r '
    .tool_input.file_path // empty,
    (.tool_input.command // "" | strings
      | split("\n")[]
      | capture("^\\*\\*\\* (Add File|Update File|Move to): (?<path>.+)$")?
      | .path)
  ' 2>/dev/null
)"

[ -n "$files" ] || exit 0
command -v rustfmt >/dev/null 2>&1 || exit 0

project_dir="${CLAUDE_PROJECT_DIR:-$(git rev-parse --show-toplevel 2>/dev/null || pwd)}"

while IFS= read -r file; do
  case "$file" in
    /*) ;;
    *) [ -n "$cwd" ] && file="$cwd/$file" ;;
  esac
  [ -f "$file" ] || continue
  case "$file" in
    *.rs) ;;
    *) continue ;;
  esac
  # From the project dir, so rustup picks the pinned toolchain and rustfmt reads
  # the crate's edition from Cargo.toml.
  (cd "$project_dir" && rustfmt --edition 2024 "$file") >/dev/null 2>&1
done <<<"$files"

exit 0
