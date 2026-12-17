# ADR-001: Staged merge engine independent of file formats

English | [Русский](001-format-agnostic-staged-merge-engine.ru.md)

**Status:** Proposed (concept, `0.1.0-beta.1`), 2026-12-17. The extension contract and trusted call registry are specified in [ADR-002](002-external-operations-and-trusted-registry.md).

**Author:** Vladimir Savkin

## Context

Projects often pull updates from an external template, code generator, or shared skeleton that shares no Git commit history with the working repository. Applying the delta from `base` to `target` over `current` in a single patch mixes local edits with files that have a wide blast radius, such as root build configs, central dependency manifests, and shared formatting rules.

When a wide-impact file merges poorly, build failures show up across unrelated parts of the repository far from the root cause. Existing updaters either apply one monolithic patch or hardcode folder names and file formats inside the binary. Hardcoded rules break when a repository changes layout and cannot explain why a file landed in a given stage.

## Proposed decision

`syncup` applies updates stage by stage rather than in a single patch. Wide-impact configuration files merge first, followed by shared libraries, and finally downstream services. After each gated stage, the engine runs a verification gate so failures stop close to their cause instead of after hundreds of files. Rather than hardcoding layouts, the engine takes file facts and dependency edges from a rule registry and read-only queries in Starlark. It validates the full plan in memory before touching disk and runs host commands only from a local trusted call registry ([ADR-002](002-external-operations-and-trusted-registry.md)).

```mermaid
flowchart TD
    In["base, target, current + rule registry"] --> Props["File properties + PlanFragment"]
    In --> Queries["Read-only Starlark queries"]
    Props --> Validate["In-memory plan validation"]
    Queries --> Validate
    Validate --> Run["Staged execution with per-stage commits and journal"]
```

The `syncup` core knows nothing about programming languages, build tools, or directory layouts. Given three snapshots (`base`, `target`, `current`) and the merged rule registry, it builds a deterministic stage graph, checks it, and runs a journal-backed state machine per branch. The numbered execution phases and plan criteria live in [engine mechanics](../architecture/engine.md).

### File properties and rule merging

Each classified file carries five base properties plus `adaptOnManual` for reviewing post-merge edits on `manual-only` files. Domain presets (`composable`, `structural-aggregator`, `cascading`, `mergeable`, `atomic`, `opaque`) are shorthand bundles of these properties rather than special branches in core code.

| Property | Values from strictest to softest | Meaning |
|---|---|---|
| `impact` | `repo`, `subtree`, `none` | Soft implicit reach without explicit edges: whole repository before all, directory subtree below the file, or the file alone |
| `stage` | `self`, `anchor`, `absorbed` | Isolated stage of its own, owner of a batch stage, or absorbed into its enclosing anchor |
| `merge` | `manual-only`, `preserve-user`, `generated`, `structural`, `auto` | Merge mode: conflict whole, keep team side, regenerate after merge, structural 3-way merge, or standard 3-way merge |
| `gate` | `true`, `false` | Whether a verification gate runs after this stage |
| `allowForce` | `false`, `true` | Whether `--force` may pick the upstream side on conflict |
| `adaptOnManual` | `false`, `true` | Whether post-merge adaptation may stage a review conflict for a `manual-only` file after manual resolution (default `false`) |

Rules form a tree through `hierarchy` and `children`. An `absorbed` file joins the deepest enclosing `anchor`, while a child rule carves its scope out of its parent. Node policies inherit down to their files and aggregate up to the stage using the same merge rule.

When upstream rules and local team rules cover the same path or node, each property takes its stricter value. Because every property merges independently by strictness, reading order never changes the result; this join-semilattice holds universally over the policy domain in [`spec/verify_engine.py`](../../spec/verify_engine.py). Unknown registry fields are ignored, and an unknown preset degrades to `opaque` (`allowForce: false`, no automatic repair).

### File hierarchy and plan assembly

Relative paths across `base`, `target`, and `current` form the shared file hierarchy. On its matched sub-hierarchy, each read-only query in Starlark returns a partial plan `PlanFragment(nodes, edges, policy, ops)` with no global stage numbers, allowing parallel evaluation.

Read-only queries also provide a symbol index `buildIndex(snapshot)` across the three snapshots and an optional `compareTo(fileA, fileB)` function. From the index delta, the engine detects moved and deleted symbols for adaptation and compensation. The `compareTo` function orders any two files: `-1` places the first file earlier, `0` keeps both at the same tier, and `+1` places it later.

