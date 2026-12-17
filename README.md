# syncup

English | [Русский](README.ru.md)

> **Status: Early beta / concept (`0.1.0-beta.1`).** Architecture, invariants, and Z3 specs are in active design review. External modules, scripts, and adapter protocols (`syncup-<domain>`) are not designed yet and will be covered in a dedicated ADR.

Format-agnostic three-way tree merge engine.

`syncup` merges changes between two upstream snapshots (`base` -> `target`) into a live Git working tree (`current`) that shares no commit history with them — stage by stage, checking invariants after each gated stage and leaving unresolved conflicts natively in the Git index.

## How it works in 10 seconds

```mermaid
flowchart LR
    Base["base (old snapshot)"] --> Diff["Delta (base -> target)"]
    Target["target (new snapshot)"] --> Diff
    Current["current (your Git repo)"] --> Planner["Planner (L1-L5, in memory)"]
    Rules["Rule registry (5 atoms)"] --> Planner
    Diff --> Planner
    Planner -->|"100% coverage & DAG verified"| Saga["Stage 1 -> Stage 2 -> ... -> Stage N"]
    Saga -->|"conflict"| Git["Git index (MERGE_HEAD)"]
    Saga -->|"red gate"| Pause["Pause (no rollback)"]
    Git -->|"resolve + --continue"| Saga
    Pause -->|"fix + --continue"| Saga
```

## Core properties

- **No shared Git history required.** Works on rendered templates, code generators, vendored trees, or Git branches (`base` and `target` can be directory paths or Git refs).
- **Five-atom rule registry.** Files are classified by five independent atoms (`impact`, `stage`, `merge`, `gate`, `allowForce`) in a rule tree; upstream and local rules join by strictness per atom.
- **Pre-write validation.** Before writing a single byte, the planner verifies 100% diff coverage, DAG acyclicity, and comparator axioms (`compareTo` antisymmetry and transitivity).
- **Sandboxed resolvers.** Domain ordering and scope logic (`getScope`, `compareTo`) runs read-only over three in-memory snapshots with no disk, network, or process access.
- **Non-rollback saga & Git-native conflicts.** A failed gate pauses without rolling back your tree; developer commits between stages are legal history. Conflicts stay in Git's index for any IDE merge tool, and `allowForce: false` files never overwrite silently.

## Ecosystem

- `syncup` — format-agnostic core engine (planned in Rust) and formal Z3 specs
- `syncup-<domain>` — stack-specific rules, resolvers, adaptations, and gates (e.g. `syncup-dotnet`, `syncup-go`, `syncup-ts`)

## Documentation

- [ADR-001: Format-agnostic staged merge engine](docs/adr/001-format-agnostic-staged-merge-engine.md) *(Proposed)*
- [Engine mechanics](docs/architecture/engine.md)
- [Initial tool contracts](docs/architecture/contracts.md)
- [Formal Z3 planner specification](spec/README.md)

## License

MIT
