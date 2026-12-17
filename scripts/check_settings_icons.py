#!/usr/bin/env python3
"""Guard settings icon mapping in crates/app/ui/main.slint.

Rules:
- every SettingsCard must explicitly set `icon: SettingsIconKind.<kind>`
  (the component default is only a Slint initializer, not a fallback);
- no two SettingsCard instances may reuse the same icon;
- every SettingsIconKind variant must have a SettingsIconView definition and
  every referenced kind must exist in the enum.
"""
from __future__ import annotations

import collections
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SLINT = ROOT / "crates/app/ui/main.slint"


def main() -> int:
    text = SLINT.read_text(encoding="utf-8")
    m = re.search(r"enum SettingsIconKind\s*\{(.*?)\}", text, re.S)
    if not m:
        print("FAIL: enum SettingsIconKind not found", file=sys.stderr)
        return 1
    variants = []
    for raw in m.group(1).splitlines():
        line = raw.split("//", 1)[0].strip().rstrip(",")
        if line:
            variants.append(line)
    defined = set(
        re.findall(
            r"if root\.kind == SettingsIconKind\.(\w+) : (?:Path|Text)",
            text,
        )
    )
    errors = []
    missing_def = sorted(set(variants) - defined)
    unknown_def = sorted(defined - set(variants))
    if missing_def:
        errors.append(f"enum variants without icon definition: {missing_def}")
    if unknown_def:
        errors.append(f"icon definitions not in enum: {unknown_def}")

    lines = text.splitlines()
    cards = []
    i = 0
    while i < len(lines):
        if re.search(r"\bSettingsCard\s*\{", lines[i]):
            start = i + 1
            title = None
            icon = None
            for j in range(i + 1, min(len(lines), i + 18)):
                if title is None:
                    mt = re.search(r'title:\s*Lang\.t\("[^"]*",\s*"([^"]*)"', lines[j])
                    if mt:
                        title = mt.group(1)
                mi = re.search(r"icon:\s*SettingsIconKind\.(\w+)", lines[j])
                if mi:
                    icon = mi.group(1)
                if title and icon:
                    break
            cards.append((start, title or "<dynamic/unknown>", icon))
        i += 1
    if not cards:
        errors.append("no SettingsCard instances found")
    for line, title, icon in cards:
        if not icon:
            errors.append(f"SettingsCard at line {line} ({title}) is missing explicit icon")
        elif icon not in defined:
            errors.append(f"SettingsCard at line {line} ({title}) uses undefined icon {icon}")
    counts = collections.Counter(icon for _, _, icon in cards if icon)
    dups = {k: v for k, v in counts.items() if v > 1}
    if dups:
        errors.append(f"duplicate SettingsCard icons: {dups}")
    if errors:
        for e in errors:
            print(f"FAIL: {e}", file=sys.stderr)
        return 1
    print(
        f"PASS: {len(cards)} SettingsCard icons are explicit and unique; "
        f"{len(variants)} enum variants all defined"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
