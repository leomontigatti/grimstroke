# Pull requests

What grimstroke adds to the shared `pr` and `babysit-pr` skills, which hold
the body template, the title rule, stacking and the babysit loop.

PRs are squash-merged, so the title becomes the commit subject. Title, subject
and body are English. Check a title before `gh pr create`:

```sh
python3 -I scripts/check-pr-title.py "<title>"
```

CI runs the same check (`pr-title`) on every PR, with the script as `main` has
it. A PR body never names the official channel, a product, the business or a
customer (ADR-0002); this repository is public.

## Base branch

- A PR targets `main`, unless it is a layer of a stack.
- The checks a PR needs green: `checks`, `test (windows-latest)`,
  `test (macos-latest)`, `actions-gate`, `pr-title` and `review-record`.
- Merging is the owner's, except the `docs/`-only PRs the **Merging** bullet
  of [AGENTS.md](../../AGENTS.md) grants the agent.
