# Verification

How a session proves behaviour a user can see. grimstroke has no screen: what a
person sees is the CLI's output, its JSON log lines, its exit code, and what
happens on WhatsApp. Most of it is provable offline; a real link or send needs
the owner.

## Launch

1. Pick a scratch state directory outside the repo, such as
   `dir=$(mktemp -d)`; never the checkout, whose `session.sqlite*` would be a
   real session.
2. `cargo run --locked -- --dir "$dir" <command>`, or build once
   (`cargo build --locked`) and run `target/debug/grimstroke --dir "$dir" ...`.

`status` and `wamid` never touch the network, and `pair` only reaches the
product. `link`, `send`, `logout` and, once linked, `run`, `start` and `autostart on`
(at the next sign-in) reach WhatsApp as the business's linked device: run them only when the user asked for that run
in so many words and named the number (AGENTS.md). The `self` target sends to
the "message yourself" chat, the least visible send there is.

## Doctor

- **`linker 'cc' not found`** or a build error in `libsqlite3-sys` or `ring`:
  no C toolchain on PATH (`.agents/required-tools`); installing one is the
  user's.
- **`cargo` not found**: rustup is not on the agent shell's PATH; the fix is
  the user's (`~/.cargo/env` in `~/.profile`).
- **"stop marker present, refusing to connect"**: a `stop.json` in the state
  directory. In a scratch directory, delete it. In a real one it records an
  enforcement signal: the user decides, never `--force` on your own.
- **"another grimstroke process holds the session"**: another run holds
  `agent.lock` in that directory; wait for it or use your own directory.
- **Exit code 3 on `link`**: WhatsApp asked for a passkey, which a CLI cannot
  give ([references](../references.md#what-the-prototype-found)).

## Drive

Run the commands of § Feature map and read three things: stdout's JSON lines,
`$dir/agent.log` (the same lines), and the exit code (`echo $?`). Assert on the
log's `msg` and fields, not on their wording around them.

## Evidence

Quote the relevant JSON lines and the exit code in the reply. They already mask
the number and hold no text; check before quoting that no line carries a full
number, a JID or message text, which would itself be a bug to fix. Never commit
a log, a session file or a QR image.

## Cleanup

- `rm -rf "$dir"` for a scratch directory that never linked.
- A directory that linked a real number: `grimstroke --dir "$dir" logout`
  unlinks it on the phone and deletes the session (`logout --local-only` when
  the phone-side unlink fails), then remove the directory. Leaving a linked
  session behind uses one of the number's four device slots.

## Feature map

Which flow proves which area.

### wamid decoding

Paths: `src/logic.rs` (`decode_wamid`).

`wamid wamid.HBgLMTY1MDM4Nzk0MzkVAgASGBQzQUFERjg0NDEzNDdFODU3MUMxMAA=` prints
chat user `16503879439`, from-me `false`, message id `3AADF8441347E8571C10`,
exit 0; a garbage wamid exits 1.

### Local state

Paths: `src/main.rs` (`cmd_status`, the stop marker, the lock), `src/running.rs`,
`src/logfile.rs`.

`status` on an empty directory logs `"linked":false`, exit 0, no network. With a
`stop.json` present, `send` refuses before connecting, exit 1. A second run on
the same directory while one holds the lock refuses, `status` apart: it tells what that
`run` is doing, with `"running":true`, and never what a killed one was. While another
command holds the lock it says only that. `start` waits up to 2 s for the lock, then says
it is already running, or that another process holds the session, exit 1.

### Receive mode

Paths: `src/receive.rs`, `src/journal.rs`, `src/main.rs` (`Receiver`,
`finish_history`).

Offline, `status` shows `"receive"` and `"to_hand_over"`, the items and files
waiting in `journal.sqlite`, after a `logout` too. The rest is the owner's run: after `link --receive`, a message
to the number raises the count on the next connected command, and a group message
does not. The journal holds customers' messages: never quote or commit it.

### The product connection

Paths: `src/product.rs`, `src/main.rs` (`cmd_pair`, `cmd_run`).

The tests play the product on a loopback port: pairing, `status`, the handover
and what comes again after a drop. By hand, `pair http://127.0.0.1:<port> <code>`
against a fake that answers `/pair` writes `product.json`, exit 0, and `run` in a
directory with no session then connects to that `url` and touches no WhatsApp.
With a session, `run` connects to WhatsApp: the owner's run.

### Sends from the product

Paths: `src/sender.rs`, `src/main.rs` (`Number`), `src/journal.rs` (`sent`,
`contact`).

The tests play WhatsApp: one send per `message_id`, `unknown` after a cut, what is
refused, the spacing. On a real number, the owner's run: a text, a photo, a document
and a voice note each arrive once and answer `sent`; a `read` turns the ticks blue
on the customer's side.

### Files to the product

Paths: `src/files.rs`, `src/main.rs` (`Sides`), `src/product.rs` (`put`),
`src/journal.rs` (`media`).

The tests play both sides: the order, what is kept and tried again, and what is told
in place of a file. The download itself is only proven on a real number, the owner's
run: a photo, a document and a voice note sent to the number each reach the product,
and `status` ends with `"to_hand_over":0`.

### Linking from the product

Paths: `src/link.rs`, `src/main.rs` (`Device`), `src/journal.rs` (`ending`).

The tests play the device: a link, one nobody scans, an end asked by the product, by
the phone and across a restart. On a real number, the owner's run: the product shows
the QR and `status` goes `linking`, `connecting`, `connected`; an `unlink` takes the
device off the phone, and leaves no `session.sqlite`, on Windows too. The QR's text is
in no log.

### In the background

Paths: `src/background.rs`, `tests/background.rs`, `src/main.rs` (`main`),
`grimstroke.manifest`, `build.rs`.

The tests start the real binary in a directory that is paired and not linked, and end it.
On Windows they also set, read and delete a sign-in value of their own, and look that
the program needs no Visual C++ runtime.
By hand on Windows: after `autostart on`, sign out and in; Task Manager shows
grimstroke, no window stays open, and `status` says `"running":true`. From Windows 11 24H2
on no window shows even for a moment: CI can only show that Windows gives the program no
console.

### On a Windows computer

Paths: `scripts/windows-test.ps1`, README.md § Install on Windows, by hand.

The script does the README's steps with no number and says `PASS` or `FAIL` for each.
CI runs it on every PR. On a laptop, as an ordinary user, copy it there and run
`powershell -ExecutionPolicy Bypass -File windows-test.ps1`: it changes nothing, and says what
to do by hand and which command comes next, up to `-Remove`. It plays the product itself, or
pairs with a real one given `-Address` and `-Code`; then never link a number from that product
during the test. It refuses a computer that already has a grimstroke. A step changed in the
README changes in the script too.

### Link, send and stop

Paths: `src/main.rs` (`cmd_link`, `cmd_send`, `handle_event`), `src/logic.rs`
(`typing_duration`, `is_stop_code`).

The owner's run only, on a number they name: `link` shows a QR and logs the
device once paired; `send self "<text>"` logs the chosen message id, the
server ack with `id_is_chosen`, and the delivery receipt; the phone shows the
message as sent by a linked device. A stop signal writes `stop.json` and exits 4.
