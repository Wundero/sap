#!/usr/bin/env python3
"""Validate .changeset front matter against packages and bump levels in knope.toml."""

import sys
import tomllib
from pathlib import Path

BUMPS = {"major", "minor", "patch"}


def load_packages(root: Path) -> set[str]:
    with (root / "knope.toml").open("rb") as config_file:
        config = tomllib.load(config_file)
    return set(config.get("packages", {}))


def unquote(value: str) -> str:
    if len(value) >= 2 and value[0] == value[-1] and value[0] in {'"', "'"}:
        return value[1:-1]
    return value


def parse_front_matter(text: str) -> list[tuple[str, str]]:
    lines = text.splitlines()
    if not lines or lines[0].strip() != "---":
        raise ValueError("missing front matter")
    try:
        end = next(i for i in range(1, len(lines)) if lines[i].strip() == "---")
    except StopIteration:
        raise ValueError("unterminated front matter") from None
    entries = []
    for line_number, raw in enumerate(lines[1:end], start=2):
        line = raw.strip()
        if not line:
            raise ValueError(f"line {line_number}: empty line in front matter")
        if ":" not in line:
            raise ValueError(f"line {line_number}: expected 'package: level'")
        key, level = (part.strip() for part in line.split(":", 1))
        entries.append((unquote(key), unquote(level)))
    if not entries:
        raise ValueError("front matter has no package entries")
    return entries


def validate_changesets(root: Path) -> list[str]:
    allowed = load_packages(root)
    errors = []
    changeset_dir = root / ".changeset"
    if not changeset_dir.is_dir():
        return errors
    for path in sorted(changeset_dir.glob("*.md")):
        relative = path.relative_to(root)
        try:
            entries = parse_front_matter(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, ValueError) as exc:
            errors.append(f"{relative}: {exc}")
            continue
        seen = set()
        for key, level in entries:
            label = f"{relative}: {key or '<empty>'}"
            if key not in allowed:
                errors.append(f"{label}: unknown package (not listed in knope.toml)")
            if level not in BUMPS:
                errors.append(
                    f"{label}: invalid bump level {level!r} "
                    "(expected major, minor, or patch)"
                )
            if key in seen:
                errors.append(f"{label}: duplicate package entry")
            seen.add(key)
    return errors


def main() -> int:
    root = Path(sys.argv[1]) if len(sys.argv) > 1 else Path.cwd()
    errors = validate_changesets(root)
    for error in errors:
        print(f"::error::{error}")
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
