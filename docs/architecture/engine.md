# Engine mechanics

English | [Русский](engine.ru.md)

`syncup` builds a stage plan from three snapshots in memory, checks it before touching disk, and executes it as a journal-backed state machine. Design rationale lives in [ADR-001](../adr/001-format-agnostic-staged-merge-engine.md) and [ADR-002](../adr/002-external-operations-and-trusted-registry.md).

The core knows no file format, build tool, or directory layout. Three snapshots (`base`, `target`, `current`) and the merged rule registry enter the planner, while stages, ordering, gates, and conflict rules derive from them and domain extensions.

## Guarantees and verification

| Plain rule | Formal name | Verified in |
|---|---|---|
| When upstream and team rules match, the stricter value wins per property | Commutative idempotent join-semilattice (`FilePolicy.join`) | [`spec/verify_engine.py`](../../spec/verify_engine.py) (T1, full 6-field policy domain) |
| Scopes for distinct `node_id`s are disjoint or strictly nested | Strict laminar family of sets | [`spec/verify_engine.py`](../../spec/verify_engine.py) (T2, 4-path model; counterexample when `A == B`) |
| Hard dependency edges override soft ordering claims | Hard-over-soft partial order (MaxSMT) | [`spec/verify_engine.py`](../../spec/verify_engine.py) (T3, 7-node reference graph) and [`spec/fuzz_engine.py`](../../spec/fuzz_engine.py) (400 random plans) |
| `by_levels` slicing gives the minimum stage count by dependency depth | Mirsky's theorem and ASAP critical-path schedule in $O(V + E)$ | [`spec/verify_engine.py`](../../spec/verify_engine.py) (T4, 14-node poset and 20 random DAGs) and [`spec/fuzz_engine.py`](../../spec/fuzz_engine.py) |
| Execution handles conflicts, pauses without rollback, and reverts only failed repair rounds | Journal-backed state machine with bounded `W8` rollback | [`spec/engine_model.py`](../../spec/engine_model.py) (13 scenarios) and [`spec/fuzz_engine.py`](../../spec/fuzz_engine.py) (200 random runs) |

## Plan derivation layers (L1-L5)

Each layer refines the previous one and never breaks a hard edge laid earlier: any contradicting soft edge is reported and dropped instead of forming a cycle.

```mermaid
flowchart LR
    L1["L1: Structure (PlanFragment, hard edges)"] --> L2["L2: Rule registry and policy tree"]
    L2 --> L3["L3: Diff kinds (Add, Update, Delete)"]
    L3 --> L4["L4: Soft order (moves, impact, compareTo)"]
    L4 --> L5["L5: Pre-write validation"]
```

- `L1` (structure) collects `PlanFragment` values from read-only queries in Starlark, merges them under strict scope nesting, and projects hard edges transitively across unchanged intermediate nodes.
- `L2` (rule registry) resolves file properties (`impact`, `stage`, `merge`, `gate`, `allowForce`, `adaptOnManual`) by taking the stricter value per property; node policies inherit down to their files.
- `L3` (diff kinds) labels each changed path as `Add`, `Update`, or `Delete`; an `Add` where `current` already holds a different file creates an Add/Add conflict.
- `L4` (soft order) adds move edges from `IndexDelta` (destination before old home), then `impact` (`repo` and `subtree`), and finally `compareTo`, dropping any edge that would conflict with a higher-priority edge.
- `L5` (validation) checks 100% diff coverage, hard-edge acyclicity, comparator axioms, `slicer` output, and coverage of every operation in the local trusted call registry before disk writes begin.

### The `compareTo` function

`compareTo(fileA, fileB)` returns `-1`, `0`, or `+1` for any two files: a file closer to the leaves of the dependency graph (`src/common/...`) returns `-1` against a consumer (`src/services/...`), and `0` marks an equal tier. Between two active nodes, the core adds a soft edge when all file pairs agree on sign; intra-pair disagreement is reported and ignored. Returning `0` adds no edge, keeping equal-tier nodes in one `by_levels` stage. In [`spec/engine_model.py`](../../spec/engine_model.py), strict weak ordering axioms are checked on up to 64 sorted changed files.

### Plan validity criteria (C1-C6)

