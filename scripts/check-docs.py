#!/usr/bin/env python3
"""Check local links, heading fragments and references to private build evidence."""

import hashlib
import re
import sys
from functools import cache
from pathlib import Path
from urllib.parse import unquote, urlsplit


@cache
def anchors(source):
    """GitHub-style anchors for the ATX headings and explicit IDs in our docs."""
    text = source.read_text()
    names = set(re.findall(r'<[^>]+\b(?:id|name)="([^"]+)"', text))
    for title in re.findall(r"^#{1,6}[ \t]+(.+)$", text, re.MULTILINE):
        title = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", title.strip())
        base = re.sub(r"[^\w -]", "", title.lower()).replace(" ", "-")
        key = base
        count = 0
        while key in names:
            count += 1
            key = f"{base}-{count}"
        names.add(key)
    return names


def guide_digest(root):
    """Check the same inputs as build-guide.ts without installing Bun in CI."""
    inputs = [
        root / "scripts" / "build-guide.ts",
        root / "scripts" / "guide.ts",
        root / "scripts" / "guide-template.html",
        root / "scripts" / "guide-exercises.html",
        root / "packaging" / "shadowroom.svg",
        *sorted((root / "docs" / "guide").glob("*.md")),
    ]
    digest = hashlib.sha256()
    for source in inputs:
        digest.update(source.read_bytes())
    return digest.hexdigest()


def main():
    root = Path(__file__).resolve().parents[1]
    files = [
        root / "README.md",
        root / "CONTRIBUTING.md",
        root / "THIRD_PARTY_NOTICES.md",
    ]
    files.extend(sorted((root / "docs").rglob("*.md")))
    errors = []
    guide = root / "docs" / "guide" / "index.html"
    if guide.exists():
        files.append(guide)
        if f"Input SHA-256 {guide_digest(root)} -->" not in guide.read_text():
            errors.append("Stale offline guide. Run bun scripts/build-guide.ts")
    for source in files:
        text = source.read_text()
        for match in re.finditer(
            r'!?\[[^\]]*\]\(([^\s)]+)(?:\s+[^)]*)?\)|(?:src|href)="([^"]+)"', text
        ):
            url = (match.group(1) or match.group(2)).strip("<>")
            parsed = urlsplit(url)
            if parsed.scheme or parsed.netloc:
                continue
            path = unquote(parsed.path)
            target = (source.parent / path).resolve() if path else source
            line = text.count("\n", 0, match.start()) + 1
            location = f"{source.relative_to(root)}:{line}"
            if not target.is_relative_to(root) or any(
                part in {".local", "target", "dist"}
                for part in target.relative_to(root).parts
            ):
                errors.append(f"{location}: private or external local target: {url}")
            elif not target.exists():
                errors.append(f"{location}: missing target: {url}")
            elif (
                target.suffix in {".md", ".html"}
                and parsed.fragment
                and unquote(parsed.fragment) not in anchors(target)
            ):
                errors.append(f"{location}: missing heading: {url}")
    for error in errors:
        print(error, file=sys.stderr)
    print(f"Checked {len(files)} documentation files, {len(errors)} errors")
    return bool(errors)


if __name__ == "__main__":
    sys.exit(main())
