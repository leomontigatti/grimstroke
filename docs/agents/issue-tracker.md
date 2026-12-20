# Issue tracker: GitHub issues

Issues, PRDs and wayfinding maps live in GitHub issues on
[`leomontigatti/grimstroke`](https://github.com/leomontigatti/grimstroke/issues),
reached with `gh`. `#N` is an issue or a pull request of that repo. The
repository is public: an issue or comment never names the official channel, a
product, the business, a customer or a real number (ADR-0002).

## Conventions

- **Bodies and comments go through `--body-file`**, so the text never reaches
  the shell, and a comment opens with the agent note of the `pr` skill.
- **Infer nothing from the title alone.** An issue's body is read with
  `gh issue view <n>`, its comments with `gh issue view <n> --comments`; read
  both before any issue work.

The operations:

- **Create**: `gh issue create --title "..." --body-file <file> --label "..."`,
  with `--parent <PRD>` for a native sub-issue.
- **Read**: as above. For a closed issue also read `stateReason`:
  `gh issue view <n> --json number,title,state,stateReason,closedAt,comments`.
- **Find**: `gh issue list --search "<words>" --state all`.
- **Comment**: `gh issue comment <n> --body-file <file>`.
- **Labels**: `gh issue edit <n> --add-label "..."` and `--remove-label "..."`.
- **Start**: `gh issue edit <n> --add-assignee @me`; an issue already assigned
  to someone else is theirs.
- **Open the PR**: its body's closing line is `Closes #N`, one line per issue.
- **Close**: see [Closing an issue](#closing-an-issue).

## Labels

The label list is [`.github/labels.json`](../../.github/labels.json). A new
label is added there first, with its description, then pushed with
`python3 -I scripts/sync-labels.py`.

| Role                      | On GitHub                                           | Meaning                                                           |
| ------------------------- | --------------------------------------------------- | ----------------------------------------------------------------- |
| needs triage              | label `needs-triage`                                | The owner needs to evaluate this issue                            |
| needs information         | label `question`, assigned to the owner             | Not specified enough to act on; a person has to decide first      |
| work an agent may pick up | label `ready-for-agent`                             | Says what to build and how to tell it is built: a state, no trigger |
| work for a human          | label `ready-for-human`, assigned to the owner      | Needs a human: a decision, or a run on a real number              |
| will not be done          | none: close it                                      | Close as not planned with a `Closure:` comment                    |

Triage also sets one `priority:*` label (`urgent`, `next`, `later`, `parked`,
described in `labels.json`) and at least one type label (`bug`,
`enhancement`, `refactor`, `chore`, `question`), and removes `needs-triage`. A
parked issue carries a comment naming what wakes it.

Blocking is GitHub's native relation: `gh issue edit <ticket> --add-blocked-by <other>`.
An issue's open blockers:
`gh issue view <n> --json blockedBy --jq '[.blockedBy.nodes[] | select(.state == "OPEN") | .number]'`.

## Closing an issue

Closing means a decision was made, not that code changed.

| Outcome             | How to close                                                     | Closing comment                                    |
| ------------------- | ---------------------------------------------------------------- | -------------------------------------------------- |
| **Built**           | a merged PR whose body says `Closes #N`, or `--reason completed` | none needed: the merged PR is the evidence         |
| **Deferred**        | `gh issue close <n> --reason "not planned"`                      | **required**: `Closure: deferred to #<number>`     |
| **Decided against** | `gh issue close <n> --reason "not planned"`                      | **required**: `Closure: decided against — <why>`   |
| **Out of scope**    | `gh issue close <n> --reason "not planned"`                      | **required**: `Closure: out of scope — <why>`      |
| **Duplicate**       | `gh issue close <n> --duplicate-of <number>`                     | none needed                                        |

A merged PR with `Closes #N` closes the issue. A built issue whose PR did not
say so is closed by hand with `--reason completed`.

## Ticket operations

- **The PRD** is an issue labelled `ready-for-agent`, a priority and its type.
- **Tickets** are native sub-issues of the PRD, one level deep, created in the
  order they will be implemented with `gh issue create ... --parent <PRD>`,
  each with the PRD's priority and type plus `ready-for-agent`. Its open ones:
  `gh issue view <PRD> --json subIssues --jq '.subIssues.nodes[] | select(.state == "OPEN") | .number'`.
- **Test seams**: each ticket has a `## Test seams` section after its
  acceptance criteria, from the PRD's Testing Decisions.
- **Do not close or edit the PRD** from a ticket session.

## PRD workflow

- The PRD is filed per [Ticket operations](#ticket-operations).
- **Testing Decisions names the test seams**: the public interfaces the
  behaviour is tested through (a pure function in `src/logic.rs`, a command's
  observable output). The `tdd` skill tests only at seams agreed here.
- A ticket that needs a run on a real number says so, and that run is the
  owner's (`ready-for-human`).

## Wayfinding operations

- **The map** is an issue labelled `wayfinder:map`. **Tickets** are native
  sub-issues of it, each labelled `wayfinder:<type>` (`research`, `prototype`,
  `grilling`, `task`).
- **The frontier** is the open, unassigned, unblocked children of the map.
- **Claiming** is `gh issue edit <ticket> --add-assignee @me`, before any work.

## Research tickets

A research ticket is resolved by the shared `research` agent, with the
ticket's question and [research.md](research.md). The session posts the
findings as a comment on the ticket, which is its resolution.
