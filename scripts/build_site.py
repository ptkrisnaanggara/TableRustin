#!/usr/bin/env python3
"""Builds the GitHub Pages site into _site/.

Copies site/, the README screenshots, the database icons and the app icon,
and renders TERMS.md into terms.html. Uses only the standard library.

    python3 scripts/build_site.py && python3 -m http.server -d _site
"""
import html
import re
import shutil
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "_site"


def inline(text: str) -> str:
    """Escapes text and renders **bold**, *italic*, `code`, [links](url) and <urls>."""
    t = html.escape(text, quote=False)
    t = re.sub(r"`([^`]+)`", r"<code>\1</code>", t)
    t = re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", t)
    t = re.sub(r"\*([^*]+)\*", r"<em>\1</em>", t)
    t = re.sub(r"&lt;(https?://[^&]+)&gt;", r'<a href="\1">\1</a>', t)

    def link(m):
        url = m.group(2)
        # Files in the repository are linked on GitHub.
        if not url.startswith(("http", "#", "mailto:")):
            url = "https://github.com/ptkrisnaanggara/TableRustin/blob/main/" + url
        return f'<a href="{url}">{m.group(1)}</a>'

    return re.sub(r"\[([^\]]+)\]\(([^)]+)\)", link, t)


def markdown(text: str) -> str:
    """Headings, paragraphs and bullet lists: enough for TERMS.md."""
    out, para, items = [], [], []

    def flush():
        if para:
            out.append("<p>" + inline(" ".join(para)) + "</p>")
            para.clear()
        if items:
            out.append("<ul>" + "".join(f"<li>{inline(i)}</li>" for i in items) + "</ul>")
            items.clear()

    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            flush()
        elif line.startswith("#"):
            flush()
            level = len(line) - len(line.lstrip("#"))
            out.append(f"<h{level}>{inline(line[level:].strip())}</h{level}>")
        elif line.startswith("- "):
            if para:
                flush()
            items.append(line[2:])
        elif items:
            items[-1] += " " + line
        else:
            para.append(line)
    flush()
    return "\n".join(out)


def page(title: str, body: str) -> str:
    index = (ROOT / "site" / "index.html").read_text()
    head = index[: index.index("<main>")]
    foot = index[index.index("<footer>") :]
    head = re.sub(r"<title>.*?</title>", f"<title>{html.escape(title)}</title>", head)
    return head + f'<main class="doc">\n{body}\n</main>\n\n' + foot


def main():
    if OUT.exists():
        shutil.rmtree(OUT)
    shutil.copytree(ROOT / "site", OUT)
    shutil.copytree(ROOT / "docs" / "screenshots", OUT / "screenshots")
    (OUT / "engines").mkdir()
    for svg in (ROOT / "assets" / "engines").glob("*.svg"):
        shutil.copy(svg, OUT / "engines" / svg.name)
    (OUT / "img").mkdir()
    for name in ("icon-256.png", "icon-512.png"):
        shutil.copy(ROOT / "assets" / "icon" / name, OUT / "img" / name)
    terms = markdown((ROOT / "TERMS.md").read_text())
    (OUT / "terms.html").write_text(page("Terms of Use and Privacy · TableRustin", terms))
    # Served as-is: no Jekyll processing.
    (OUT / ".nojekyll").write_text("")
    print(f"Built {sum(1 for _ in OUT.rglob('*') if _.is_file())} files in {OUT}")


if __name__ == "__main__":
    main()
