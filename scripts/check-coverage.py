#!/usr/bin/env python3
"""Parse cargo-llvm-cov JSON summary, render per-file/per-crate branch coverage, and enforce COVERAGE_MIN_BRANCH."""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import sys
from collections import defaultdict


CRATE_SRC_RE = re.compile(r"(?:^|/)(crates/([^/]+)/src/.+\.rs)$")


def pct(covered: int, count: int) -> float:
    return (covered / count * 100.0) if count > 0 else 100.0


def fmt_metric(covered: int, count: int) -> str:
    if count == 0:
        return "n/a (0)"
    return f"{pct(covered, count):5.1f}% ({covered}/{count})"


def main() -> int:
    parser = argparse.ArgumentParser(description="Check Rust branch coverage from llvm-cov summary JSON.")
    parser.add_argument(
        "--input",
        default="target/llvm-cov/summary.json",
        help="Path to llvm-cov --json --summary-only file.",
    )
    parser.add_argument(
        "--min-branch",
        default=os.environ.get("COVERAGE_MIN_BRANCH", "").strip(),
        help="Minimum required branch coverage percent (defaults to env COVERAGE_MIN_BRANCH).",
    )
    args = parser.parse_args()

    summary_path = pathlib.Path(args.input)
    if not summary_path.is_file():
        print(f"::error::Coverage summary not found: {summary_path}", file=sys.stderr)
        return 1

    payload = json.loads(summary_path.read_text(encoding="utf-8"))
    data = payload.get("data") or []
    if not data:
        print(f"::error::Empty coverage data in {summary_path}", file=sys.stderr)
        return 1

    by_crate: dict[str, list[tuple[str, dict]]] = defaultdict(list)
    for entry in data[0].get("files", []):
        norm = str(entry.get("filename", "")).replace("\\", "/")
        match = CRATE_SRC_RE.search(norm)
        if not match:
            continue
        rel_path, crate_name = match.group(1), match.group(2)
        by_crate[crate_name].append((rel_path, entry.get("summary", {})))

    if not by_crate:
        print(f"::error::No workspace crate source files matched in {summary_path}", file=sys.stderr)
        return 1

    md_lines: list[str] = ["## Rust Branch Coverage", ""]
    ws_branches = [0, 0]
    ws_regions = [0, 0]
    ws_lines = [0, 0]
    crate_branch_pcts: dict[str, tuple[int, int, float]] = {}

    for crate in sorted(by_crate):
        files = sorted(by_crate[crate], key=lambda item: item[0])
        md_lines.append(f"### Crate `{crate}`")
        md_lines.append("")
        md_lines.append("| File | Branches | Regions | Lines |")
        md_lines.append("| :--- | ---: | ---: | ---: |")

        c_branches = [0, 0]
        c_regions = [0, 0]
        c_lines = [0, 0]

        for rel_path, summary in files:
            b = summary.get("branches", {})
            r = summary.get("regions", {})
            l = summary.get("lines", {})
            bc, bt = int(b.get("covered", 0)), int(b.get("count", 0))
            rc, rt = int(r.get("covered", 0)), int(r.get("count", 0))
            lc, lt = int(l.get("covered", 0)), int(l.get("count", 0))

            c_branches[0] += bc
            c_branches[1] += bt
            c_regions[0] += rc
            c_regions[1] += rt
            c_lines[0] += lc
            c_lines[1] += lt

            short = rel_path.split("/src/", 1)[1]
            md_lines.append(
                f"| `{short}` | {fmt_metric(bc, bt)} | {fmt_metric(rc, rt)} | {fmt_metric(lc, lt)} |"
            )

        ws_branches[0] += c_branches[0]
        ws_branches[1] += c_branches[1]
        ws_regions[0] += c_regions[0]
        ws_regions[1] += c_regions[1]
        ws_lines[0] += c_lines[0]
        ws_lines[1] += c_lines[1]

        crate_pct = pct(c_branches[0], c_branches[1])
        crate_branch_pcts[crate] = (c_branches[0], c_branches[1], crate_pct)
        md_lines.append(
            f"| **Total (`{crate}`)** | **{fmt_metric(c_branches[0], c_branches[1])}** | "
            f"**{fmt_metric(c_regions[0], c_regions[1])}** | **{fmt_metric(c_lines[0], c_lines[1])}** |"
        )
        md_lines.append("")

    ws_pct = pct(ws_branches[0], ws_branches[1])
    md_lines.append(
        f"**Workspace branch coverage:** {fmt_metric(ws_branches[0], ws_branches[1])} | "
        f"regions: {fmt_metric(ws_regions[0], ws_regions[1])} | "
        f"lines: {fmt_metric(ws_lines[0], ws_lines[1])}"
    )

    report_md = "\n".join(md_lines) + "\n"
    print(report_md)

    step_summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if step_summary:
        with open(step_summary, "a", encoding="utf-8", newline="\n") as fh:
            fh.write(report_md)

    min_raw = str(args.min_branch).strip()
    if not min_raw:
        print("COVERAGE_MIN_BRANCH is not set: nothing is held to a threshold.")
        return 0

    try:
        min_branch = float(min_raw)
    except ValueError:
        print(f"::error::Invalid COVERAGE_MIN_BRANCH value: {min_raw!r}", file=sys.stderr)
        return 1

    failed = False
    for crate, (cov, cnt, actual) in crate_branch_pcts.items():
        if cnt == 0:
            print(f"{crate}: no branches, nothing to hold.")
            continue
        print(f"{crate}: branch coverage {actual:.2f}% ({cov}/{cnt}), required {min_branch:.2f}%")
        if actual < min_branch:
            print(
                f"::error::Crate '{crate}' branch coverage {actual:.2f}% is below threshold {min_branch:.2f}%",
                file=sys.stderr,
            )
            failed = True

    if ws_branches[1] > 0 and ws_pct < min_branch:
        print(
            f"::error::Workspace branch coverage {ws_pct:.2f}% is below threshold {min_branch:.2f}%",
            file=sys.stderr,
        )
        failed = True

    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
