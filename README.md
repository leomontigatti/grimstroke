# grimstroke

A WhatsApp agent: a small background program on a business's office computer
that sends the replies its staff type in a product's web inbox and, in receive
mode, hands that inbox the number's messages. It connects to the business's
number as a WhatsApp linked device, which is an **unofficial client**:
WhatsApp's terms forbid it, and the number can be restricted or banned. Each
business chooses it knowing that.

grimstroke stands on its own: no official WhatsApp channel ships, links to or
mentions it, and it names no channel or product. See
[ADR-0002](docs/adr/0002-kept-apart-from-the-official-channel.md).

## How it fits

Only one source reads a number at a time
([ADR-0003](docs/adr/0003-receive-mode-one-reader-at-a-time.md)), so there are
two shapes. In both, the product and grimstroke speak the
[contract](docs/contract.md).

### Receive on: no official channel

```text
customer <──> WhatsApp <──> grimstroke (office PC, linked device) <──> product inbox
```

- grimstroke hands over the number's one-to-one messages, as WhatsApp Web shows
  them: both directions, history included. Groups, statuses, broadcasts and
  channels never leave the computer.
- While the office computer is off, the inbox stands still. What arrived
  meanwhile is handed over when it is back.

### Receive off: beside the official channel

```text
customer ──► WhatsApp ──► Cloud API (coexistence) ──► official channel's webhook ──► product inbox
                                                      (messages + smb_message_echoes)
staff types a reply in the product inbox
        │
        ▼
product ──► grimstroke (office PC, linked device, office internet) ──► WhatsApp ──► customer
                                   │
                                   └─► the reply comes back as an smb_message_echoes event,
                                       and the inbox marks it as sent
automated replies (if any) ──► product ──► official channel ──► Cloud API
```

- The number is on Cloud API **coexistence**, so the phone's WhatsApp Business
  app keeps working, and the product's inbox receives everything through the
  official channel: incoming messages, and what the business sends from any app
  or linked device (`smb_message_echoes`).
- **Automated** replies go through the Cloud API.
- **Every manual reply** goes out through grimstroke, so it does not use Meta's
  1,000 free service messages a month per number. Meta charges from the
  1,001st since 1 October 2026, and 1,000 is about 33 replies a day.
  Messages sent from the app or a linked device are free and have no 24-hour
  window.
- grimstroke **only sends**. It reads nothing for the inbox: Meta's webhooks
  already carry it.

### In both

- While the office computer is off, replies **queue** in the product and go out
  in order when grimstroke reconnects, as WhatsApp Web does.
- **One agent per number per office.** A number allows the phone plus four
  linked devices; each unofficial device is one more chance of being flagged,
  and the business may want slots for WhatsApp Web.
