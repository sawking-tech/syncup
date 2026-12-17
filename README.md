# syncup

English | [Русский](README.ru.md)

> Status: early beta concept (`0.1.0-beta.1`). The core design, invariants, and Z3 specifications are under review. External modules, scripts, and adapter protocols (`syncup-<domain>`) are deferred to a separate ADR.

Format-agnostic three-way tree merge engine.

`syncup` merges changes from an upstream baseline (`base`) to a newer snapshot (`target`) into a live Git working tree (`current`) that shares no commit history with them. It executes stage by stage, checks invariants after each gated stage, and leaves unresolved conflicts in the Git index.

## How it works

```mermaid
flowchart LR
    Base["base (old snapshot)"] --> Diff["Delta (base to target)"]
    Target["target (new snapshot)"] --> Diff
    Current["current (your Git repo)"] --> Planner["Planner (L1-L5, in memory)"]
    Rules["Rule registry (5 atoms)"] --> Planner
    Diff --> Planner
    Planner -->|"100% coverage and DAG verified"| Saga["Stage 1 -> Stage 2 -> ... -> Stage N"]
    Saga -->|"conflict"| Git["Git index (MERGE_HEAD)"]
    Saga -->|"red gate"| Pause["Pause (no rollback)"]
    Git -->|"resolve and --continue"| Saga
    Pause -->|"fix and --continue"| Saga
```

## Core properties

- Works without shared Git history: `base` and `target` accept directory paths (rendered templates, generators, vendored trees) or Git refs.
- Classifies files with five independent atoms (`impact`, `stage`, `merge`, `gate`, `allowForce`) in a rule tree, joining upstream and local rules by strictness per atom.
- Validates the full plan in memory before touching disk: 100% diff coverage, DAG acyclicity, and `compareTo` axioms (antisymmetry and transitivity).
- Runs domain scope and ordering resolvers (`getScope`, `compareTo`) read-only over three in-memory snapshots, with no disk, network, or process access.
- Pauses on a failed gate without rolling back the tree; developer commits between stages stay valid history, conflicts remain in the Git index for any IDE merge tool, and `allowForce: false` files keep their conflict even under `--force`.

## Ecosystem

- `syncup` — format-agnostic core engine (planned in Rust) and formal Z3 specs.
- `syncup-<domain>` — stack-specific rules, resolvers, adaptations, and gates (for example `syncup-dotnet`, `syncup-go`, `syncup-ts`).

## Documentation

- [ADR-001: Format-agnostic staged merge engine](docs/adr/001-format-agnostic-staged-merge-engine.md) *(Proposed)*
- [Engine mechanics](docs/architecture/engine.md)
- [Initial tool contracts](docs/architecture/contracts.md)
- [Formal Z3 planner specification](spec/README.md)

## License

MIT
