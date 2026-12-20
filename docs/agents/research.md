# Research sources

What the shared `research` agent prefers for grimstroke's stack.

- **Pinned versions**: `Cargo.toml` for the requirements (`whatsapp-rust` is
  exact), `Cargo.lock` for what is built, `rust-toolchain.toml` for the Rust
  release. Read the version before the docs: whatsapp-rust breaks its API
  between minor versions.
- **Sources**: whatsapp-rust's own repo (`oxidezap/whatsapp-rust`: source,
  `agent_docs/`, `llms.txt`, its issues and PRs) and its docs at
  <https://whatsapp-rust.jlucaso.com>; docs.rs for the pinned version of a
  crate; crates.io's API for versions; oxidezap/client and Velo for the
  product's shape; Meta's developer docs for the Cloud API and webhooks;
  WhatsApp's help centre for what a user is told. The landscape and why
  whatsapp-rust: [ADR-0001](../adr/0001-whatsapp-rust-as-the-protocol-library.md)
  and [references](../references.md).
- **Folklore** (anti-ban advice from vendors and issue threads) is reported
  with its confidence, as [references](../references.md#anti-ban-practices)
  does, never as fact.
- **A durable primary source** worth keeping is committed by the calling
  session under `docs/research/<kebab-name>.md`, on its own branch, scrubbed
  of anything ADR-0002 keeps out.
