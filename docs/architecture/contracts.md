# Initial tool contracts

English | [Русский](contracts.ru.md)

This document defines the external interface of `syncup`: input trees, CLI commands, persisted state, domain package boundaries, and exit codes. It aligns with [ADR-001](../adr/001-format-agnostic-staged-merge-engine.md) and [ADR-002](../adr/002-external-operations-and-trusted-registry.md).

**Status:** Draft, 2026-12-17.

## Inputs

`syncup` takes three file trees, a rule registry, and an optional `syncup-<domain>` domain package.

```mermaid
flowchart LR
    B["--base (directory or Git ref)"] --> CLI["syncup"]
    T["--target (directory or Git ref)"] --> CLI
    R["--repo (Git repo and current branch)"] --> CLI
    Reg["--registry (rule registry)"] --> CLI
    Adp["--adapter (syncup-&lt;domain&gt;)"] -.-> CLI
    CLI --> Out["Plan, stage commits, Git index, exit 0, 1, or 2"]
```

| Input | Required | Accepted forms | Role |
|---|---|---|---|
| `current` (`--repo`) | Yes (defaults to `.`) | Path to a local Git repository on its checked-out branch (`HEAD`) | Live working tree where stages merge in order |
| `base` (`--base`) | Yes | Directory path or Git ref (`branch`, `tag`, `commit`) | Baseline upstream snapshot that `current` previously synced from |
| `target` (`--target`) | Yes | Directory path or Git ref (`branch`, `tag`, `commit`) | Target upstream snapshot |
| `registry` (`--registry`) | Optional (strict mode requires full coverage) | Upstream rule registry plus local overrides in `current` | File properties (`impact`, `stage`, `merge`, `gate`, `allowForce`, `adaptOnManual`) |
| `adapter` (`--adapter`) | Optional | Domain package `syncup-<domain>` ([ADR-002](../adr/002-external-operations-and-trusted-registry.md)) | Read-only queries in Starlark plus host-privileged operations bound in the local trusted call registry |

Accepting both directory paths and Git refs for `base` and `target` covers two workflows. Directory paths serve templates and code generators (like `dotskit`) that share no Git history with `current`. Git refs handle fork sync, upstream skeleton branches, and monorepo subtrees inside Git.

`syncup` keeps no copy of `base` or `target`: the caller owns both trees and keeps them available across the whole run, including every `continue`. The journal records the resolved inputs (absolute directory paths, or commit SHAs a ref resolved to); if either input is missing on `continue`, the run stops with a one-line remedy.

## CLI commands

```text
syncup plan     --base <path|ref> --target <path|ref> [--repo <path>] [--registry <path>] [--adapter <name>] [--json]
syncup apply    --base <path|ref> --target <path|ref> [--repo <path>] [--registry <path>] [--adapter <name>] [--force] [--no-gate]
syncup continue [--repo <path>] [--no-gate]
syncup status   [--repo <path>] [--json]
syncup abort    [--repo <path>]
```

- `plan` derives and checks the stage plan in memory (diff coverage, strict scope nesting, hard-edge acyclicity, `compareTo` axioms, and coverage in the local trusted call registry) without writing to disk.
- `apply` writes the journal and runs stages in order, committing each green stage, until completion, conflict (`Conflicted(W3)` or `Conflicted(W6)`), or a failing gate (`PausedOnGate`).
- `continue` resumes from the phase of the saved state after confirming no Git merge is open, the journal is intact, the recorded `base` and `target` still exist, and (when leaving `PausedOnGate`) all stage gates pass.
- `status` prints the active plan, current stage, execution state, and remaining conflicts.
- `abort` removes an active journal and aborts any open Git merge without rewriting committed stage or developer commits.

## Persisted state

Run state lives under `.syncup/` inside the target repository and stays excluded from Git via `.gitignore` or `.git/info/exclude`.

- `.syncup/plans/<branch-slug>.<hash4>.json` stores the validated plan (nodes, paths, resolved properties, gates, operation steps), resolved inputs (`base` and `target` as absolute paths or commit SHAs), and current state (`Merging`, `Conflicted(W3)`, `Adapting`, `Conflicted(W6)`, `Checking`, `Advising`, `PausedOnGate`, `Committed`); removed when the final stage commits.
- `.syncup/logs/<timestamp>.jsonl` records structured diagnostics, timings, gate output, and dropped soft edges.

## Domain package contract

External extensions and `syncup-<domain>` domain packages divide into two trust classes under [ADR-002](../adr/002-external-operations-and-trusted-registry.md).

1. Read-only queries in Starlark inspect only the three in-memory snapshots: `plan_for_files` (`PlanFragment`), `buildIndex` (`SymbolIndex`), optional `compareTo` (`Ordering`), and optional `slicer` (`StagePartition`).
2. Host-privileged operations for phases `W1..W8` register in the local trusted call registry and handle preflight checks, pre-merge normalization, regeneration, deterministic adaptations, verification gates, and revertible compensation rounds.

## Exit codes

| Code | Meaning |
|---|---|
| `0` | Plan valid, or all stages merged and verified |
| `1` | Validation error (unclassified path, hard cycle, duplicate scope, broken comparator axiom, invalid rule registry, operation missing from the trusted call registry, missing recorded input) or failing gate (`PausedOnGate`) |
| `2` | Unresolved Git index conflicts (`Conflicted(W3)` or `Conflicted(W6)`), listing `allowForce: false` files and their `rationale` |
