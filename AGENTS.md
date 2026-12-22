# grimstroke: guide for coding agents

grimstroke is a WhatsApp linked device in Rust, on whatsapp-rust, that sends a
product's replies and can hand it the number's messages
([README.md](README.md), [the contract](docs/contract.md)). It is an unofficial client: a careless change can get
a business's number restricted or banned.

The skills, agent briefs and shared hooks are the shared workflow in
`leomontigatti/agent-workflow`, installed at `~/.agents/workflow`. "Use the X
skill" means read its `SKILL.md` and follow it in full, whatever the harness.
This repo keeps only its own facts, in the contract files the shared
`contract.md` lists: this file, [GLOSSARY.md](GLOSSARY.md),
[docs/adr/](docs/adr/), `t3.json`, `.agents/required-tools`, and under
`docs/agents/`: [validation.md](docs/agents/validation.md),
[verification.md](docs/agents/verification.md),
[review.md](docs/agents/review.md),
[issue-tracker.md](docs/agents/issue-tracker.md),
[pull-requests.md](docs/agents/pull-requests.md),
[research.md](docs/agents/research.md) and
[t3-dependencies.md](docs/agents/t3-dependencies.md).

## Every task

- **This repository is public.** Never commit a secret, a session file, a log,
  a real phone number, a customer's data, or anything that names the official
  channel, a product, the business behind them or a customer
  ([ADR-0002](docs/adr/0002-kept-apart-from-the-official-channel.md)). They
  are "the official channel", "the product" and "the business". Example
  numbers are made up (`5491112345678`) or Meta's published examples.
- **Session conduct**: when a step needs no input from the user, keep going.
  Stop and ask only when the work cannot continue without them, or before
  anything destructive: deleting data, force-pushing, changing anything
  outside this repository. End a run with what needs the user first, then what
  changed, then what was found.
- **Implementing** (a feature, a fix, any code change): use the `implement`
  skill before editing. Investigating before editing, and the thread's branch
  and worktree: the `implement` skill's `THREADS.md`.
- **Validation**: [validation.md](docs/agents/validation.md) is the whole
  surface. Never skip the git hook with `--no-verify`; fix what it finds. A
  gitleaks finding that is not a secret is allowlisted in `.gitleaks.toml`
  with a comment, never dodged by rewording the line.
- **Never against a real number unasked**: `link`, `send`, `logout` and, once
  linked, `run`, `start` and `autostart on` (at the next sign-in) reach WhatsApp as
  the business's linked device. Run them only when the user asked for that run, on
  the number they named
  ([verification.md](docs/agents/verification.md)).
- **Code language**: English everywhere: code, comments, commits, PRs, docs.
- **Vocabulary and decisions**: the terms are in [GLOSSARY.md](GLOSSARY.md);
  the decisions in [docs/adr/](docs/adr/), each with a `Governs:` line.

## Rules for the code

- **Logs carry ids, codes, counts and timings only.** Never a message's text
  (its character count is fine), never a full phone number (`mask_phone`), and
  the library's own lines go through `redact`.
- **Anti-ban behaviour is a decision, not a detail**: presence, typing, history,
  reconnects, the stop signals and the one-client lock follow
  [references.md](docs/references.md#anti-ban-practices). Changing one is a
  full review and the owner's call ([review.md](docs/agents/review.md)).
- **Dependencies**: `whatsapp-rust` is pinned exactly and upgraded on purpose,
  each upgrade tested on Windows before it reaches a customer
  ([ADR-0001](docs/adr/0001-whatsapp-rust-as-the-protocol-library.md)). The
  Rust release is pinned in `rust-toolchain.toml`.
- **Formatting** is `rustfmt`'s default style; the session hook formats each
  `.rs` file an agent writes.

## When routed

- **Review** (tiers, always-ask areas, hotspots, one-way doors):
  [review.md](docs/agents/review.md).
- **Pull requests**: [pull-requests.md](docs/agents/pull-requests.md).
- **Issues**, **PRDs**, **labels**: [issue-tracker.md](docs/agents/issue-tracker.md).
- **Research** outside the repo: [research.md](docs/agents/research.md).
- **Proving behaviour** (the CLI, a real link or send):
  [verification.md](docs/agents/verification.md).
- **Project hooks**: `.agents/hooks/` holds this repo's two session hooks,
  wired from `.claude/settings.json` and `.codex/hooks.json`; the git hook is
  `.githooks/pre-commit`, enabled by `t3.json`'s worktree setup
  ([validation.md](docs/agents/validation.md#hooks)).
- **Merging, standing permission from the owner**: pushing a branch and
  opening a PR are fine. You may merge a PR you opened without asking when it
  changes only files under `docs/`, once every check passed, the review left
  no open finding or **ask**, and the branch merges clean
  (`gh pr merge <n> --squash --match-head-commit <head sha>`). This grant is
  the ask the `babysit-pr` skill and `THREADS.md` wait for. Every other PR's
  merge stays the owner's.
