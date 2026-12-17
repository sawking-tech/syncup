# Initial tool contracts

English | [Русский](contracts.ru.md)

**Status:** Draft, 2026-12-17 (aligns with [ADR-001](../adr/001-format-agnostic-staged-merge-engine.md))

This document defines the initial external surface of `syncup`: inputs, snapshot and branch addressing, persisted state, and outputs.

## 1. Core inputs

`syncup` operates on three file trees and a rule registry:

| Input | Required | Accepted forms | Role |
|---|---|---|---|
| `current` | Yes | Path to a local Git repository (defaults to `.`), operating on its checked-out branch (`HEAD`) | Live working tree where stages are merged |
| `base` | Yes | Directory path or Git ref (`branch`, `tag`, `commit`) in a repository | Baseline upstream snapshot that `current` previously synced from |
| `target` | Yes | Directory path or Git ref (`branch`, `tag`, `commit`) in a repository | Target upstream snapshot to merge toward |
| `registry` | Optional (strict mode requires coverage) | Upstream rule file (read from `target` or explicit path) plus local override file in `current` | Five-atom file classifications (`impact`, `stage`, `merge`, `gate`, `allowForce`) |
| `adapter` | Optional (separate ADR) | External module or script (`syncup-<domain>`) — format not finalized yet | Supplies L1 dependency graph, sandboxed resolvers (`getScope`, `compareTo`), adaptations, and verification gates |

Supporting both directory paths and Git refs for `base` and `target` covers two distinct workflows: directory paths handle rendered templates and code generators (like `dotskit`) that share no Git history with `current`, while Git refs handle fork synchronization, upstream skeleton branches, and monorepo subtrees inside Git.

## 2. Draft CLI surface

```text
syncup plan     --base <path|ref> --target <path|ref> [--repo <path>] [--registry <path>] [--adapter <name>] [--json]
syncup apply    --base <path|ref> --target <path|ref> [--repo <path>] [--registry <path>] [--adapter <name>] [--force] [--no-gate]
syncup continue [--repo <path>] [--no-gate]
syncup status   [--repo <path>] [--json]
syncup abort    [--repo <path>]
```

- `plan` runs phases L1-L5 in memory, validates 100% diff coverage, acyclicity, and comparator axioms, and prints the derived stage graph without touching the working tree.
- `apply` validates the plan, persists the saga journal, and executes stages in order until completion, conflict (`Conflicted`), or failed gate (`PausedOnGate`).
- `continue` resumes a persisted saga from `Conflicted` or `PausedOnGate` after verifying that no Git merge is open, the journal is intact, and the stage gate passes.
- `status` prints the active plan, current node, saga state, and any remaining unresolved conflicts.
- `abort` clears an in-progress journal and aborts an open Git merge without rewriting committed user work.

## 3. Persisted state contract

State is stored under `.syncup/` inside the target repository and excluded from Git (`.gitignore` or `.git/info/exclude`):

- `.syncup/plans/<branch-slug>.<hash4>.json` — validated stage graph (nodes, paths, resolved atoms, gates) and current saga state (`node`, `state`, `inConflict`). Written once per run and deleted when the final node completes.
- `.syncup/logs/<timestamp>.jsonl` — structured execution diagnostics (timings, external commands, gate output).

## 4. External module contract (open — dedicated ADR)

External modules, scripts, and adapter packaging (`syncup-<domain>`) are not designed yet and will be covered in a dedicated ADR ([ADR-001 Q3](../adr/001-format-agnostic-staged-merge-engine.md#q3-external-modules-scripts-and-adapter-boundary-syncup-and-syncup-domain--deferred-to-a-dedicated-adr)). Conceptually, the core expects four narrow capabilities:

1. Sandboxed, read-only structure extraction and resolvers over the three in-memory snapshots (L1 dependency edges, `getScope`, `compareTo`).
2. Optional pre-merge formatter to normalize `base`, `target`, and `current` copies before three-way merge.
3. Optional deterministic adapter for known migrations between `base` and `target` (moved-symbol rewrites or structural aggregator regeneration).
4. Optional verification gate, revertible inferred repairs, and failure advice.

## 5. Exit codes

| Code | Meaning |
|---|---|
| `0` | Success (plan valid, or all stages merged and verified) |
| `1` | Validation error (unclassified path, cycle, broken comparator axiom, invalid registry) or failed verification gate (`PausedOnGate`) |
| `2` | Unresolved Git index conflicts (`Conflicted`), with `allowForce: false` files and their `rationale` |
