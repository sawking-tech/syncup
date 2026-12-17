# ADR-001: Format-agnostic staged merge engine — five-atom registry, rule tree, and isolated resolvers

**Status:** Proposed (Concept / Early Beta), 2026-12-17 — high-level concept open for internal contradiction audit before implementation; external modules and scripts are deferred to a separate ADR.

**Author:** Vladimir Savkin

## Context

Software repositories often receive updates from an external source — a project template, a code generator, a shared platform skeleton, or a vendored layout — that shares no Git commit history with the target repository. Applying the delta between two upstream snapshots (`base` and `target`) over a modified working tree (`current`) as a single monolithic merge mixes localized edits with high-blast-radius files: root build configurations, central dependency lockfiles, workspace manifests, and global linter or formatter rules.

When a high-blast-radius file merges poorly, errors surface across unrelated parts of the repository, far from the file that caused them. Existing template updaters either merge everything at once or hardcode folder names and file formats inside the tool binary. Hardcoded layout rules break as soon as a repository deviates from the expected directory tree, and cannot explain why a given file landed in a given stage.

## Decision (Proposed)

Separate two concerns completely: **what a file is** (declarative data in a registry) and **what the engine does with it** (format-agnostic planning and execution).

The `syncup` core is blind to programming languages, build systems, and folder conventions. It accepts three in-memory tree snapshots (`base`, `target`, `current`) and a merged rule registry, derives a deterministic acyclic execution graph before writing a single byte, and runs that graph as a persistent state machine.

### 1. Five independent atoms and lattice join

Every classified file is described by five independent properties (atoms). Domain presets (such as `composable`, `structural-aggregator`, `cascading`, `mergeable`, `atomic`, `opaque`) are shorthand combinations of these five atoms rather than hardcoded engine branches.

| Atom | Values, strictest first | Semantics |
|---|---|---|
| `impact` | `both`, `horizontal`, `vertical`, `none` | Reach of a break in this file: entire repository, sibling nodes, subtree below it, or itself only |
| `stage` | `self`, `anchor`, `absorbed` | Owns an isolated stage, owns a batch stage, or merges inside its enclosing anchor's batch |
| `merge` | `manual-only`, `preserve-user`, `structural`, `auto` | How a three-way conflict on this file is settled |
| `gate` | `true`, `false` | Whether the stage touching this file must pass a verification check before the next stage starts |
| `allowForce` | `false`, `true` | Whether `--force` may overwrite a conflict with the upstream side |

Rules form a hierarchy (`hierarchy` / `children`). An `absorbed` path belongs to the deepest `anchor` whose scope covers it; a child rule carves its territory out of its parent.

Upstream rules and local team overrides are merged **atom by atom as a join-semilattice**, where the stricter value always wins on each atom independently. A team can tighten `allowForce` to `false` without restating `impact` or `gate`. For `impact`, the join is a 2-bit union (`vertical | horizontal = both`). Commutativity, associativity, and idempotence of all five atom joins are verified in [`spec/verify_planner.py`](../../spec/verify_planner.py).

The registry schema is open: unknown properties are ignored, and an unknown preset degrades to the safest defaults (`opaque`: `allowForce: false`, no automatic repair).

### 2. Sandboxed resolvers for domain knowledge

Atoms cannot express domain-specific dependency graphs (such as package references, module imports, or workspace membership). A rule may attach an isolated resolver that answers two pure queries:

- `getScope(self, snapshots)` — which other paths belong to this node's batch;
- `compareTo(self, other, snapshots)` — which of two paths should merge first.

Resolvers run under a strict capability boundary: **no disk, no network, no subprocesses, no environment variables, no clock**. They read only the three in-memory snapshots (`base`, `target`, `current`). All file I/O, Git operations, and verification commands stay in the core or explicit host-controlled hooks.

### 3. Four planning invariants (pre-write validation)

Every stage is built, ordered, and checked in memory before the working tree is modified:

1. **100% diff coverage.** Every changed path in `base -> target` must fall into a stage. An unclassified path stops the run and prints its path before any file is written.
2. **Hard constraints dominate soft preferences.** Hard constraints are verifiable structural facts (dependency graph edges, rule-tree parent-child relations, move edges from old home to new home). Soft preferences are rule claims (`impact`, tree position, `compareTo`). Hard constraints bound the partial order; soft preferences sort within those bounds. A soft claim contradicting a hard constraint is reported and dropped rather than creating a cycle.
3. **Comparator axioms are tested.** The core tests each resolver's `compareTo` against generated pairs and triples for antisymmetry and transitivity. A broken axiom refuses the plan, naming the resolver and the offending pair.
4. **Acyclicity and determinism.** A cycle in hard constraints refuses the plan before any write. Unordered nodes break ties deterministically by path, so identical inputs always yield an identical plan.

