# References

Gathered in December 2026. Dates matter: these projects and WhatsApp change
often.

## Projects we learn from

- **[oxidezap/client](https://github.com/oxidezap/client)** (MIT), by
  whatsapp-rust's author. The shape to copy:
  - one background process (`oxidezapd`) holds the single session and the
    SQLite store, with a tray icon on Windows, macOS and Linux;
  - front ends talk to it over a per-user local transport (a Unix socket, or a
    named pipe on Windows), and there's a scriptable CLI (`oxidezap-cli`);
  - one SQLite file holds device identity, Signal state and history; deleting
    it unlinks the device.
  - Status: "Early". Windows, macOS and Linux builds on every release, unsigned.
- **[Velo](https://github.com/Ruchin-Audichya/velo)**, a Windows-first fork of
  oxidezap/client: per-user installer without an admin prompt, a portable zip,
  SHA-256 checksums, a background service that keeps the session when the
  window closes; about 136 MB idle against about 1 GB for the official app.
  Its GitHub license field says "Other": read its LICENSE before reusing
  anything from it.
- **[whatsapp-rust](https://github.com/oxidezap/whatsapp-rust)**: docs at
  <https://whatsapp-rust.jlucaso.com>, with `llms.txt` and `agent_docs/` in
  the repo. See [ADR-0001](adr/0001-whatsapp-rust-as-the-protocol-library.md).
- **[crm-whatsapp-sin-meta](https://github.com/cuentas-Ailink/crm-whatsapp-sin-meta)**
  (MIT): a local CRM on WAHA (GOWS). Ideas worth keeping: an explicit
  "I understand this is unofficial" checkbox, a banner saying which path is
  active, an allowlist while testing, never replying to the backlog after a
  reconnect, and a one-click path to the official API.
- Other parts of the same ecosystem: `@oxidezap/whatsapp-rust-bridge`
  (whatsapp-rust in JavaScript, including workerd); `baileys-core` (formerly
  `whatsapp-rust-bridge`, Baileys' Rust core); WAHA (a REST server over several
  engines, now fully free); whatsmeow (the Go fallback).

## What the prototype found

A throwaway prototype on whatsapp-rust 0.9.0 (now `src/`) linked, sent and
watched receipts on Linux, in December 2026. What it showed about the library:

- **Device props**: the library default is `os="rust"`, platform `UNKNOWN`; it
  "does not impersonate a specific client by default". grimstroke sets the `os`
  alone, to its own name, since the phone lists that under Linked devices (the
  owner's call, 2026-12-22). Pair-code linking derives its server-required
  `Browser (OS)` label from these. QR is still preferred.
- **Presence**: whatsapp-rust sends `available` on its own by default
  (`PresencePolicy::Automatic`, like WhatsApp Web), which would show the number
  online and can stop the phone's notifications. grimstroke sets
  `PresencePolicy::Manual` and sends `unavailable` once the push name is known.
- **History sync**: with receive off, `skip_history_sync()` acks each
  notification so the phone stops retrying, and downloads nothing. The offline
  backlog is drained (up to 20 s) before sending, then ignored. With receive on,
  the library's durability hooks write both to the journal before the ack. `run`
  downloads the files they name one at a time, resting 1 to 3 s between them, new
  ones before history.
- **NACKs**: `send()` returns `Ok` even when the server refuses the message. The
  code arrives only on `Event::ServerAck.error`, so the agent watches the
  ServerAck for its own id. The library names the codes: 463 is
  `MissingTcToken` ("may indicate a reachout timelock"), 475 is
  `NackReason::NewChatMessagesCapped`.
- **Reconnects**: the library backs off in Fibonacci steps with jitter, up to
  900 s. `run` goes on for as long as it takes, but after 3 tries in a row that
  failed, or gave a connection of less than 10 minutes, it rests 15 minutes before
  each new one, until one does last. A try that never left the computer (no DNS
  answer, or no route) counts for nothing: `run` then looks every 10 s for WhatsApp's
  address and a route to it, which sends WhatsApp nothing, and tries again once it has
  both. Any other failure counts, a refusal or a silence included, since it may be
  WhatsApp's answer. So up to half an hour can still pass with the internet back: when
  the computer had an address and a route all along and the tries were lost or turned
  back further on, or when it went to sleep during such a wait.
  The one-shot commands give up after 3 disconnects. All turn auto-reconnect
  off on logout, stream-replaced, client-outdated or a stop signal.
- **Stop signals**: a NACK 463 or 475 on our message, `TemporaryBan`,
  `ConnectFailure` 402/403/406, an active `ReachoutTimelockUpdate`, or a
  ban-type `LoggedOut`. Each writes `stop.json` and exits with code 4. If it cannot be
  written, `stop.spare` takes its name: without it `link`, `send` and `run` do not
  connect.
  `run` drops WhatsApp and stays with the product, to tell it, until it is ended.
- **One client**: an exclusive `std::fs::File::try_lock` on `agent.lock`, which
  works on Windows too, where `flock` does not exist. `run` and `start` wait up
  to 2 s for it, since `status` holds it for a moment; the other commands give up at once.
- **Passkey**: a `CallbackAuthenticator` is registered. When WhatsApp asks for a
  passkey it logs the request (relying party, user-verification mode, number of
  allowed credentials) and refuses, and `link` exits with code 3. The passkey
  needs a WebAuthn authenticator for WhatsApp's relying party (Android
  Credential Manager, a browser), and a CLI has none.
- **Unlinking**: the library's `logout()` ends its client for good, and says
  `LoggedOut` even when WhatsApp did not confirm. When the product asks for it,
  `run` tries up to 4 times, 30 s, 2 min and 10 min apart, each with a new
  connection, then ends; its next start goes on.
- **Logs** are JSON lines with ids, codes, counts and timings only: the number
  masked to its last 4 digits, never the text (only its character count), and
  the library's own lines at WARN and above with JIDs and long digit runs
  redacted.

### The coexistence echo test

The test that matters, run by the owner on 2026-12-21 on a real number in Cloud
API coexistence (WhatsApp Business app on iOS), onboarded through the official
channel's Embedded Signup in coexistence mode. It passed, on one send.

- **Link and logout.** grimstroke was linked after the coexistence onboarding,
  since onboarding unlinks every companion once. `link` reported
  `primary_platform: "smbi"`, `is_business: true` and device 1, and asked for
  no passkey. `logout` afterwards unlinked it cleanly. It logs a `logged out`
  ERROR line with reason `LoggedOut`, which is expected for a logout we asked
  for, and writes no stop marker.
- **The send.** One `send` went to a customer's number. The chosen id (`3EB0`
  and 18 hex digits, 22 characters, the format of the library's
  `generate_message_id()`) came back equal:
  - in `send returned` (`ids_equal: true`);
  - in the server ack (`id_is_chosen: true`);
  - in every receipt.

  One receipt came from a `HostedLid` chat server with sender device 99, the
  Cloud API's hosted device on the coexistence number. Delivered in about 3 s,
  read later. No NACK, no stop signal; exit 0.
- **The echo.** The official channel received an `smb_message_echoes` event
  for it. Its `wamid`, decoded with `grimstroke wamid`, had `from_me=true` and
  a `message_id` exactly equal to the chosen id: a device's own message id
  travels into the echo's wamid. Meta says unsupported companions (WhatsApp
  for Windows, WearOS) get no echoes ([Meta](#meta)); grimstroke, on the
  library's default device props (platform `UNKNOWN`), did get one.
- **The chat part is not a phone.** The echo's wamid named the customer by a
  business-scoped user id (`chat_user=AR.<digits>`, server type 10), not by
  phone, and so did the statuses of Cloud API sends in the same chat. The
  product matches echoes by the decoded message id, never by the chat part.
- **Other senders in the same chat**, for comparison:
  - a reply typed in the Business app on the phone also produced an echo, with
    a 20-hex-digit id starting `2A` (iOS-app style);
  - Cloud API sends have 20-hex-digit ids starting `CE`, and produce statuses
    but no echo;
  - a message the customer sent from WhatsApp Web had a `3EB0` and 18-hex-digit
    id.
- **Telling them apart.** An echo of a grimstroke send is reliably told apart
  from a reply typed on the phone **only by matching the decoded id against
  the id the product recorded before sending**. The id's shape is not enough:
  grimstroke's `3EB0…` ids look like WhatsApp Web's, so a reply typed in
  WhatsApp Web on a linked computer would look the same.
- **One send.** Only one send was observed (n=1). The mechanism (Meta embeds
  the sending device's message id in the wamid) makes the match
  deterministic, but repeat the test before relying on it at volume.

### The shape to grow into

Both oxidezap/client and Velo are MIT. Velo's LICENSE is the MIT text with a
preamble crediting oxidezap/client and whatsapp-rust, which is why GitHub labels
it "Other". Reusing code means keeping both copyright notices. Nothing was
copied into grimstroke.

- **Daemon and tray** (`oxidezapd`, Velo's `velod`): one background process
  holds the single session, owns the only SQLite store and shows a tray icon
  (connected, queue depth, stop). Front ends own no session; a window starts
  the daemon if none runs. The product's queue goes to the daemon, never to a
  second client.
- **Per-user local transport**: a Unix socket in a `0700` directory (files
  `0600`), or a named pipe on Windows with a DACL for the current user only
  (oxidezap's `listener/security.rs`), so other local users and processes
  cannot send through the number. Single instance: a lock on Unix and its
  equivalent on Windows (`server/accept.rs`).
- **One SQLite store**, owned by the daemon. whatsapp-rust's `SqliteStore`
  holds keys and sessions; what is still to hand over, and the record of what was
  sent, are separate tables or a file of the same process. The outbound queue is
  the product's ([contract](contract.md#sends-from-the-product-to-whatsapp)).
- **Signing**: oxidezap ships unsigned and documents the SmartScreen and
  Gatekeeper prompts; Velo's `packaging/windows/SIGNING.md` is the useful read.
  Smart App Control on Windows 11 blocks unsigned apps every time. A
  trusted-CA certificate gets past it; SmartScreen reputation still builds
  slowly, even for EV certificates. The Microsoft Store is not an option for a
  third-party WhatsApp client. The plan, for when
  [ADR-0001](adr/0001-whatsapp-rust-as-the-protocol-library.md) calls for it: an OV code-signing certificate (cloud
  HSM), signed in CI with `signtool` and an RFC 3161 timestamp, plus version
  metadata in the binary (display only, not trust).
- **Windows installer without admin** (Velo's `crates/setup`, one binary that
  installs and uninstalls): files in `%LOCALAPPDATA%\Programs\<app>`,
  registry under HKCU, "start at sign-in" as an `HKCU\…\CurrentVersion\Run`
  value (grimstroke's `autostart` sets it already), an `asInvoker` manifest so a file named "setup" triggers no UAC
  prompt, and an `uninstall.exe` registered for "Installed apps". Velo also
  ships a winget manifest.

### Windows notes

- whatsapp-rust marks Windows and macOS unqualified (`agent_docs/support.md`);
  the prototype was built and run on Linux only.
- Ctrl-C goes through `tokio::signal::ctrl_c`, which works on Windows, but a
  service or tray app needs console and service control events instead.
- The bundled SQLite and `ring` need a C toolchain: MSVC Build Tools on
  Windows.
- The session file must be readable only by the user: `0600` on Unix, an ACL
  or a location under `%LOCALAPPDATA%` on Windows.

## Anti-ban practices

Confidence in brackets: high is backed by WhatsApp or the maintainers,
folklore is vendor advice without measurements.

In the agent:

1. Send only to chats that already exist; never start a conversation. (high)
2. Keep the library current and on its default device identity: no spoofed OS
   or browser name. Old builds without the privacy tokens counted normal sends
   as reaching out. (high)
3. On a 463 (reach-out timelock) or 475 (message capping) error, stop new-chat
   sends until the end time, never restart or re-link, and alert us. (high)
4. Show "typing…" for a time scaled to the text, with jitter, before each
   send. Missing typing is a ban signal in WhatsApp's own paper. (high that it
   matters, timings tunable)
5. Space sends per number and queue bursts. (medium; thresholds are folklore)
   `run` sends one at a time and rests 2 to 6 seconds after each, at random, before
   the next one's typing.
6. Exactly one live connection per session; capped backoff; few re-links per
   day. (medium)
7. Stay offline (no "online" presence), and ignore groups, status, broadcasts
   and channels. In receive mode, history and the offline backlog are handed
   over to be read ([ADR-0003](adr/0003-receive-mode-one-reader-at-a-time.md));
   never send because of them. (medium)
8. Keep per-number health counts (codes only) and pause on anything abnormal.
   (medium)

Operational:

- The connection leaves from the office's own internet, so the new linked
  device appears where the business's WhatsApp Web already does. Data-centre
  and rotating-proxy addresses are reported to get numbers banned. (medium-high)
- Aged numbers with normal history; a real SIM in a phone that opens WhatsApp
  at least every 14 days. (high for the 14 days)

Tell the customer: it breaks WhatsApp's terms, a ban can come without warning
and take the number; let their customers write first; "your account may be
restricted" or being unable to start new chats means stop and call us, not
re-scan.

## Meta

- Pricing, effective 1 Oct 2026: 1,000 free service messages a month per
  number, then charged at the service rate.
  <https://developers.facebook.com/documentation/business-messaging/whatsapp/pricing>
- Coexistence, as read on 2026-12-21: messages sent from the Business app or
  a supported companion device are free and outside the 24-hour window; all
  companions are supported except WhatsApp for Windows and WearOS, which get no
  echoes. Its requirements:
  - WhatsApp Business app 2.24.17 or later;
  - onboarding unlinks every companion once, and up to four can be re-linked
    afterwards;
  - offered only through a Solution Partner or Tech Provider;
  - throughput fixed at 20 messages per second;
  - up to 180 days of history shared on request.

  <https://developers.facebook.com/documentation/business-messaging/whatsapp/embedded-signup/onboarding-business-app-users>
- `smb_message_echoes` fires for "the WhatsApp Business app or a companion
  ('linked') device".
  <https://developers.facebook.com/documentation/business-messaging/whatsapp/webhooks/reference/smb_message_echoes>
- **wamid format** (undocumented, from decoding Meta's examples): base64 of a
  Thrift compact struct holding the chat's user, a from-me flag and the raw
  message id. For example, `wamid.HBgLMTY1MDM4Nzk0MzkVAgASGBQzQUFERjg0NDEzNDdFODU3MUMxMAA=`
  decodes to `16503879439`, `false`, `3AADF8441347E8571C10`. The chat's user
  is a phone in Meta's examples, but a business-scoped user id (`AR.<digits>`)
  in the [coexistence echo test](#the-coexistence-echo-test), so match on the
  message id alone. Meta could change the format; matching must degrade
  gracefully.

## WhatsApp

- Unofficial apps can lead to a temporary or permanent ban:
  <https://faq.whatsapp.com/1217634902127718>
- Restricted accounts: no new chats or linked devices until it ends on its own:
  <https://faq.whatsapp.com/717472490411581>
- Linked devices: up to four; logged out if the phone isn't used for 14 days:
  <https://faq.whatsapp.com/1317564962315842>
- Stopping abuse white paper (2019; network reputation, typing, new-number
  scoring): <https://internetlab.org.br/wp-content/uploads/2019/10/WA_StoppingAbuse_Whitepaper_020618-Final-1.pdf>

## Library issues and docs

- Reach-out timelock and message capping (463/475):
  <https://waha.devlike.pro/docs/how-to/sessions/>,
  [Baileys #2441](https://github.com/WhiskeySockets/Baileys/issues/2441)
- Concurrent sockets and bans: [Baileys #2707](https://github.com/WhiskeySockets/Baileys/issues/2707)
- Datacenter IPs: [Evolution #2437](https://github.com/evolution-foundation/evolution-api/issues/2437),
  [WAHA #2068](https://github.com/devlikeapro/waha/issues/2068)
- Coexistence and unofficial clients: [whatsmeow #916](https://github.com/tulir/whatsmeow/issues/916),
  [whatsmeow #921](https://github.com/tulir/whatsmeow/pull/921),
  [Baileys #1686](https://github.com/WhiskeySockets/Baileys/issues/1686),
  whatsapp-rust v0.8.0 (#2118)
- whatsapp-rust on Windows: [#2324](https://github.com/oxidezap/whatsapp-rust/pull/2324),
  [oxidezap/client #244](https://github.com/oxidezap/client/issues/244)
