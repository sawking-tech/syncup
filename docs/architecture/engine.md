# Engine mechanics

English | [Русский](engine.ru.md)

How `syncup` derives a stage plan from three tree snapshots and executes it step by step. The architectural rationale and open design questions live in [ADR-001](../adr/001-format-agnostic-staged-merge-engine.md).

## 1. The four-pattern shape

The core is structured around four patterns, from the outside in:

| Pattern | Responsibility | In `syncup` |
|---|---|---|
| Strategy | What to do for a file classification | How a file cuts the plan, how conflicts settle, pre-merge layout normalization, deterministic adaptation, verification gate, and inferred repair |
| Builder | Assemble the plan by explicit phases | `PlanBuilder`: `From(base)`, `To(target)`, `Over(current)`, `WithRegistry`, `DeriveLayers`, `Validate`, `Build` |
| DAG / Composite | The plan itself | Nodes carrying paths, resolved atoms, a `gate` flag, and optional child nodes; cyclic hard edges refuse the plan before any write |
| Persistent saga | Carry the plan across steps, conflicts, failures, and restarts | A disk-backed state machine per branch so a run survives process crashes, conflict resolution, and manual fixes |

The core names no file format, build tool, or directory layout. Three inputs enter the planner: `base` (upstream baseline), `target` (upstream destination), and `current` (live working tree plus the merged rule registry). Stages, ordering, gates, and conflict policies derive from those inputs and domain resolvers.

## 2. Layered plan derivation (L1-L5)

Plan construction composes five deterministic layers. Each layer refines the plan produced by the previous layers: it can add a stage, refine order inside a stage, or annotate merge behavior, **without violating any hard edge laid by an earlier layer** (a contradiction is reported and dropped instead of creating a cycle).

```text
L1  Structure   Dependency graph and containment hierarchy supplied by domain
                resolvers (modules, packages, or workspace units).
                Independent nodes form antichain levels by topological depth.
L2  Registry    Five-atom rule tree (impact, stage, merge, gate, allowForce).
                Joins upstream and local rules per atom (stricter wins).
                Hoists global prerequisites, marks structural aggregators
                (written rather than text-merged), and attaches gates.
L3  Diff kinds  Classifies each changed path as Add, Update, or Delete.
                Pure additions cannot conflict with local edits; deleted
                nodes leave only after their last consumer is rewired.
L4  Moves       Rename/move index between base and target adds ordering edges
                (destination arrives before source departs) where they do not
                contradict L1 hard edges.
L5  Assertion   Validates 100% diff coverage, acyclicity, comparator axioms
                (antisymmetry and transitivity), and names all deletions
                before a single byte is written to disk.
```

### Planning criteria (C1-C6)

| # | Criterion | Statement |
|---|---|---|
| C1 | Prerequisites first | No node precedes the global configuration or dependency definitions required to restore or validate it |
| C2 | Arrival before departure | No stage removes a symbol or file from its old home before its destination stage has merged |
| C3 | Dependency before consumer | A node merges before any node that depends on it |
| C4 | Additions never conflict | A path of kind `Add` meets no local edit by definition |
| C5 | Determinism | Identical `(base, target, current, registry)` inputs yield the exact same plan; unordered ties break by path |
| C6 | Green gated prefixes | After every gated stage prefix, the repository passes its assigned verification gate |

## 3. Persistent saga state machine

Execution is a state machine over plan nodes, not a stateless loop.

```mermaid
stateDiagram-v2
    [*] --> Merging : plan validated and journaled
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

### Stage phases

For each node in plan order:

1. `Merging` applies the three-way delta (`base` to `target` over `current`) for the node's paths. Files changed on both sides pass through any registered pre-merge layout normalizer so formatting alone does not cause conflicts. Unresolved conflicts stay as unmerged entries in the Git index (`MERGE_HEAD`); the run records the conflict set and stops in `Conflicted`.
2. `Adapting` runs on every node after a clean or resolved merge, applying deterministic adjustments derived solely from `base` and `target` (moved-symbol rewrites or structural aggregator updates) with no guesses or prompts.
3. `Checking` runs the verification gate assigned to the node (or skips it if ungated or `--no-gate`). The final node of a plan is always checked unless explicitly skipped. Inside `Checking`, domain strategies can propose revertible inferred-repair rounds ordered by certainty, dropping ambiguous or cycle-creating repairs before prompting.
4. `Advising` prints actionable hints for failures that neither adaptation nor inferred repair resolved, naming the exact high-blast-radius files touched in the stage.
5. On green, the stage moves to `Committed` and advances; on red after `Advising`, the saga enters `PausedOnGate` **without rolling back the working tree**.

### Journal and resume (`--continue`)

The validated plan and current saga state persist on disk (scoped per branch, excluded from Git). Subsequent runs read the stored plan instead of re-deriving it, so manual edits between stages cannot shift paths across stages.

`--continue` verifies three preconditions before advancing:

1. No Git merge is open with unmerged index entries.
2. The persisted saga state is intact and matches the stored plan.
3. When resuming from `PausedOnGate`, the stage's verification gate passes.

A moved `HEAD` is never an error: commits made by the developer while fixing a paused stage are legal history, and the next stage merges cleanly over them.

## 4. Expected outcomes and exit codes

Expected failures print a one-line problem statement and remedy, never a stack trace.

| Outcome | Exit code |
|---|---|
| All stages merged and verified | `0` |
| Validation error (unclassified path, cycle, broken comparator axiom, invalid registry) or failed verification gate (`PausedOnGate`) | `1` |
| Unresolved Git index conflicts (`Conflicted`), with `allowForce: false` files and their `rationale` | `2` |
