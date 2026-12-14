#!/usr/bin/env python3
"""Install the standalone promo page as the GitHub Pages root.

MkDocs builds the Chinese docs into ``site/`` and the English docs into
``site/en/``. The root ``index.html`` is generated from docs/README.md, which is
useful as docs home but not as the product landing page. This script copies the
promo page into ``site/promo/`` and rewrites the root index to reference those
assets, leaving every other MkDocs page untouched.
"""

from __future__ import annotations

import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / "promo"
SITE = ROOT / "site"
PROMO = SITE / "promo"


def main() -> int:
    index = SRC / "index.html"
    for required in (index, SRC / "styles.css", SRC / "app.js", SRC / "assets"):
        if not required.exists():
            print(f"build_promo: missing {required.relative_to(ROOT)}", file=sys.stderr)
            return 1
    if not SITE.is_dir():
        print("build_promo: site/ not found; run mkdocs build first", file=sys.stderr)
        return 1

    if PROMO.exists():
        shutil.rmtree(PROMO)
    (PROMO / "assets").mkdir(parents=True)
    for name in ("index.html", "styles.css", "app.js"):
        shutil.copy2(SRC / name, PROMO / name)
    for asset in (SRC / "assets").iterdir():
        if asset.is_file():
            shutil.copy2(asset, PROMO / "assets" / asset.name)

    html = index.read_text(encoding="utf-8")
    # Root index lives one directory above promo/; keep every other docs URL
    # intact. Do not use <base>, because in-page #anchors must stay on the root.
    html = html.replace('href="assets/', 'href="promo/assets/')
    html = html.replace('src="assets/', 'src="promo/assets/')
    html = html.replace('content="assets/', 'content="promo/assets/')
    html = html.replace('href="styles.css"', 'href="promo/styles.css"')
    html = html.replace('src="app.js"', 'src="promo/app.js"')
    (SITE / "index.html").write_text(html, encoding="utf-8")
    print(f"build_promo: installed {SITE / 'index.html'} (assets: site/promo/)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
