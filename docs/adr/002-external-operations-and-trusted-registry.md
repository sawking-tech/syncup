# ADR-002: Unified external operations interface and trusted call registry

English | [Русский](002-external-operations-and-trusted-registry.ru.md)

**Status:** Partially accepted (`0.1.0-beta.1`, 2026-12-18) — in-core `TrustedOp` / `TrustedRegistry` validation, path traversal and CLI flag-injection guards, and direct `exec` execution are accepted and implemented in `crates/syncup-core`; Starlark query runtime, on-disk trusted registry format and approval flow, and external operation transport remain proposed. Expands [ADR-001](001-format-agnostic-staged-merge-engine.md).

**Author:** Vladimir Savkin

## Context

The `syncup` core knows nothing about programming languages, build systems, or file formats ([ADR-001](001-format-agnostic-staged-merge-engine.md)). Yet a real merge run relies on domain logic at every step: building dependency graphs, normalizing syntax before merging, applying post-merge adaptations, repairing failures, and running verification gates.

Adding a dedicated core interface for each step bloats the core with special-case contracts. At the same time, operations that modify files or invoke external CLIs (`dotnet format`, `dotnet build`, custom scripts) open vectors for command substitution, flag injection via filenames, and arbitrary code execution through build scripts.

## Decision

### Unified extension registration

All external extensions register through a single contract and split into two trust classes: read-only queries in Starlark for planning, and host-privileged operations for mutating files or running host tools. Each extension declares a unique name, the context inputs it expects, and one of a fixed set of return types:

- a partial plan (`PlanFragment`) for `plan_for_files`;
- a symbol index (`SymbolIndex`) for `buildIndex`;
- a stage partition (`StagePartition`) for a custom `slicer`;
- a check outcome (`CheckResult`) for a verification gate;
- a status (`ok`, `applied`, `stop`, or `error`) for all other host-privileged operations.

The core never parses file contents internally; it passes the requested inputs and dispatches strictly on the return type.

### Trust boundary between queries and host operations

Read-only queries run during planning with zero host privileges. They see only the three in-memory snapshots (`base`, `target`, `current`) and have no disk, network, process, or environment access (`plan_for_files`, `buildIndex`, custom `slicer`). Because they cannot change files, read-only queries can update alongside upstream without manual approval.

Host-privileged operations cover every step that creates, edits, deletes, or bulk-transforms files, or invokes host CLIs across preflight checks, pre-merge normalization, structural merge, regeneration, post-merge adaptation, verification gates, and compensation rounds (phase numbers are defined in [engine mechanics](../architecture/engine.md)). Even though a verification gate returns `CheckResult`, it executes host build and test processes with filesystem side effects, so it stays in the host-privileged class.

### Explicit plan steps and Starlark

Read-only queries are written in **Starlark** and executed in-process via `starlark-rust`. The language specification itself forbids filesystem, network, clock, `while` loops, and recursion. Evaluated modules freeze into immutable structures (`FrozenModule`) and execute concurrently across Rust threads without locks. To guard against CPU hangs or memory spikes from large allocations or nested `for` loops, the core enforces an explicit step budget, memory cap, and per-module timeout.

After merging fragments and slicing stages, the planner materializes every host-privileged operation call as an explicit step in the plan. The executor walks those steps in order without special branches for formatters, adapters, or gates.

### Local trusted call registry

Running host-privileged operations is controlled by a local trusted call registry inside `current`. That file is protected against silent updates from `target` (`allowForce: false`, `gate: true`) and its planned calls stand out in `syncup plan` before any disk write.

1. Each external CLI command template is fixed in the local trusted call registry, while the plan passes only typed inputs such as validated stage file paths.
2. Every file path passed to a command is validated relative to the repository root (rejecting `..` traversal and control characters) and placed after `--` so filenames cannot inject CLI flags.
3. Host commands execute directly (`exec`, never `sh -c`) and cannot invoke executables newly introduced by `target`.
4. Before writing the first file, the planner checks every host-privileged operation named in the plan against the local trusted call registry and rejects unknown names (verified in [`spec/engine_model.py`](../../spec/engine_model.py)).
5. Keeping all executable bindings in one compact file gives human reviewers and automated review tools a single audit surface.