The core combines all `PlanFragment` values into one graph and splits it into stages via a pluggable read-only `slicer` (`by_levels` by default, swappable for `per_node` or a custom Starlark module). Scopes for distinct `node_id`s must be disjoint or strictly nested, which guarantees a unique minimal owner per path; this property is checked in Z3 on a 4-path model in [`spec/verify_engine.py`](../../spec/verify_engine.py).

| Relationship between node scopes | Core merge behavior |
|---|---|
| Disjoint | Nodes and edges combine into one graph |
| One scope strictly inside another | Inner node carves its paths out of the outer node |
| Identical `node_id` across fragments | Paths, edges, and operations merge into one node with stricter-wins policies |
| Partial overlap, identical scope under distinct `node_id`s, or hard cycle | Pre-write error naming both plugins and the conflicting paths |

Hard dependency edges project transitively across unchanged intermediate nodes before empty nodes drop out. A chain `A -> B -> C` therefore preserves ordering between `A` and `C` even when `B` has no diff paths. Read-only queries run in a sandbox with no disk, network, process, environment, or clock access, while all mutations and commands belong to host-privileged operations ([ADR-002](002-external-operations-and-trusted-registry.md)).

### Pre-write plan validation

Before modifying the first file, the planner checks four rules in memory.

1. Every path changed from `base` to `target` must land in a stage; an unclassified file stops the run and prints its path.
2. Hard edges from the dependency graph fix mandatory ordering, while soft claims (moves, `impact`, and `compareTo`) are added afterward only when they introduce no cycle; a contradicting soft rule is dropped with a warning, and peer `subtree` files in the same folder do not order against each other.
3. Active files are sampled to check reflexivity, antisymmetry, and transitivity of `compareTo`; an axiom failure rejects the plan naming the offending pair or triple, equal-tier nodes (`0`) stay in one `by_levels` stage, and intra-node sign disagreements are dropped with a warning.
4. Any cycle in hard edges rejects the plan, and independent nodes break ties by path so identical inputs always yield the same plan.

### Execution invariants

Once validated, the state machine executes stages sequentially while preserving four invariants.

1. Setting `allowForce: false` on a file or its node holds even under `--force`: the file stays conflicted in the Git index and prints its `rationale`.
2. Each green stage creates its own commit, clearing `MERGE_HEAD` before the next stage begins; after manual conflict resolution, `--continue` skips re-merging and advances straight to regeneration and checks.
3. During an active merge conflict, post-merge adaptation leaves the file untouched, and after manual resolution it skips `manual-only` files with a warning; when `adaptOnManual: true` is set, the adapter computes the edit in memory, stages a review conflict if the text differs, and pauses so `--continue` jumps directly to the verification gate without re-running adaptation.
4. A failed verification gate pauses without rolling back the working tree, keeps developer commits between stages as valid history, and re-runs gates on `--continue`; only a failed repair round reverts itself, and a stage commits only after every gate on it passes.

The full state diagram and numbered execution phases live in [engine mechanics](../architecture/engine.md).

## Considered alternatives

| Alternative | Why not |
|---|---|
| Apply the whole delta as one patch | Mixes root build configs with local edits; build failures surface far from their cause |
| Overwrite template files over `current` | Wipes out team customizations without three-way merging |
| Hardcode folders and order in the binary (as in `dotskit`) | Breaks when repository layout changes and forces core edits for every new stack |
| Discover stages on the fly without pre-write validation | Unclassified paths or dependency cycles surface only after partial writes to the tree |

## Consequences

- Each supported stack needs its own rule registry and `syncup-<domain>` domain package; the core refuses to guess stage boundaries or dependencies.
- Repositories with unclassified paths, hard cycles, duplicate scopes under distinct `node_id`s, or a broken `compareTo` block until the rule registry or query is fixed.
- Conflicts on `allowForce: false` files and failing gates must be resolved in place without automatic stage rollback.
- Separating read-only queries from host-privileged operations requires an explicit trust boundary, specified in [ADR-002](002-external-operations-and-trusted-registry.md).

## Open questions

### Rule registry file format and schema

The exact file format (TOML, KDL, or JSON), inheritance syntax under `hierarchy`, and local override rules in `current` remain to be specified.

### Sample cap for `compareTo` validation

The model in [`spec/engine_model.py`](../../spec/engine_model.py) checks comparator axioms on up to 64 sorted changed files. Large monorepos will need an explicit cap and sampling strategy that bounds planning latency.

### Live Git prototype spike

The executable model and Z3 proofs check planner and state-machine logic in memory. Real Git index stages, CRLF handling, and building a partially merged tree remain to be tested on a live repository.
