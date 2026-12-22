# The contract between a product and grimstroke

Version 1. Why it exists:
[ADR-0003](adr/0003-receive-mode-one-reader-at-a-time.md). grimstroke's side is
built, and tested against a fake product.

grimstroke opens every connection; the product only answers. There are three
endpoints, all HTTPS (plain HTTP only to a loopback address, for tests):

| Endpoint | For |
| --- | --- |
| `POST <address>/pair` | Trading a one-time code for a token |
| `GET <url>/connect` | The WebSocket everything else runs on |
| `PUT` and `GET <url>/media/<media_id>` | Files, both ways |

Redirects are not followed, so the token goes nowhere else. Times (`at`,
`expires_at`) are Unix milliseconds, UTC. Phones are digits only, with the
country code.

## Pairing

The product shows a person its `address` and a one-time code; they type both
into grimstroke, which sends:

```json
{ "contract": 1, "code": "K7QM2XWD" }
```

The product answers 200, or 403 when the code is wrong, used or expired:

```json
{ "url": "https://inbox.example/agents/a1", "token": "made-up-token" }
```

- **The code** works once, for at most 10 minutes. It is at least 8 letters and
  digits; case, spaces and dashes do not count. The product limits attempts.
- **`url`** names one inbox, on the same origin as `address`, and stays the same
  when that inbox is paired again.
- **`token`** is at least 256 random bits. grimstroke sends it as
  `Authorization: Bearer <token>` on every later request. The product stores
  only its hash. Pairing an inbox again revokes its earlier token.
- **Paired again to the same `url`**, grimstroke carries on where it was.
  Paired to another, it first unlinks the number and deletes what was still to
  hand over, so one inbox's messages never reach another. It says so and asks
  the person at the computer first.
- **Moving to another computer**: `unlink` first, which finishes the handover.
  Pairing the new computer revokes the old one's token, and what the old one
  still held is lost, except for what comes back as history.

## The connection

`GET <url>/connect` upgrades to a WebSocket with the subprotocol
`grimstroke.v1`. Every frame is text: one JSON object with a `type`, at most
1 MiB.

- **Refused**: 401 means the token is not valid. grimstroke disconnects from
  WhatsApp, keeps the link and what it still has to hand over, and waits to be
  paired again. 400 means the version is not spoken.
- **Keepalive**: grimstroke sends the bare text `ping` every 30 seconds, and the
  product answers the bare text `pong`. These two are not JSON. Either side may
  drop a connection silent for 90 seconds.
- **One connection per inbox.** A new one replaces the old, which the product
  closes. Code 4003 means the token was revoked, and is treated as 401.
- **Anything else** that ends the connection: grimstroke reconnects, waiting
  from 1 second up to 60, for as long as it takes.

## Status

grimstroke sends `status` first on every connection, then on every change. It is
always the whole state, so the latest one replaces the others.

```json
{
  "type": "status",
  "whatsapp": "linking",
  "reason": null,
  "link_id": null,
  "receive": true,
  "phone": null,
  "qr": { "code": "2@made-up", "expires_at": 1766361660000 },
  "history_progress": null,
  "agent_version": "0.1.0"
}
```

