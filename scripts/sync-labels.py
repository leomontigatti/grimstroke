#!/usr/bin/env python3
"""Create or update the GitHub labels in .github/labels.json (idempotent; needs gh).

Usage: python3 -I scripts/sync-labels.py
"""

import json
import pathlib
import subprocess

labels = json.loads((pathlib.Path(__file__).resolve().parent.parent / ".github" / "labels.json").read_text())
for group in labels["groups"].values():
    for label in group:
        subprocess.run(["gh", "label", "create", label["name"], "--color", label["color"],
                        "--description", label["description"], "--force"], check=True)
