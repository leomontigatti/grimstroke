# Review

What the shared `implement` skill's review step and the `code-review` skill need
to know about grimstroke. It is an unofficial WhatsApp client running on a
business's number: a wrong change can get the number banned, leak a customer's
data into a log, or tie this public repo to the official channel.

## Full review

A diff that touches any of these goes to the full review:

- **The connection and anti-ban behaviour**: everything in `src/main.rs`
  (presence, typing, history, reconnects, stop signals, the one-client lock,
  linking and passkeys), and what starts it unattended (`src/background.rs`).
- **What reaches a log**: redaction and masking in `src/logic.rs`.
- **Customers' messages**: what is handed over and what is dropped
  (`src/receive.rs`), and what is on disk until then (`src/journal.rs`,
  `src/contract.rs`), and who gets it and the token (`src/product.rs`).
- **What goes out, to whom, and only once**: `src/sender.rs`.
- **Dependencies and toolchain**: `Cargo.toml`, `Cargo.lock`,
  `rust-toolchain.toml` (ADR-0001).
- **The gates**: workflows, the git hook, the PR-title script and this file.

The paths, for `review.py`:

```review-paths
full connection and anti-ban: ^src/(main|background)\.rs$
full sends: ^src/sender\.rs$
full logs and redaction: ^src/logic\.rs$
full customers' messages: ^src/(contract|journal|product|receive)\.rs$
full dependencies: ^Cargo\.(toml|lock)$
full dependencies: ^rust-toolchain\.toml$
full dependencies: ^\.cargo/
full checks: ^\.github/workflows/
full checks: ^\.githooks/
full checks: ^scripts/check-
full checks: ^docs/agents/review\.md$
full glossary: ^GLOSSARY\.md$
full public record: ^docs/adr/
quiet: ^\.github/(dependabot\.yml|pull_request_template\.md)$
quiet: ^\.gitleaks\.toml$
quiet: ^\.gitignore$
quiet: ^t3\.json$
```

A `pull_request` workflow runs from the PR's own commit, so a PR can change the
gate that judges it: the gates read their script and these paths from `main`,
and a change to a gate takes the full tier.

## Always ask

A finding in one of these areas is the owner's call:

- an anti-ban behaviour: presence, typing timings, send spacing, reconnect
  limits, which codes stop the agent, or what is done with history and the
  offline backlog ([references](../references.md#anti-ban-practices));
- what is logged, and anything that could put a phone number, a JID or a
  message's text in a log or an error;
- a `whatsapp-rust` upgrade;
- anything that names, links to or could identify the official channel, a
  product, the business or a customer (ADR-0002).

## Hotspots

Where this code gets hurt, for the correctness brief: a NACK missed because
`send()` returned `Ok` (the code arrives only on the `ServerAck` event for our
id); `available` presence sent by the library's default policy; sending because
of the offline backlog or history (handing them over is receive mode's job); a reconnect loop that never
stops, or that restarts after a stop signal; a second client on the same
session; a full number, a JID or text reaching a log line, including through
the library's own messages and error strings; a target that is a group,
status, broadcast or newsletter; Windows paths and locks that behave
differently from Unix.

**Who acts concurrently**, for weighing a race: one grimstroke process per
session (the lock), with whatsapp-rust's event handler running beside the
command's own task on a two-thread Tokio runtime. The phone and the business's
other linked devices act on the same number at any time, and Meta's servers
send receipts, acks and notifications whenever they like. In `run`, four tasks work
at once: the product's connection, the sends, the files and the life of the link.

## Breadth

- **Every exit path.** A change to how the agent stops, links or sends is
  checked on each command (`link`, `send`, `pair`, `run`, `start`, `autostart`, `logout`, `status`) and each exit
  code.
- **Every platform.** Paths, file permissions, locks and signals are checked
  for Windows as well as Linux (CI's `test` job runs the tests on Windows, not
  the connection). grimstroke does not run on macOS.
- **Docs.** README.md, `docs/references.md` and the ADRs change with the
  behaviour they describe.

## One-way doors

Always one-way on grimstroke, beside the shared list:

- Anything sent to WhatsApp from a real number: a send, a link, a presence
  update, a receipt. It cannot be taken back, and it counts toward the
  number's reputation.
- Anything pushed to this public repository: once public, assume it is copied.
  A name, a number or a secret pushed here is out for good, even after a
  rewrite.
- A `whatsapp-rust` upgrade that changes the session store's schema.