## Considered alternatives

| Alternative | Why not |
|---|---|
| Dedicated core interfaces for formatters, repairs, and gates | Fixes the stage taxonomy in the core; every new domain step forces core API edits |
| Runtime event hooks with glob filters | Hides which commands will run until execution time and breaks pre-write plan transparency |
| Let `target` declare executable commands directly | Turns a compromised upstream release into silent code execution on developer laptops and CI |
| Forbid external host-privileged operations | Excludes real stack tooling (`dotnet format`, `dotnet sln`, `go mod tidy`, `cargo update`) |
| TypeScript (`oxc` with `rquickjs` or `Boa`) for read-only queries | Strong IDE types, yet JS lacks specification-level hermeticity and adds two runtime subsystems |
| Lua or Luau (`mlua`) for read-only queries | Proven sandbox, yet pulls C/C++ into cross-compilation and uses 1-based indexing |
| Rhai in pure Rust for read-only queries | Lightweight crate, yet an uncommon dialect outside Rust |
| WASM for read-only queries | Compiled binaries are unreadable in Git diffs and block cheap text review |

## Risks and mitigations

| Risk | What happens | Mitigation |
|---|---|---|
| Upstream adds a malicious command name | Run tries to execute an attacker-controlled CLI | Rejected before disk writes: name is absent from the local trusted call registry |
| Flag injection or path traversal via filenames (`--exec=...`, `../...`) | Trusted CLI parses a filename as an option or escapes the repository | Command template is fixed in the local trusted call registry; paths are normalized inside root and passed after `--` without a shell |
| Attacker code in build scripts (`Directory.Build.targets`, `package.json`, `build.rs`) under a trusted gate | Trusted `dotnet build` or `npm test` runs merged attacker code | The trusted call registry alone cannot block build-file execution: build files must carry `manual-only` or `allowForce: false` in the rule registry and pass review before the gate |
| Starlark query stalls CPU or exhausts memory | Planning hangs or hits OOM | Step budget, memory cap, and per-module timeout enforced in `starlark-rust` |
| Subtle malicious edit in a pull request touching the trusted call registry | Reviewer misses a dangerous command change | Trusted call registry stays compact and protected with `allowForce: false` for focused review |
| Host binary on developer machine is already compromised | Local CLI executes malicious code on disk | Outside registry scope; mitigated by OS/SDK provenance and package supply-chain checks |

## Consequences

- The core maintains one extension contract instead of per-phase APIs, and `syncup plan` displays every host-privileged operation before modifying disk.
- Authors of `syncup-<domain>` domain packages must separate graph analysis from file mutations into read-only queries and host-privileged operations.
- Every new host-privileged operation introduced by `target` blocks unattended runs (including CI) until approved in the local trusted call registry, and adding a new return type requires updating the core.
- Starlark resembles Python without `while`, recursion, `class`, `try/except`, or I/O modules, so authors hit Python muscle-memory friction and rely on `starlark-rust` sources where docs are sparse.
- Teams maintain the local trusted call registry and protect build definitions in the rule registry as reviewed danger-zone artifacts.

## Open questions

### Transport for host-privileged operations

Read-only queries run in-process via `starlark-rust`. External host-privileged operations still need a transport choice between one-shot CLI invocations and a persistent JSON-RPC `stdio` adapter for heavy ecosystems.

### Approving updated operations across upstream releases

When `target` adds or changes a host-privileged operation, the run stops before writing and prints the mismatch. A low-friction approval flow without manual config copying remains to be designed.

### Working-directory isolation for pre-merge formatters

Pre-merge style normalizers operate on three temporary file copies. Whether an isolated temporary directory without access to the live repository works across all stacks remains to be verified.
