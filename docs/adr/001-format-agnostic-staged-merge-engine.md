# ADR-001: Staged merge engine independent of file formats

English | [Русский](001-format-agnostic-staged-merge-engine.ru.md)

**Status:** Proposed (concept, `0.1.0-beta.1`), 2026-12-17. Open to finding internal contradictions before implementation; external modules and scripts are deferred to a separate ADR.

**Author:** Vladimir Savkin

## Context

Projects often take updates from an external source — a template, a code generator, or a shared skeleton — that shares no Git commit history with the working repository. Merging the delta from `base` to `target` over a modified tree (`current`) in one patch mixes local changes with files that have a wide blast radius: root build configs, central dependency files, workspace manifests, and global formatter rules.

When one wide-blast file merges poorly, errors appear across unrelated parts of the repository, far from the file that caused them. Existing updaters either apply one monolithic patch or hardcode folder names and file formats inside the binary. Hardcoded rules break as soon as a repository changes its layout, and cannot answer why a given file landed in a given stage.

## Proposed decision

Keep two things separate: **what a file is** (facts in a registry) and **what the engine does with it** (planning and staged execution).

The `syncup` core names no programming language, build tool, or directory layout. Given three snapshots (`base`, `target`, `current`) and a merged rule registry, it derives a deterministic acyclic stage graph in memory before touching disk, then runs that graph as a state machine persisted per branch.

### 1. Five file properties and rule merging

Each classified file carries five independent properties (atoms). Domain classes (such as `composable`, `structural-aggregator`, `cascading`, `mergeable`, `atomic`, `opaque`) are shorthand presets of these five properties rather than branches in core code.

| Property | Values (strictest first) | Meaning |
|---|---|---|
| `impact` | `both`, `horizontal`, `vertical`, `none` | Reach of a break in this file: whole repository, sibling units, subtree below it, or itself only |
| `stage` | `self`, `anchor`, `absorbed` | Own stage, owner of a batch stage, or absorbed into its enclosing anchor's batch |
| `merge` | `manual-only`, `preserve-user`, `structural`, `auto` | How a three-way conflict on this file is settled |
| `gate` | `true`, `false` | Whether the stage touching this file runs a verification check before the next stage starts |
| `allowForce` | `false`, `true` | Whether `--force` can take the upstream side on conflict |

Rules form a tree (`hierarchy` and `children`). An `absorbed` file belongs to the deepest `anchor` covering its path; a child rule carves its scope out of its parent.

When upstream rules and local team rules match the same path, each property is merged independently by taking the stricter value (for `impact`, `vertical` combined with `horizontal` yields `both`). Commutativity, associativity, and idempotence of this merge rule are verified in [`spec/verify_planner.py`](../../spec/verify_planner.py).

The registry schema is open: unknown fields are ignored, and an unknown preset degrades to the safest default (`opaque`: `allowForce: false`, no automatic repair).

### 2. Sandboxed scope and ordering functions

Properties alone cannot express domain dependency graphs (package references, imports, or workspace links). A rule can attach two read-only functions:

- `getScope(self, snapshots)` — which other paths belong to this stage's batch;
- `compareTo(self, other, snapshots)` — which of two paths merges first.

Both run in a sandbox with no disk, network, subprocess, environment, or clock access; they read only the three in-memory snapshots (`base`, `target`, `current`). File I/O, Git operations, and verification commands stay in the core or explicit host hooks.

### 3. Four checks before writing to disk

Before modifying any file, the planner checks four invariants in memory:

1. Every changed path from `base` to `target` falls into a stage; an unclassified path stops the run and prints its name.
2. Hard constraints (dependency edges, rule-tree parent-child edges, move edges) bound the order, and soft claims (`impact`, tree position, `compareTo`) sort only within those bounds; a soft claim contradicting a hard edge is reported and dropped.
3. Each `compareTo` function is tested on generated pairs and triples for antisymmetry and transitivity; a broken axiom refuses the plan, naming the offending pair.
4. Any cycle in hard constraints refuses the plan; unordered nodes break ties by path so identical inputs always produce the same plan.

### 4. Two execution rules

1. `allowForce: false` holds even when `--force` is passed: the file stays conflicted in the Git index and prints its `rationale`.
2. A failed verification gate never rolls back the working tree: the run stops in `PausedOnGate`, keeps all written files, treats developer commits made while fixing the break as legal history, and resumes on `--continue`. Only a failed inferred-repair round reverts itself.

## Open questions to resolve before implementation

### Q1. Front-stage hoist or single-consumer coupling

In [`spec/verify_planner.py`](../../spec/verify_planner.py), placing a breaking single-consumer config file into stage 0 (`root`) while its sole consumer merges later is `unsat` under the invariant that every gated prefix compiles (C6). Placing it in the consumer's stage is `sat`.

How should a format-agnostic core tell a repository-wide file (stage 0) apart from a config file that belongs to one consumer, without parsing domain formats itself? Two candidates: model dependency edges uniformly across all files (not only modules), or let `getScope` bind the config to its consumer's batch.

### Q2. Grouping independent nodes by depth (`ByLevels`) or running one node per stage

On a 14-unit dependency DAG in [`spec/verify_planner.py`](../../spec/verify_planner.py), `z3.Optimize` finds a minimum of 6 stages (5 depth levels plus `root`) instead of 15 flat stages — 2.5x fewer verification gates. Grouping a whole depth level into one stage, however, widens the blast radius of a conflict or red gate inside that level.

Should the default be depth levels (`O(depth)`), single nodes (`O(V)`), or a policy that groups ungated nodes while isolating gated ones?

### Q3. External modules and scripts (`syncup-<domain>`) — deferred to a separate ADR

We know the required properties of external modules and scripts (no I/O in planning queries, determinism, dependency extraction, `getScope` and `compareTo`, optional adaptations and gates), but their structure, packaging, and language are not chosen yet.

A dedicated ADR will decide between Rust crate traits, WASM/WASI modules, subprocess JSON-RPC, or an embedded scripting language, along with permissions, versioning, and distribution.

### Q4. `MERGE_HEAD` across multiple stages

Git expects a single merge commit to clear `MERGE_HEAD`. In a multi-stage run, stage 2 can conflict while stages 3..N have not merged yet.

Should each passing stage create a checkpoint commit (clearing `MERGE_HEAD` cleanly, with optional squash at the end), or should `syncup` avoid commits until the end and manage conflict state separately?

### Q5. `merge: atomic` and post-merge adaptation

When a file is marked `atomic` (no line-by-line merge, whole-or-stop), it is open whether deterministic adaptations (`Adapting`) are allowed to edit it after conflict resolution, or whether `atomic` forbids all automated edits.

## Consequences (if accepted)

- Supporting a new stack requires a `syncup-<domain>` package and registry instead of modifying the core engine.
- Repositories with unclassified files, dependency cycles, or broken comparators stop before any write; teams fix the rule or resolver rather than debugging a half-merged tree.
- Existing tools (such as `dotskit` in a future v5) can reuse their registry and strategies on top of `syncup`.
- Cost: pre-write verification and sandboxed extensions add upfront specification work and boundary complexity (Q3) compared to ad-hoc merge scripts.
