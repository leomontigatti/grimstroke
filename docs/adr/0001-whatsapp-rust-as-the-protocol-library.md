# ADR-0001: whatsapp-rust as the protocol library

Accepted, 2026-12-20.

Governs: `Cargo.toml` (the exact `whatsapp-rust` pin), `rust-toolchain.toml`,
`src/main.rs`, `.github/workflows/release.yml`, and CI's Windows and macOS jobs.

## Context

grimstroke speaks WhatsApp's linked-device protocol from a customer's office
computer, mostly Windows. The options, as of December 2026:

- **whatsmeow** (Go, MPL-2.0): years of production use (Beeper's
  mautrix-whatsapp), passkey linking since July 2026, a merged fix for pairing
  with coexistence ("hosted") accounts (#921). No tagged releases.
- **whatsapp-rust** (Rust, MIT, oxidezap): started July 2025, v0.9.0 on
  18 Dec 2026, very active, pre-1.0 with breaking changes each release.
  Passkey linking (opt-in `passkey` feature). v0.8.0 fixed linked devices not
  receiving coexistence DMs (#2118). Baileys now runs its core through it
  (`baileys-core`). Its README marks Windows and macOS "unqualified": CI runs
  on Linux, with a manual smoke check on macOS and Windows (#2324).
- **Baileys** (TypeScript): fails to decrypt on coexistence numbers (#1686), no
  passkey support, critical advisories up to 7.2.1.
- **whatsapp-web.js / WPP**: a headless browser per number; passkey issue
  closed unfixed.

## Decision

Build on **whatsapp-rust**, and use **oxidezap/client** and **Velo** as the
references for the product's shape (see [references](../references.md)).

## Consequences

- We are the Windows qualification. oxidezap/client and Velo ship Windows
  builds that work day to day, but the library does not test there, so every
  upgrade is tested by us on Windows before it reaches a customer. CI builds
  and runs the tests on Windows and macOS on every PR; a real link and send on
  Windows is still a manual check.
- Pin exact versions and upgrade on purpose: the API changes between minor
  versions, and the protocol changes under all of these libraries.
- If whatsapp-rust fails the coexistence test, whatsmeow is the fallback. A Go
  version of the throwaway prototype already exists.
- Binaries are not code-signed while they go to a few known computers that the
  owner sets up (decided 2026-12-23): each release carries a SHA-256 and a GitHub
  attestation instead. SmartScreen may warn, and Smart App Control may refuse
  them. A certificate is needed once a computer has Smart App Control on, or
  people the owner does not know install grimstroke.