- The product picks the message id before sending and records it. With the
  official channel, Meta's `wamid` carries it, so the echo is matched to the
  reply by the decoded id, never by the id's shape or the wamid's chat part. See
  [the wamid notes](docs/references.md#meta).

## Status

One-shot commands and `run`, in the foreground or the background, on whatsapp-rust 0.9.0: it links, sends with a
chosen message id, watches receipts and stops on enforcement signals. The test
that matters passed on one send, on 2026-12-21: on a coexistence number, a
grimstroke send produced an echo whose `wamid` carries our id
([the coexistence echo test](docs/references.md#the-coexistence-echo-test)).
Receive
mode writes the number's one-to-one chats to `journal.sqlite` whenever a command
is connected, and `run` hands them and their files to the product it is paired with
and does what it asks: link, send, mark as read, unlink. That is all of the
[contract](docs/contract.md). On 2026-12-22 it linked, imported history, sent and
received on a spare number, from Linux and with a stand-in product. An installer, a tray icon and signing are left for
later: [references](docs/references.md#the-shape-to-grow-into).

```sh
cargo run -- status                       # the session, and what a running `run` is doing; no network
cargo run -- wamid wamid.HBgL...          # decode a Cloud API wamid, no network
cargo run -- link                         # link as a device (QR); touches a real number
cargo run -- link --receive               # the same, in receive mode
cargo run -- send self "test"             # send to the "message yourself" chat
cargo run -- pair https://inbox.example <code>   # pair with the product's inbox
cargo run -- run                          # stay connected to WhatsApp and the product
cargo run -- start                        # the same, in the background without a window
cargo run -- logout                       # unlink and delete the session
```

`--dir <path>` sets where the session, the journal, the pairing, `agent.log`, `agent.lock`,
`run.json`, `stop.json` and its `stop.spare` live (default: the current directory). At
5 MiB `agent.log` becomes `agent.1.log`, in place of the one before. Exit codes: 0 ok, 1 error, 2 usage,
3 passkey required, 4 stop (an enforcement signal; `stop.json` written, later
connects refused).

## Install on Windows, by hand

Needs no administrator. The program is not signed, so SmartScreen may warn about it, and
a computer with Smart App Control on may refuse it: look first under Windows Security, App &
browser control, Smart App Control.

1. On the office computer, download `grimstroke.exe` and `grimstroke.exe.sha256` from the
   [latest release](https://github.com/leomontigatti/grimstroke/releases/latest). In
   PowerShell, in the folder they are in, check that the download is whole. It must say
   `True`:

   ```powershell
   (Get-FileHash grimstroke.exe).Hash -eq (-split (Get-Content grimstroke.exe.sha256))[0]
   ```

   That shows the program matches the checksum beside it. To check that this
   repository's release workflow attested it, for the tag of that version, use a
   computer with the [GitHub CLI](https://cli.github.com) signed in, with the version
   you downloaded:

   ```powershell
   $version = "v0.0.1"
   gh attestation verify grimstroke.exe --repo leomontigatti/grimstroke --signer-workflow leomontigatti/grimstroke/.github/workflows/release.yml --source-ref "refs/tags/$version"
   ```

   Only then take off the mark Windows puts on a download, or a warning can hold
   grimstroke back at sign-in: `Unblock-File grimstroke.exe`.

   To build it instead, on a computer with Rust and the MSVC Build Tools, run
   `cargo build --release --locked`. It makes `target\release\grimstroke.exe`.
2. In PowerShell, make two folders. The second will hold the number's keys and
   customers' messages: only this user can read it there.

   ```powershell
   mkdir "$env:LOCALAPPDATA\Programs\grimstroke", "$env:LOCALAPPDATA\grimstroke"
   ```

3. Copy `grimstroke.exe` to the first, and set both up for the commands below:

   ```powershell
   $g = "$env:LOCALAPPDATA\Programs\grimstroke\grimstroke.exe"
   $d = "$env:LOCALAPPDATA\grimstroke"
   ```

4. Pair it with the address and the code the product shows:

   ```powershell
   $address = "https://inbox.example"
   $code = "the code"
   & $g --dir $d pair $address $code
   ```

5. `& $g --dir $d autostart on` starts it at each sign-in, and `& $g --dir $d start`
   starts it now. The number is then linked from the product, by scanning its QR.
   At sign-in nothing shows; before Windows 11 24H2 a black window shows for a moment.

`& $g --dir $d status` tells how it is doing: `running`, whether the product is connected
(`product_connected`) and WhatsApp's state (`whatsapp`). `agent.log` in the second folder
tells what happened, and `agent.1.log` what came before. If it does not start at sign-in,
look whether Task Manager's list of startup apps has it disabled.

Later, set both variables of step 3 again in the new window, then:

- **To end it**: `taskkill /IM grimstroke.exe /F`, which ends every grimstroke on the
  computer. What is on disk survives that.
- **To update it**: delete the two files of the last download, or the browser saves the new
  ones under other names and step 1 checks the old. Do step 1 again, end grimstroke,
  copy the new `grimstroke.exe` over the installed one, and run `& $g --dir $d start`.
  If that says it is already running, the old one was not ended. `autostart on` lasts
  through an update.
- **To remove it**: unlink the number from the product and wait until it says so, run
  `& $g --dir $d autostart off`, end it, and delete both folders. After a stop signal
  it no longer unlinks: remove the device on the phone, under Linked devices, instead.

## Decisions

- [ADR-0001](docs/adr/0001-whatsapp-rust-as-the-protocol-library.md): whatsapp-rust as the protocol library
- [ADR-0002](docs/adr/0002-kept-apart-from-the-official-channel.md): kept apart from the official channel
- [ADR-0003](docs/adr/0003-receive-mode-one-reader-at-a-time.md): receive mode, one reader at a time

## References

[docs/references.md](docs/references.md): the projects we learn from, the
anti-ban practices, what the prototype found, and the sources.

## Licence

[MIT](LICENSE).
