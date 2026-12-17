#!/usr/bin/env python3
"""Repository style check: UTF-8 without BOM, LF line endings, final newline, no trailing spaces, valid version.json."""
import json
import pathlib
import subprocess
import sys


def tracked_files() -> list[pathlib.Path]:
    out = subprocess.check_output(["git", "ls-files"], text=True)
    return [pathlib.Path(line) for line in out.splitlines() if line.strip()]


def main() -> int:
    errors: list[str] = []
    for path in tracked_files():
        if not path.is_file():
            continue
        raw = path.read_bytes()
        if raw.startswith(b"\xef\xbb\xbf"):
            errors.append(f"{path}: UTF-8 BOM is not allowed")
        if b"\r\n" in raw:
            errors.append(f"{path}: CRLF line endings found (use LF)")
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            errors.append(f"{path}: not valid UTF-8")
            continue
        if text and not text.endswith("\n"):
            errors.append(f"{path}: missing final newline")
        for idx, line in enumerate(text.splitlines(), 1):
            if line.endswith((" ", "\t")):
                errors.append(f"{path}:{idx}: trailing whitespace")

    vpath = pathlib.Path("version.json")
    if vpath.is_file():
        data = json.loads(vpath.read_text(encoding="utf-8"))
        ver = data.get("version")
        notes = data.get("releaseNotes", {}).get(ver)
        if not ver or not notes or not notes.get("headline") or not notes.get("ru", {}).get("headline"):
            errors.append("version.json: missing version or EN/RU release notes for current version")

    if errors:
        for err in errors:
            print(f"::error::{err}")
        return 1
    print("Style and version.json checks passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
