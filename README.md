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

One-shot commands and a foreground `run`, on whatsapp-rust 0.9.0: it links, sends with a
chosen message id, watches receipts and stops on enforcement signals. The test
that matters passed on one send, on 2026-12-21: on a coexistence number, a
grimstroke send produced an echo whose `wamid` carries our id
([the coexistence echo test](docs/references.md#the-coexistence-echo-test)).
Receive
mode writes the number's one-to-one chats to `journal.sqlite` whenever a command
is connected, and `run` hands them to the product it is paired with and
sends what the product asks. The rest of
the [contract](docs/contract.md) comes next (files to the product, and linking from
it), with the daemon shape in
[references](docs/references.md#the-shape-to-grow-into).

```sh
cargo run -- status                       # local session info, no network
cargo run -- wamid wamid.HBgL...          # decode a Cloud API wamid, no network
cargo run -- link                         # link as a device (QR); touches a real number
cargo run -- link --receive               # the same, in receive mode
cargo run -- send self "test"             # send to the "message yourself" chat
cargo run -- pair https://inbox.example <code>   # pair with the product's inbox
cargo run -- run                          # stay connected to WhatsApp and the product
cargo run -- logout                       # unlink and delete the session
```

`--dir <path>` sets where the session, the journal, the pairing, `agent.log`, `agent.lock` and
`stop.json` live (default: the current directory). Exit codes: 0 ok, 1 error, 2 usage,
3 passkey required, 4 stop (an enforcement signal; `stop.json` written, later
connects refused).

## Decisions

- [ADR-0001](docs/adr/0001-whatsapp-rust-as-the-protocol-library.md): whatsapp-rust as the protocol library
- [ADR-0002](docs/adr/0002-kept-apart-from-the-official-channel.md): kept apart from the official channel
- [ADR-0003](docs/adr/0003-receive-mode-one-reader-at-a-time.md): receive mode, one reader at a time

## References

[docs/references.md](docs/references.md): the projects we learn from, the
anti-ban practices, what the prototype found, and the sources.

## Licence

[MIT](LICENSE).
