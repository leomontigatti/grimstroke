# grimstroke

The domain vocabulary of a WhatsApp linked device that sends a product's replies
and can hand it the number's messages. Each entry is the identifier to use in
code; a spoken term is a phrase no identifier carries.

## Sending

**`link`**
Making grimstroke one of the number's linked devices, by QR or pairing code.
Deleting the session file undoes it locally; `logout` also unlinks it on the
phone.
_Avoid_: pair, register, connect, companion

**`message_id`**
The raw WhatsApp id of a reply, picked before it is sent. In coexistence the
echo's `wamid` carries it, which is how a reply is matched to its echo.
_Avoid_: wamid, chosen id

**`wamid`**
Meta's id for a message in a Cloud API webhook: base64 of a struct holding the
chat's phone, a from-me flag and the `message_id`. Its format is undocumented,
so matching on it must degrade gracefully.
_Avoid_: message id

**`stop`**
grimstroke's refusal to use the number after an enforcement signal (a 463 or
475 NACK, a temporary ban, a refused connect, a reach-out timelock): it writes
`stop.json`, exits with code 4, and refuses to connect until a person removes
the file.
_Avoid_: ban, pause, halt, block

## Receiving

**`receive`**
Whether this link also reads the number's one-to-one chats for the product. It is
chosen when linking and lasts as long as the link.
_Avoid_: sync, listen, read mode

**`journal`**
What `receive` has read and the product has not yet taken, kept on the office
computer.
_Avoid_: inbox, queue, cache

## With the product

**`pair`**
Tying this computer to one inbox of the product, with a one-time code. It is not
the `link`, which ties it to the WhatsApp number.
_Avoid_: link, connect, register

## Around grimstroke

**Send agent** _(spoken term)_
grimstroke itself: the program on the office computer that holds the `link`
and sends the product's manual replies. The two speak the
[contract](docs/contract.md).
_Avoid_: bot, client, connector

**Echo** _(spoken term)_
The `smb_message_echoes` webhook event Meta sends the official channel for a
message the business sent from the app or a linked device; for a grimstroke
reply, its `wamid` carries our `message_id`.

**Official channel** _(spoken term)_
The Meta-verified Tech Provider app that runs coexistence and the Cloud API
for a product that has one. grimstroke never names it (ADR-0002); in coexistence
it receives the echo of every `message_id` grimstroke sends.
_Avoid_: the provider's name

**Product** _(spoken term)_
The application whose inbox the business's staff reply from. It picks each
reply's `message_id` and queues replies for grimstroke.
_Avoid_: CRM, app, platform
