#!/usr/bin/env python3
"""Writes THIRD_PARTY_NOTICES.md from `cargo metadata`.

Run from the repository root after changing dependencies:
    python3 scripts/third_party_notices.py
"""
import collections
import json
import subprocess

meta = json.loads(
    subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--locked"])
)
used = {node["id"] for node in meta["resolve"]["nodes"]}
crates = sorted(
    (p for p in meta["packages"] if p["id"] in used and p["name"] != "tablerustin"),
    key=lambda p: (p["name"].lower(), p["version"]),
)
by_licence = collections.Counter((p.get("license") or "see source") for p in crates)

out = [
    "# Third-Party Notices",
    "",
    "TableRustin is made by ptkrisnaanggara and released under the MIT License",
    "(see LICENSE). It includes the following third-party work, each under its",
    "own licence. The full licence text of each Rust crate is in its source",
    "package, linked below.",
    "",
    "## Fonts",
    "",
    "- **Inter** by The Inter Project Authors, SIL Open Font License 1.1",
    "  (assets/fonts/LICENSE-Inter.txt).",
    "- **JetBrains Mono** by JetBrains, Apache License 2.0",
    "  (assets/fonts/LICENSE-JetBrainsMono.txt).",
    "",
    "## Icons",
    "",
    "- Database logos are adapted from **Simple Icons**",
    "  (https://simpleicons.org), CC0 1.0. The logos remain trademarks of their",
    "  owners; see assets/engines/README.md.",
    "- The SQL Server, Amazon Redshift and Greenplum icons, the interface icons",
    "  and the TableRustin fox logo are original to this project.",
    "",
    "## Embedded database engine",
    "",
    "- **DuckDB** (https://duckdb.org), MIT License, compiled into the app",
    "  through the duckdb crate.",
    "",
    f"## Rust crates ({len(crates)})",
    "",
    "Licences in use: "
    + ", ".join(f"{lic} ({n})" for lic, n in by_licence.most_common())
    + ".",
    "",
    "| Crate | Version | Licence |",
    "|---|---|---|",
]
for p in crates:
    link = p.get("repository") or f"https://crates.io/crates/{p['name']}"
    licence = (p.get("license") or "see source").replace("|", "/")
    out.append(f"| [{p['name']}]({link}) | {p['version']} | {licence} |")
out.append("")

with open("THIRD_PARTY_NOTICES.md", "w") as f:
    f.write("\n".join(out))
print(f"THIRD_PARTY_NOTICES.md: {len(crates)} crates")
