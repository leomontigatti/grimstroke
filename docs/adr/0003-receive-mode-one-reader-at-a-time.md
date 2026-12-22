# ADR-0003: Receive mode, one reader at a time

Accepted, 2026-12-21.

A product without the official channel has nothing to read the number for it, so
grimstroke can now read as well as send, chosen per link. Only one source reads a
number at a time, because telling two readers' copies apart is not reliable.

Governs: `docs/contract.md`, `src/main.rs`, `src/logic.rs`.

## Context

grimstroke was built send-only: the official channel read the number, and the
product got its messages from there. A product without the official channel has
no reader, and needs grimstroke to read too, as WhatsApp Web does.

## Decision

- **Receive mode is on or off per link**, chosen when the number is linked and
  changed only by linking again. Off is the send-only behaviour, and nothing
  incoming is handed over.
- **Only one source reads a number at a time.** With the official channel
  connected, receive stays off. Moving a number to the official channel's
  coexistence unlinks every device anyway, so that is when it is relinked with
  receive off.
- **Only one-to-one chats leave the computer.** Groups, statuses, broadcasts and
  channels are dropped there. WhatsApp's keys never leave it either.
- **A message leaves grimstroke's disk only once the product has it**, unless a
  person pairs the computer with another inbox: then it is deleted, so that one
  business's messages never reach another. It is
  written to disk before WhatsApp is told it arrived, and handed over again
  until the product acknowledges it. A product that is away for hours delays
  messages and never stalls WhatsApp's own connection.
- **A send whose outcome is not known is never repeated by a machine.** After a
  crash between sending and hearing back, nothing proves whether the customer
  got it, so the product is told `unknown` and a person looks.
- History and the offline backlog are handed over to be read. grimstroke never
  sends because of them.
- The product and grimstroke speak the versioned [contract](../contract.md),
  over a connection grimstroke opens, so the office network needs no changes.

## Considered options

- **Two readers, with duplicates removed**: matching a message across them
  rests on the undocumented format of Meta's `wamid`.
- **Telling WhatsApp a message arrived only after the product has it**: the
  library waits on that step before it reads anything else, so a product that
  is down would stall the number's connection.
- **A linked device on a server**: data-centre addresses are reported to get
  numbers banned.

## Consequences

- With receive on, the computer holds customers' messages until the product
  takes them. The state directory is as private as the session file.
- While the computer is off, nothing is read. WhatsApp holds the backlog and
  hands it over on reconnect.
- The library holds back WhatsApp's acknowledgement for ordinary messages only.
  A crash at the wrong moment can lose a receipt, or a message that failed to
  decrypt and was asked for again from the phone. History has its own hook, and
  grimstroke has to keep each notification until its messages are on disk.
- A computer that dies takes with it what the product had not yet taken.
