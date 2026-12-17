# Engine mechanics

English | [Русский](engine.ru.md)

How `syncup` builds a stage plan from three snapshots and runs it step by step. Rationale and open questions live in [ADR-001](../adr/001-format-agnostic-staged-merge-engine.md).

## 1. Four components of the core

| Component | Job | In `syncup` |
|---|---|---|
| Strategy | What to do with a classified file | Stage slicing, conflict handling, pre-merge formatting, deterministic adaptation, verification gate, and inferred repair |
| Builder | Assemble the plan in fixed steps | `From(base)`, `To(target)`, `Over(current)`, `WithRegistry`, `DeriveLayers`, `Validate`, `Build` |
| Stage DAG | The plan itself | Nodes holding paths, resolved properties, a `gate` flag, and optional child nodes; cyclic hard edges refuse the plan before any write |
| Disk-backed state machine | Run the plan across pauses and restarts | Journaled state per branch so a run survives crashes, conflict resolution, and manual fixes |

The core knows no file format, build tool, or folder layout. Three snapshots (`base`, `target`, `current`) and the merged rule registry enter the planner; stages, order, gates, and conflict rules derive from them and domain resolvers.

## 2. Five planning layers (L1-L5)

Plan construction composes five deterministic layers. Each layer refines the previous one and never violates a hard edge laid earlier (a contradiction is reported and dropped instead of forming a cycle).

```text
L1  Structure   Dependency graph and containment hierarchy from domain
                resolvers (modules, packages, workspace units).
                Independent nodes group by topological depth.
L2  Registry    Five-property rule tree (impact, stage, merge, gate, allowForce).
                Merges upstream and local rules per property (stricter wins).
                Hoists global prerequisites, marks structural aggregators
                (written instead of text-merged), and sets gates.
L3  Diff kinds  Marks each changed path as Add, Update, or Delete.
                Additions cannot conflict with local edits; deleted nodes
                leave only after their last consumer is rewired.
L4  Moves       Rename/move pairs between base and target add ordering edges
                (destination before source) when they do not contradict L1.
L5  Assertion   Checks 100% diff coverage, acyclicity, comparator axioms
                (antisymmetry and transitivity), and lists deletions before
                writing to disk.
```

### Criteria for a valid plan (C1-C6)

| # | Criterion | Rule |
|---|---|---|
| C1 | Prerequisites first | No node precedes the global config or dependency definitions it needs |
| C2 | Arrival before departure | No stage removes a symbol or file from its old home before its new home merges |
| C3 | Dependency before consumer | A node merges before any node that depends on it |
| C4 | Additions do not conflict | A path of kind `Add` meets no local edit by definition |
| C5 | Determinism | Identical inputs produce the same plan; ties break by path |
| C6 | Green gated prefixes | After every gated stage prefix, the repository passes its verification gate |

## 3. Execution state machine

Execution is a state machine over plan nodes, persisted on disk per branch.

```mermaid
stateDiagram-v2
    [*] --> Merging : plan validated and saved
    Merging --> Conflicted : index conflict
    Merging --> Adapting : clean merge
    Conflicted --> Adapting : --continue (conflicts resolved)
    Adapting --> Checking : deterministic adaptations applied
    Checking --> Committed : gate green or ungated
    Checking --> Advising : gate red after inferred repairs
    Advising --> PausedOnGate : pause (no rollback)
    PausedOnGate --> Checking : --continue
    Committed --> Merging : next node
    Committed --> [*] : last node (journal removed)
```

For each node in plan order:

1. `Merging` applies the three-way delta (`base` to `target` over `current`) for the node's paths. Files changed on both sides pass through any registered pre-merge formatter so layout differences alone do not conflict. Unresolved conflicts stay in the Git index (`MERGE_HEAD`); the run saves the conflict list and stops in `Conflicted`.
2. `Adapting` runs after a clean or resolved merge and applies deterministic edits derived from `base` and `target` (moved-symbol rewrites or structural aggregator updates) with no prompts.
3. `Checking` runs the stage verification gate (skipped if ungated or `--no-gate`; the final node is always checked unless skipped). On failure, domain strategies can propose revertible inferred-repair rounds, dropping ambiguous or cycle-creating proposals before prompting.
4. `Advising` prints hints for remaining failures and names the wide-blast files touched in the stage.
5. On green, the stage moves to `Committed` and advances; on red after `Advising`, the run enters `PausedOnGate` without rolling back the tree.

### Journal and `--continue`

The plan and current state live on disk (per branch, excluded from Git). Later runs read the saved plan instead of re-deriving it, so manual edits between stages do not shift paths across stages.

`--continue` checks three conditions before advancing: no Git merge is open, the saved journal is intact, and (when leaving `PausedOnGate`) the verification gate now passes. A moved `HEAD` is valid: developer commits between stages stay in history, and the next stage merges over them.

## 4. Exit codes

Expected failures print a one-line problem and remedy, never a stack trace.

| Code | Meaning |
|---|---|
| `0` | All stages merged and verified |
| `1` | Plan validation failure (unclassified path, cycle, broken comparator, invalid registry) or failed gate (`PausedOnGate`) |
| `2` | Unresolved Git index conflicts (`Conflicted`), with `allowForce: false` files and their `rationale` |
