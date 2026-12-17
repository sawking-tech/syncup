# syncup

English | [Русский](README.ru.md)

> Status: early beta concept (`0.1.0-beta.1`). The design, invariants, and Z3 specs are under review; external extensions and the trusted call registry are specified in ADR-002, while transport for host-privileged operations remains open.

`syncup` merges changes from a baseline upstream snapshot (`base`) to a newer one (`target`) into a live Git working tree (`current`) that shares no commit history with them. Instead of dropping one large patch, the engine merges stage by stage (build configs and package versions first, then shared libraries, then services), runs verification gates, and pauses near the cause when a gate fails.

## Workflow overview

```mermaid
flowchart LR
    Base["base (old snapshot)"] --> Diff["Delta (base to target)"]
    Target["target (new snapshot)"] --> Diff
    Current["current (your Git repo)"] --> Planner["In-memory planner"]
    Rules["Rule registry (file properties)"] --> Planner
    Diff --> Planner
    Planner -->|"100% coverage and plan verified"| Run["Stage 1 -> Stage 2 -> ... -> Stage N"]
    Run -->|"conflict"| Git["Git index (MERGE_HEAD)"]
    Run -->|"red gate"| Pause["Pause (no rollback)"]
    Git -->|"resolve and --continue"| Run
    Pause -->|"fix and --continue"| Run
```

## Core properties

- No shared Git history required: `base` and `target` accept directory paths (templates, code generators, vendored trees) or Git refs.
- Files carry independent properties (`impact`, `stage`, `merge`, `gate`, `allowForce`, optional `adaptOnManual`) in a rule tree; when upstream and team rules match, the stricter value wins per property.
- Pre-write validation runs in memory before touching disk: 100% diff coverage, node scopes never partially overlap or duplicate under distinct `node_id`s, hard edges form no cycles, and `compareTo` axioms hold.
- Read-only queries in Starlark (`PlanFragment`, `buildIndex`, `compareTo`) inspect only three in-memory snapshots — with no disk, network, process, or clock access; host commands pass through a local trusted call registry.
- A failing gate pauses without rolling back the tree; developer commits between stages stay valid history, conflicts stay in the Git index for IDE merge tools, and `allowForce: false` files hold even under `--force`.

## Ecosystem

- `syncup` — format-agnostic core engine (planned in Rust) and formal Z3 specs.
- `syncup-<domain>` — domain packages bundling a rule registry, read-only queries, and host-privileged operations per stack (`syncup-dotnet`, `syncup-go`, `syncup-ts`).

## Documentation

- [ADR-001: Staged merge engine independent of file formats](docs/adr/001-format-agnostic-staged-merge-engine.md) *(Proposed)*
- [ADR-002: Unified external operations interface and trusted call registry](docs/adr/002-external-operations-and-trusted-registry.md) *(Proposed)*
- [Engine mechanics](docs/architecture/engine.md)
- [Initial tool contracts](docs/architecture/contracts.md)
- [Formal engine specifications](spec/README.md)

## License

MIT
