# Issue tracker: GitHub issues

Issues and PRDs live in GitHub issues on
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
- **Block**: GitHub's native relation, `gh issue edit <ticket> --add-blocked-by <other>`.
  An issue's open blockers:
  `gh issue view <n> --json blockedBy --jq '[.blockedBy.nodes[] | select(.state == "OPEN") | .number]'`.
- **Close**: see [Closing an issue](#closing-an-issue).

## Labels

The labels, what each means and how triage uses them are shared:
`~/.agents/workflow/labels/README.md`. grimstroke has no extras. Sync the repo
with `python3 -I ~/.agents/workflow/labels/sync.py` (`--dry-run` for the plan).

- **`priority:urgent`** here: the business's number is at risk of a
  restriction or ban, sends fail on a customer's machine, or the public repo
  holds a secret, a real number or a name ADR-0002 keeps out of it.
- **A race or edge case** found in review and left unguarded is
  `priority:later`, unless it can put the number at risk, which makes it
  `priority:urgent`.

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

- **The PRD** is an issue labelled with a priority and its type.
- **Tickets** are native sub-issues of the PRD, one level deep, created in the
  order they will be implemented with `gh issue create ... --parent <PRD>`,
  each with the PRD's priority and type. Its open ones:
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
  owner's: that ticket is assigned to the owner.
