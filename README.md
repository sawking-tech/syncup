# syncup

English | [Русский](README.ru.md)

> Status: early beta (`0.1.0-beta.1`). The format-agnostic Rust core (`crates/syncup-core`) is implemented with 203 isolated tests and a 70% branch coverage CI gate; the rule registry, Starlark query runtime, and CLI are next, while transport for host-privileged operations in ADR-002 remains open.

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
- Files carry independent properties (`impact`, `stage`, `merge`, `gate`, `allowForce`, `priority`, optional `adaptOnManual`) in a rule tree; when upstream and team rules match, the stricter value wins per property.
- Pre-write validation runs in memory before touching disk: 100% diff coverage, node scopes never partially overlap or duplicate under distinct `node_id`s, and hard edges form no cycles.
- Read-only queries in Starlark (`PlanFragment`, `buildIndex`) inspect only three in-memory snapshots — with no disk, network, process, or clock access; host commands pass through a local trusted call registry.
- A failing gate pauses without rolling back the tree; developer commits between stages stay valid history, conflicts stay in the Git index for IDE merge tools, and `allowForce: false` files hold even under `--force`.

## Ecosystem

- `syncup` — format-agnostic core engine in Rust (`crates/syncup-core`) and formal Z3 specs.
- `syncup-<domain>` — domain packages bundling a rule registry, read-only queries, and host-privileged operations per stack (`syncup-dotnet`, `syncup-go`, `syncup-ts`).

## Documentation

- [ADR-001: Staged merge engine independent of file formats](docs/adr/001-format-agnostic-staged-merge-engine.md) *(Partially accepted)*
- [ADR-002: Unified external operations interface and trusted call registry](docs/adr/002-external-operations-and-trusted-registry.md) *(Partially accepted)*
- [Engine mechanics](docs/architecture/engine.md)
- [Core modules (`syncup-core`)](docs/architecture/core-modules.md)
- [Initial tool contracts](docs/architecture/contracts.md)
- [Formal engine specifications](spec/README.md)

## License

MIT
