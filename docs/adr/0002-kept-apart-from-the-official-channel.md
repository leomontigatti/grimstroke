# ADR-0002: Kept apart from the official channel

Accepted, 2026-12-20. Revised the same day, when the repository went public.

Governs: the whole repository; `src/` names no official channel, product or
business.

## Context

The products grimstroke serves also reach WhatsApp through an **official
channel**: a verified Meta business and Tech Provider whose app runs Embedded
Signup, coexistence and the Cloud API. That channel's code and site are public.

WhatsApp's Business Terms forbid creating "software or APIs that function
substantially the same as our Business Services and offer them for use by
third parties in an unauthorized manner". If Meta tied an unofficial client to
the verified business, it could revoke the app, and the official channel would
stop for every customer.

grimstroke was first kept apart by being private. A private repository on
GitHub Free spends CI minutes, and macOS and Windows runners use them up
fast, while grimstroke has to be tested on both (ADR-0001). So it is public.

## Decision

- The separation holds in both directions:
  - the official channel's code, site and docs, and the products' public
    repositories, never mention, link to or ship grimstroke;
  - grimstroke never names the official channel, the products or the business
    behind them. Here they are "the official channel", "the product" and "the
    business", nothing more.
- The official channel stays as it is: official only (Cloud API and
  coexistence).
- The products hand replies to grimstroke through their own integration; the
  contract between a product and grimstroke is defined here, not in the
  official channel.
- Public Meta and WhatsApp documentation may be linked; it ties grimstroke to
  nobody.

## Consequences

- A coexistence number with grimstroke linked is still tied to the verified
  app. A ban on that number ends its coexistence connection too. The owner
  accepts this per customer.
- Each customer is told in plain words that this is unofficial and can get the
  number banned, and agrees before linking.
- A change that would name the official channel, a product, the business, a
  customer or a real number is refused in review (`docs/agents/review.md`).