### 4. Two execution invariants

1. **`allowForce: false` is honoured unconditionally.** Even when `--force` is passed, a file with `allowForce: false` keeps its conflict in the Git index and prints its `rationale`.
2. **A red verification gate does not roll back.** When a stage fails its gate after adaptation and advice, the saga persists `PausedOnGate` on disk and leaves the working tree intact. The developer fixes the break, commits as needed (a moved `HEAD` between stages is legal history), and runs `--continue`. Only an individual failed inferred-repair round is reverted, leaving prior work intact.

## Open questions and potential contradictions (audit agenda)

This ADR is `Proposed` specifically because the following five design tensions are not yet closed and must be resolved (and checked in Z3 where applicable) before locking the v1 core contract:

### Q1. Global hoist (`stage: self` / front-stage) vs single-consumer coupling

Formal Z3 verification ([`spec/verify_planner.py`](../../spec/verify_planner.py)) demonstrated that hoisting a breaking dependency-version file into stage 0 (`shared`) while its sole consumer merges in a later stage violates the invariant "every gated prefix compiles" (`UNSAT`). Coupling a single-consumer configuration file to its consumer's stage is `SAT`.

**Open question:** How does a format-agnostic core distinguish a truly repository-wide file (must merge at stage 0 before anything else) from a scoped configuration file that only affects one consumer node, without leaking domain-specific parsing into the core? Candidate directions:
- represent dependency edges uniformly between *all* files (not only modules), so the DAG naturally places a single-consumer file alongside its consumer;
- let `getScope` bind the configuration file into the consumer's anchor batch, overriding a broad parent rule.

### Q2. Stage granularity: antichain levels (`ByLevels`) vs per-node execution

On a 14-node dependency DAG, `z3.Optimize` proves that grouping independent nodes by topological depth (antichain levels) reduces gated stages from 15 to 6 (2.5x fewer build/test gates). However, merging an entire antichain level in one stage increases the blast radius of a conflict or failed gate inside that level.

**Open question:** Should the core default to antichain levels (`O(depth)` stages), per-node stages (`O(V)`), or make level contraction an explicit planner policy (for example: contract independent ungated nodes, isolate gated nodes)?

### Q3. External modules, scripts, and adapter boundary (`syncup` vs `syncup-<domain>`) — deferred to a dedicated ADR

We know the **required properties** of external modules and scripts (strict capability sandbox, determinism, domain graph extraction, `getScope`/`compareTo`, optional adaptations and gates), but their **internal structure, format, and implementation language** are not designed yet and represent an independent architectural challenge.

**Open question (for a dedicated follow-up ADR):** What structure and language should external modules and scripts use (for example Rust crate traits, WASM/WASI components, subprocess JSON-RPC, or an embedded scripting language), and how are their permissions, versioning, and distribution governed?

### Q4. `MERGE_HEAD` lifecycle across a multi-stage saga

Git's native conflict resolution (`MERGE_HEAD` + unmerged index entries) assumes a single merge commit closes the merge state. In a multi-stage saga, stage 2 may conflict while stages 3..N have not started yet.

**Open question:** Does each passing stage produce a checkpoint commit on the working branch (cleanly closing `MERGE_HEAD` after each stage, with optional squash at the end), or should `syncup` avoid creating commits until the end? If it avoids commits, how does `MERGE_HEAD` remain valid across multiple stages without losing earlier resolved work?

### Q5. `merge: atomic` vs `exact` adaptation contract

When a file is marked `atomic` (no line-by-line merge, whole-or-stop), it is unclear whether deterministic post-merge adaptations (`Adapting` phase) are still permitted to touch it, or whether `atomic` forbids all automated edits after conflict resolution.

## Consequences (if accepted)

- The core engine contains no language, build-tool, or folder-name logic; new ecosystems enter via `syncup-<domain>` packages.
- Every stage in a generated plan is traceable to the exact registry entries and dependency edges that produced it.
- Unclassified files, cyclic constraints, and broken comparators fail fast in memory before the working tree is touched.
- Existing tools (such as `dotskit` in a future v5) can migrate onto `syncup` by supplying their existing registry and domain strategies without rewriting the merge runtime.
