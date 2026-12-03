#!/usr/bin/env python3
"""Rewrite the GUI's compiled-in palette references to the runtime accessors.

The palette used to be 17 `pub const Color32` in `crates/ebbtop-gui/src/widgets.rs`,
read as `w::TEXT` at ~140 sites (and bare `TEXT` inside `widgets.rs` itself).
Themes made them runtime values, read through `w::text()` and friends.

This script is the whole call-site change, kept mechanical on purpose: if the
theme branch is rebased over another lane that edited `app.rs`, drop the
"scripted rewrite" commit and re-run

    python3 scripts/palette_accessors.py

from the repository root. It is idempotent: a second run rewrites nothing and
exits 0.

Usage:
    python3 scripts/palette_accessors.py [--check]

    --check   exit 1 if any file would change (for a CI or pre-commit guard)
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "crates" / "ebbtop-gui" / "src"

# constant -> accessor. Ordered longest-first so BAR_RULE_COLOR is never seen
# as BAR; the \b boundary below already prevents that, this is belt and braces.
ACCESSORS: list[tuple[str, str]] = [
    ("BAR_RULE_COLOR", "bar_rule_color"),
    ("SELECTION_TEXT", "selection_text"),
    ("SELECTION", "selection"),
    ("BOX", "box_fill"),
    ("ACCENT", "accent"),
    ("TEXT", "text"),
    ("LINE", "line"),
    ("DIM", "dim"),
    ("WARN", "warn"),
    ("BAD", "bad"),
    ("DISK", "disk"),
    ("MEM", "mem"),
    ("GPU", "gpu"),
    ("CPU", "cpu"),
    ("BAR", "bar"),
    ("OK", "ok"),
    ("RX", "rx"),
    ("TX", "tx"),
    ("BG", "bg"),
]

NAMES = "|".join(name for name, _ in ACCESSORS)
TO_ACCESSOR = dict(ACCESSORS)

# `w::TEXT` in every module that aliases the widgets module as `w`.
QUALIFIED = re.compile(rf"\bw::({NAMES})\b(?!\s*\()")
# Bare `TEXT` inside widgets.rs itself. `(?<!:)` keeps `something::TEXT`
# (there is none today) and the accessors' own module path out of it.
BARE = re.compile(rf"(?<!:)\b({NAMES})\b(?!\s*\()")

# A line that defines or re-exports a palette constant is left alone: the
# definitions are deleted by hand as part of the theme commit.
DEFINITION = re.compile(rf"\bconst\s+({NAMES})\s*:")


def code_part(line: str) -> int:
    """Index where the code of `line` ends (start of a `//` comment outside a
    string literal), or len(line). Doc comments are prose and stay as written."""
    in_str = False
    escaped = False
    i = 0
    while i < len(line):
        ch = line[i]
        if in_str:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_str = False
        elif ch == '"':
            in_str = True
        elif ch == "/" and line[i : i + 2] == "//":
            return i
        i += 1
    return len(line)


def rewrite_line(line: str, bare: bool) -> tuple[str, int]:
    cut = code_part(line)
    code, rest = line[:cut], line[cut:]
    # Do not touch identifiers inside string literals (there are none today,
    # but a future fixture could hold "TEXT").
    parts = code.split('"')
    hits = 0
    pattern = BARE if bare else QUALIFIED

    def sub(m: re.Match[str]) -> str:
        nonlocal hits
        hits += 1
        name = m.group(1)
        prefix = "" if bare else "w::"
        return f"{prefix}{TO_ACCESSOR[name]}()"

    for i in range(0, len(parts), 2):
        parts[i] = pattern.sub(sub, parts[i])
    return '"'.join(parts) + rest, hits


# The compatibility block the theme commit leaves behind so the call sites
# compile before this script runs: from its header comment through the last
# alias. Removed by the same pass that rewrites the call sites, so re-running
# after a rebase reproduces the exact same tree.
ALIAS_BLOCK = re.compile(
    r"// The palette is one value now[^\n]*\n(?:[^\n]*\n)*?"
    r"pub const BAR_RULE_COLOR: Color32 = [^;]*;\n(?:\n)?"
)


def main(argv: list[str]) -> int:
    check = "--check" in argv
    changed: list[Path] = []
    total = 0
    for path in sorted(SRC.rglob("*.rs")):
        bare = path.name == "widgets.rs"
        text = path.read_text(encoding="utf-8")
        aliases_removed = False
        if bare:
            stripped = ALIAS_BLOCK.sub("", text)
            if stripped != text:
                text = stripped
                aliases_removed = True
        out: list[str] = []
        hits = 0
        for line in text.splitlines(keepends=True):
            if DEFINITION.search(line):
                out.append(line)
                continue
            new, n = rewrite_line(line, bare)
            hits += n
            out.append(new)
        if hits or aliases_removed:
            total += hits
            changed.append(path)
            if not check:
                path.write_text("".join(out), encoding="utf-8")
            note = f"{hits} reference(s)"
            if aliases_removed:
                note += " and the compatibility const block"
            print(f"{path.relative_to(ROOT)}: {note}")
    print(f"{'would change' if check else 'rewrote'} {total} reference(s) in {len(changed)} file(s)")
    return 1 if (check and changed) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
