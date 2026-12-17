# Initial tool contracts

**Status:** Draft, 2026-12-17 (aligns with [ADR-001](../adr/001-format-agnostic-staged-merge-engine.md))

This document defines the initial external surface of `syncup`: what it accepts on input, how snapshots and registries are addressed, what state it persists, and what it emits.

## 1. Core inputs

`syncup` operates on three file trees and a rule registry:

| Input | Required | Accepted forms | Role |
|---|---|---|---|
| `current` | Yes | Path to a local Git repository (defaults to `.`), operating on its checked-out branch (`HEAD`) | Live working tree where stages are merged |
| `base` | Yes | Directory path **or** Git ref (`branch`, `tag`, `commit`) in a repository | Baseline upstream snapshot that `current` previously synced from |
| `target` | Yes | Directory path **or** Git ref (`branch`, `tag`, `commit`) in a repository | Target upstream snapshot to merge toward |
| `registry` | Optional (strict mode requires coverage) | Upstream rule file (read from `target` or explicit path) + local override file in `current` | Five-atom file classifications (`impact`, `stage`, `merge`, `gate`, `allowForce`) |
| `adapter` | Optional | Domain plugin/binary (`syncup-<domain>`) | Supplies L1 dependency graph, sandboxed resolvers (`getScope`, `compareTo`), adaptations, and verification gates |

Why both directory paths and Git refs are supported for `base` and `target`:
- **Directory paths** cover code generators and project templates (like `dotskit`), where `base` and `target` are rendered into temporary directories and share no Git history with `current`.
- **Git refs** cover fork synchronization, upstream skeleton branches, and monorepo subtrees inside Git.

## 2. Draft CLI surface

```text
syncup plan   --base <path|ref> --target <path|ref> [--repo <path>] [--registry <path>] [--adapter <name>] [--json]
syncup apply  --base <path|ref> --target <path|ref> [--repo <path>] [--registry <path>] [--adapter <name>] [--force] [--no-gate]
syncup continue [--repo <path>] [--no-gate]
syncup status [--repo <path>] [--json]
syncup abort  [--repo <path>]
```

- `plan` runs phases L1-L5 in memory, validates 100% diff coverage, acyclicity, and comparator axioms, and prints the derived stage graph without touching the working tree.
- `apply` validates the plan, persists the saga journal, and executes stages in order until completion, conflict (`Conflicted`), or failed gate (`PausedOnGate`).
- `continue` resumes a persisted saga from `Conflicted` or `PausedOnGate` after verifying that no Git merge is open, the journal is intact, and the stage gate passes.
- `status` prints the active plan, current node, saga state, and any remaining unresolved conflicts.
- `abort` clears an in-progress journal and aborts an open Git merge (never rewrites already committed user work silently).

## 3. Persisted state contract

State is stored under `.syncup/` inside the target repository and excluded from Git (`.gitignore` or `.git/info/exclude`):

- `.syncup/plans/<branch-slug>.<hash4>.json` — validated stage graph (nodes, paths, resolved atoms, gates) and current saga state (`node`, `state`, `inConflict`). Written once per run and deleted when the final node completes.
- `.syncup/logs/<timestamp>.jsonl` — structured execution diagnostics (timings, external commands, gate output).

## 4. Adapter / external module contract (open — dedicated ADR)

External modules, scripts, and adapter packaging (`syncup-<domain>`) are **not finalized yet** and will be designed in a separate ADR ([ADR-001 Q3](../adr/001-format-agnostic-staged-merge-engine.md#q3-external-modules-scripts-and-adapter-boundary-syncup-vs-syncup-domain---deferred-to-a-dedicated-adr)). Conceptually, the core expects four narrow capabilities from external modules:

1. **Structure & resolvers (sandboxed, read-only over 3 snapshots):** extract L1 dependency graph edges, answer `getScope(path, snapshots)` and `compareTo(a, b, snapshots)`.
2. **Pre-merge formatter (optional):** normalize `base`, `target`, and `current` copies of a file before three-way merge.
3. **Deterministic adapter (optional):** apply known `base -> target` migrations after merge (for example moved-symbol rewrites or structural aggregator regeneration).
4. **Verification gate & repair/advice (optional):** run the stage check command, propose revertible inferred repairs, or emit actionable advice on failure.

## 5. Exit codes

| Code | Meaning |
|---|---|
| `0` | Success (plan valid, or all stages merged and verified) |
| `1` | Validation error (unclassified path, cycle, broken comparator axiom, invalid registry) or failed verification gate (`PausedOnGate`) |
| `2` | Unresolved Git index conflicts (`Conflicted`), including `allowForce: false` files with their `rationale` |
