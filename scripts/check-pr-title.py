#!/usr/bin/env python3
"""Fail unless a PR title is a conventional commit with an English subject.

PRs are squash-merged, so the title lands on `main` as the commit subject.

Usage: python3 -I scripts/check-pr-title.py "<title>", or with PR_TITLE set and
no argument, which is how the workflow passes it: the title is the PR author's
text and never goes into a `run:` block. Dependabot's PRs (PR_AUTHOR
dependabot[bot]) may start the subject with "Bump".
"""

import os
import re
import sys

TYPES = ("build", "chore", "ci", "docs", "feat", "fix", "perf", "refactor", "revert", "test")
PATTERN = re.compile(rf"(?:{'|'.join(TYPES)})(?:\([a-z0-9-]+\))?!?: (?P<subject>\S.*)")
MAX_LENGTH = 100
# Spanish words that do not double as English ones in a subject: a heuristic for
# a title written in Spanish, nothing finer. Text in backticks is not checked.
SPANISH = {"el", "los", "las", "del", "que", "para", "con", "una", "por", "sin", "desde", "entre",
           "agregar", "corregir", "arreglar", "cambiar"}
EXAMPLE = "feat(send): stop on a 475 nack"

title = (sys.argv[1] if len(sys.argv) > 1 else os.environ.get("PR_TITLE", "")).strip()
from_dependabot = os.environ.get("PR_AUTHOR") == "dependabot[bot]"
error = "::error::" if os.environ.get("GITHUB_ACTIONS") == "true" else ""
problems = []

match = PATTERN.fullmatch(title)
if not match:
    problems.append(f"not a conventional commit: `type(scope): subject`, type one of {', '.join(TYPES)}")
else:
    subject = match["subject"]
    if subject[0].isupper() and not (from_dependabot and subject.startswith("Bump ")):
        problems.append("the subject starts lowercase")
    if subject.endswith("."):
        problems.append("the subject has no trailing period")
    words = set(re.findall(r"[a-záéíóúñ]+", re.sub(r"`[^`]*`", " ", subject).lower()))
    if spanish := sorted(words & SPANISH):
        problems.append(f"the subject is English (matched {', '.join(spanish)})")
if len(title) > MAX_LENGTH:
    problems.append(f"at most {MAX_LENGTH} characters (has {len(title)})")

if problems:
    print(f"{error}PR title: {title!r}", file=sys.stderr)
    for problem in problems:
        print(f"  - {problem}", file=sys.stderr)
    print(f"  accepted, for example: {EXAMPLE!r}", file=sys.stderr)
    sys.exit(1)
print(f"PR title OK: {title}")