| Code | Criterion | Rule |
|---|---|---|
| `C1` | Prerequisites first | Global configs merge before the nodes that depend on them |
| `C2` | Arrival before departure | A moved file or symbol lands in its new home before leaving the old home |
| `C3` | Dependency before consumer | Each node merges before every node that depends on it directly or through unchanged nodes |
| `C4` | Clean additions | An `Add` path conflicts only when `current` already holds a different file there |
| `C5` | Determinism | Identical inputs yield the same plan regardless of plugin order; ties break by path |
| `C6` | Green gated prefixes | After every gated stage, every gate attached to that stage passes |

## Execution state machine

```mermaid
stateDiagram-v2
    [*] --> Merging : plan validated and saved
    Merging --> ConflictedW3 : index conflict (W3)
    Merging --> Adapting : clean merge
    ConflictedW3 --> Adapting : --continue (merge committed)
    Adapting --> ConflictedW6 : review conflict on manual-only (adaptOnManual)
    Adapting --> Checking : W5 regenerate and W6 adapt applied
    ConflictedW6 --> Checking : --continue (W6 not re-run)
    Checking --> Committed : every gate green or stage ungated
    Checking --> Advising : gate red after compensation rounds
    Advising --> PausedOnGate : pause without rollback
    PausedOnGate --> Checking : --continue
    Committed --> Merging : next stage
    Committed --> [*] : last stage (journal removed)
```

Each stage walks through 8 phases (checked in [`spec/engine_model.py`](../../spec/engine_model.py) and [`spec/fuzz_engine.py`](../../spec/fuzz_engine.py)).

1. `W1 preflight` runs host-privileged prerequisite checks before modifying files.
2. `W2 pre_merge` runs registered style normalizers on three temporary copies of files changed on both sides.
3. `W3 merge` applies three-way merging for `auto`, `structural`, and `manual-only`; `preserve-user` keeps `current`, `generated` skips three-way merge, `Delete` removes the file, and `allowForce: false` on a file or its node keeps the conflict even under `--force`.
4. `W4 beside_merge` updates the journal, ignored-path additions, and pin reviews inside the stage transaction; any conflict stops in `Conflicted(W3)` with exit code `2`.
5. `W5 regenerate` rebuilds `merge: generated` aggregators such as solution files.
6. `W6 adapt` runs deterministic edits from the index delta between `I(base)` and `I(target)` without touching held files; `manual-only` files are skipped with a warning unless `adaptOnManual: true` is set, in which case a non-empty diff stages a review conflict and stops in `Conflicted(W6)`. An error in `W5` or `W6` reverts both phases.
7. `W7 gate` runs every verification gate on the stage; ungated stages and `--no-gate` skip it, except the final stage which is always checked.
8. `W8 compensate` runs on a red gate using `I(current)`, deleted symbols, and `W7` logs; a failed round reverts only itself, and after a successful round all gates re-run from the first. If no round fixes the failure, execution stops in `PausedOnGate` with exit code `1` without rolling back the stage.

### Journal, commits, and resume checks

Each green stage creates a commit, clearing `MERGE_HEAD` before the next stage starts. The plan, current state, and resolved inputs (absolute directory paths or commit SHAs for `base` and `target`) live in the branch journal, excluded from Git. Resumed runs load the saved plan rather than recomputing it, so manual edits between stages never shift paths across stages.

Before advancing, `--continue` checks four conditions: no Git merge is open, the journal is intact, the recorded `base` and `target` still exist, and (when leaving `PausedOnGate`) every stage gate passes. Execution resumes from the state's own phase: `Conflicted(W3)` runs `W5`, `W6`, and `W7` without re-merging, `Conflicted(W6)` runs `W7` only, and `PausedOnGate` re-runs `W7`. A moved `HEAD` from developer commits between stages is expected and valid.

## Exit codes

Expected failures print a single line naming the problem and remedy, without a stack trace.

| Code | Meaning |
|---|---|
| `0` | All stages merged and verified |
| `1` | Plan validation failure (unclassified path, hard cycle, duplicate scope, broken comparator, invalid rule registry, operation missing from the trusted call registry) or failing gate (`PausedOnGate`) |
| `2` | Unresolved Git index conflicts (`Conflicted(W3)` or `Conflicted(W6)`), listing `allowForce: false` files and their `rationale` |