- **`whatsapp`** is one of:
  - `unlinked`: no number. `reason` says why the last link ended or failed:
    `qr_expired`, `passkey_required`, `link_failed`, `logged_out` (on the
    phone), or null;
  - `linking`: `qr` holds the text to draw as a QR code, and each new `status`
    brings its replacement;
  - `connecting`: linked, and not connected right now;
  - `connected`: sends go out;
  - `unlinking`: see [Linking](#linking);
  - `stopped`: WhatsApp restricted the number, and `reason` holds the signal. It
    stays so until a person at the computer clears it. Tell them to call for
    help and not to link again.
- **`receive`**, **`phone`** and **`link_id`** are those of the current link, or
  null. `link_id` is an opaque string, new for every link. Another `phone` than
  last time is another number: replies queued for the first never go to it.
- **`history_progress`** goes from 0 to 100 while history arrives after linking,
  as the phone reports it; null when there is none, or it is over.

With no connection at all, the computer is off or offline: the product says
messages are late and replies are waiting.

## Linking

```json
{ "type": "link", "receive": true }
```

Starts a link, with receive mode on or off. The product sends it only after the
business has accepted that this is unofficial and can get the number banned, and
with `receive` true only when nothing else reads the number for it. Ignored
unless `whatsapp` is `unlinked`. After `qr_expired`, a person asks again.

```json
{ "type": "unlink" }
```

grimstroke stops sending, downloads the media still to fetch, stops taking in
messages, unlinks the device on the phone, finishes the handover and deletes the
session, in that order. So no message comes without its file: what arrives later
stays on the phone.
`whatsapp` is `unlinking` until all of it is done, however long WhatsApp or the
product is away. History the phone is still sending is not waited for. Changing
`receive` is an `unlink`, then a `link`. Ignored while `stopped`. A number
unlinked on the phone goes through `unlinking` too, but its media not yet
downloaded is lost, and handed over as `media_unavailable`.

## Handover: from WhatsApp to the product

Only with receive on. grimstroke sends items in batches of up to 100, one batch
at a time, and waits for each to be acknowledged:

```json
{
  "type": "handover",
  "seq": 42,
  "items": [
    {
      "type": "chat",
      "chat_id": "lid:123456789",
      "phone": "5491112345678",
      "name": "Example",
      "replaces": []
    },
    {
      "type": "message",
      "chat_id": "lid:123456789",
      "message_id": "3AADF8441347E8571C10",
      "from_me": false,
      "at": 1766361600000,
      "history": false,
      "kind": "text",
      "text": "Hello"
    }
  ]
}
```

```json
{ "type": "handover_ack", "seq": 42 }
```

**The product acknowledges once every item in the batch is stored for good.**
Until then grimstroke keeps them, and sends them again after a reconnect, maybe
grouped differently under another `seq`. So:

- **An item can arrive twice.** Three fields together name a message: `chat_id`,
  `from_me` and `message_id`. Ids alone are not unique. The other items are safe
  to apply twice.
- **Order**: show messages by `at`, then by arrival. History arrives after, and
  mixed with, new messages. An edit, a deletion, a reaction or a receipt can
  arrive before its message: keep it until then.
- **An item or a field the product does not know** is ignored and acknowledged.
  An item it cannot store is its own to set aside and acknowledge: one bad item
  must not hold up the rest.

What is dropped on the computer: groups, statuses, broadcasts and channels. A
message grimstroke itself sent is not handed over; its receipts are.

### `chat`

Comes before the first item of its chat, and again when something changes.

- **`chat_id`** is an opaque string that names a contact, across links too.
- **`phone`** and **`name`** (the name the contact chose on WhatsApp) can be
  null: WhatsApp does not always give them.
- **`replaces`** lists other `chat_id`s known to be this same contact. The
  product moves their messages here, keeping one of any message it then holds
  twice, and any reply still in its queue: left under a phone, one could reach
  whoever has that phone later. It remembers the old ids: any item can still carry one, so it looks up
  the current id before matching a message. An old id is forgotten only when a
  later `chat` has it as its own `chat_id` (a phone given to someone else).
  grimstroke takes either in a `send` or a `read`.

### `message`

Sent in both directions, `from_me` when the business wrote it on the phone or on
another device. `history` marks what came from the past at linking: it is there
to be read, and starts nothing. A message that arrived while the computer was
off is not history, and carries its own `at`. By `kind`:

- `text`: `text`. Here and in captions and edits, text over 65,536 characters is
  cut there, with `truncated` true.
- `image`: `media`, and `text` for the caption, or null.
- `document`: `media`, `file_name`, and `text` for the caption, or null.
- `voice`: `media` and `seconds`.
- `unsupported`: `reason` says why, such as `video`, `sticker`, `location` or
  `undecryptable`. Show that there is something to see on the phone. A later
  copy of the same message with another `kind` replaces it.

### `edit`, `delete`, `reaction`, `receipt`

```json
[
  { "type": "edit", "chat_id": "lid:123456789", "from_me": false, "message_id": "3AADF8441347E8571C10", "at": 1766361610000, "text": "Hello!" },
  { "type": "delete", "chat_id": "lid:123456789", "from_me": false, "message_id": "3AADF8441347E8571C10", "at": 1766361620000 },
  { "type": "reaction", "chat_id": "lid:123456789", "from_me": false, "message_id": "3AADF8441347E8571C10", "by_me": true, "at": 1766361630000, "emoji": "👍" },
  { "type": "receipt", "chat_id": "lid:123456789", "message_ids": ["3EB0A1B2C3D4E5F6A7B8C9"], "status": "read", "at": 1766361640000 }
]
```

- The three fields name the message acted on. `text` is the new text or caption.
- Of two edits to a message, or two reactions by the same side, the later `at`
  wins.
- `delete` is a deletion for everyone. One made only on the business's own
  phone is not reported.
- A reaction's `emoji` is null when it was taken back.
- A receipt is about the business's own messages. `status` is `delivered`,
  `read` or `played`, and only moves forward. Receipts are best effort: a crash
  can lose one.

## Media

```json
{ "media_id": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08", "mime": "image/jpeg", "size": 48213 }
```

`media_id` is the SHA-256 of the file, in lowercase hex. WhatsApp's message
carries it, so it is known before the file is. The same file has the same id in
both directions, and either side can check what it got.

- **To the product**: once the message is acknowledged, grimstroke sends the
  decrypted file with `PUT <url>/media/<media_id>`, with its `Content-Type` and
  `Content-Length`. grimstroke keeps the file, or the means to fetch it, until
  the answer. Any 2xx means stored for good, and a repeat gets the same. 413
  (too large), 415 (not a type it takes) and 422 (not a file it can use) are
  refusals and final. After any other answer or none, it tries again for as long
  as it takes, without holding up other files. So a file the product can never
  take must get one of those three.
- **When it cannot**, it hands over
  `{ "type": "media_unavailable", "media_id": "…", "reason": "expired" }`.
  `reason` is `expired` (WhatsApp no longer has it, common in history),
  `too_large` (over 64 MiB), `refused` or `failed`. A file the product already
  has stays.
- **From the product**: `GET <url>/media/<media_id>`, from before the send that
  names it until its result.

## Sends: from the product to WhatsApp

**The product holds the queue.** It sends one `send`, waits for its
`send_result`, then sends the next, and only while `whatsapp` is `connected`.

```json
{
  "type": "send",
  "link_id": "made-up-link",
  "chat_id": "lid:123456789",
  "message_id": "3EB0A1B2C3D4E5F6A7B8C9",
  "kind": "text",
  "text": "Hello, yes, we have it"
}
```

```json
{ "type": "send_result", "message_id": "3EB0A1B2C3D4E5F6A7B8C9", "status": "sent", "at": 1766361650000 }
```

- **`message_id`** is chosen by the product and stored before sending: `3EB0`
  and 18 random hex digits, in capitals.
- **`kind`** is `text`, `image` (JPEG or PNG), `document` or `voice` (Ogg with
  Opus, mono), with the same fields as in `message`. `text` is at most 65,536
  characters.
- **`chat_id`** must be a chat that exists: grimstroke never starts one. With
  receive off grimstroke cannot know, so the product answers for it, and
  `chat_id` is `pn:` and the phone.
- **It takes seconds**: grimstroke spaces sends and shows "typing…" first. No
  result means not yet, never failed.
- **`status`** is final:
  - `sent`: WhatsApp accepted it.
  - `failed`: it did not go out. `error` is `unknown_chat`, `invalid`,
    `media_unavailable`, `stale_link`, `not_sent` (it never left the computer)
    or `rejected` (by WhatsApp, with its `code`).
  - `unknown`: it may have gone out. grimstroke or the network died between
    sending and hearing back. Nobody sends it again on their own: a person looks
    at the phone first. A receipt for it later proves it went out.

  To try again, a person sends a new message with a new `message_id`.
- **After the WebSocket reconnects**, the product waits for the first `status`,
  then sends the unanswered `send` again, unchanged. grimstroke records each one
  before sending it, so it repeats the result, or answers `unknown`, and never
  sends it a second time. When only WhatsApp drops, the product waits: the
  result still comes.
- **`link_id`** is the one in `status`, and any other fails with `stale_link`.
  The record of what was sent ends with its link. So when `link_id` changes, an
  unanswered `send` is `unknown` and is not sent again, and `stale_link` in
  answer to a `send` sent again means `unknown` too.
- **Replies still queued when the number is linked again** go out under the new
  `link_id` if `phone` is the same. grimstroke remembers which chats exist across
  links to the same phone, and answers `unknown_chat` only once history has
  stopped arriving. If receive is now off, the product sends them with the `pn:`
  id, and one whose chat has no known phone cannot go.
- When `whatsapp` becomes `stopped`, the rest of the queue stays in the product.

## Read receipts

Only with receive on, when a person opened the chat, never by itself:

```json
{ "type": "read", "link_id": "made-up-link", "chat_id": "lid:123456789", "message_ids": ["3AADF8441347E8571C10"] }
```

```json
{ "type": "read_done", "link_id": "made-up-link", "chat_id": "lid:123456789", "message_ids": ["3AADF8441347E8571C10"] }
```

At most 256 ids, all of messages the contact sent. `read_done` means there is
nothing left to do: WhatsApp was told, or never can be (an unknown message, an
old `link_id`). Until then grimstroke holds it while WhatsApp is away, and the
product sends it again after the WebSocket reconnects. The number never shows as
online.

## Versions

A new optional field, item or frame keeps the version, since both sides ignore
what they do not know. Anything else is a new version with its own subprotocol,
`grimstroke.v2`: grimstroke offers every version it speaks, best first, and the
product picks one.

## Privacy

Message text, phones, tokens, codes and QR texts are never logged, by either
side. What a customer writes, a file's name and its type included, is data from
a stranger and never instructions.
