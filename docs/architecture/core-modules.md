# Core Modules (`crates/syncup-core`)

English | [Русский](core-modules.ru.md)

The `syncup-core` crate implements the format-agnostic staged merge engine defined in [engine.md](engine.md), [contracts.md](contracts.md), [ADR-001](../adr/001-format-agnostic-staged-merge-engine.md), and [ADR-002](../adr/002-external-operations-and-trusted-registry.md).

## Architecture and Design Patterns

`syncup-core` follows Clean Architecture and SOLID principles by separating domain rules and L1-L5 graph planning from I/O adapters and external Git tooling:

- `ports` — Dependency Inversion and Interface Segregation: high-level orchestration (`Engine`, `Planner`, `RunSaga`) depends only on focused trait abstractions (`GitWorkspace`, `PlanStore`, `StageSlicer`, `SymbolIndexProvider`) rather than concrete filesystem or `git` CLI types.
- `planner::PlanFragmentBuilder` and `executor::EngineBuilder` — Builder pattern separating immutable `PlanFragment` assembly and `Engine` wiring (Git workspace, journal store, slicer, index provider, operation registry, and merge strategies) from execution.
- `strategy::MergeStrategy` — Strategy pattern encapsulating W3 merge behavior per `MergeMode` behind an extensible `StrategyRegistry`.
- `saga::RunSaga` — Saga pattern owning branch-scoped journal state transitions (`RunStateDiagram`), pause/resume validation, and post-commit cleanup.

## Foundation and Planning Modules

### `error` (`src/error.rs`)
Defines typed domain and infrastructure failures (`CoreError`): path validation (`InvalidPath`, `PathEscape`), L1-L5 planning invariants (`DuplicateScope`, `NonNestedOverlap`, `UnclassifiedPaths`, `CycleDetected`, `InvalidSlicer`), security (`UntrustedOperation`), state transitions (`InvalidStateTransition`), journal/Git/transaction/diagnostics errors (`Diagnostics`), and trusted operation failures (`OperationFailed`).

### `path_safety` (`src/path_safety.rs`)
Prevents directory traversal and option-injection attacks across all user, snapshot, and CLI boundaries:
- `normalize_rel_path`: normalizes `\` to `/`, rejects empty strings, `.`/`..` traversal segments, UNIX roots, Windows drive prefixes (`C:\`), UNC paths, and control characters including NUL.
- `validate_cli_path`: extends `normalize_rel_path` by rejecting leading `-` so external tools cannot misinterpret file names as CLI flags.
- `ensure_inside_root`: resolves target paths relative to repository/sandbox root and blocks escapes via existing symlinks.

### `policy` (`src/policy.rs`)
Implements the ordered semilattice policy model (`FilePolicy`) and built-in class presets (`FileClass`):
- `FilePolicy`: holds `impact` (`None < Subtree < Repo`), `stage` (`Absorbed < Anchor < SelfStage`), `merge` (`Auto < Structural < Generated < PreserveUser < ManualOnly`), `gate` (`||`), `allow_force` (`&&`), `priority: Option<i32>` (`join_priority`: unset `None` yields to any explicit integer; two integers keep the maximum so higher priority runs earlier; unset defaults to `0` at L4 Layer 3), and `adapt_on_manual` (`&&`).
- `FileClass::from_preset_name` maps `composable`, `structural-aggregator`, `cascading`, `mergeable`, `atomic`, and `opaque` (with unknown presets degrading safely to `Opaque`).

### `snapshot` (`src/snapshot.rs`)
Handles content representation and repository diffing without language-specific parsers:
- `FileContent`: distinguishes UTF-8 `Text { text, bom, crlf }` (normalized internally to `\n` while preserving original BOM/CRLF metadata on write) from `Binary(Vec<u8>)` (triggered on NUL bytes or non-UTF-8 sequences).
- `Snapshots`: computes changed paths between `base` and `target`, classifies `DiffKind::{Add, Update, Delete}`, and identifies three-way collisions.
- `load_from_directory` / `SnapshotSource` / `diff_indices` (`IndexDelta`): loads sanitized workspace snapshots (skipping `.git` and `.syncup`) and extracts symbol moves/deletions for soft L4 Layer 1 ordering.

### `ops` (`src/ops.rs`)
Implements the trusted host call registry from ADR-002:
- `Phase::{Preflight, PreMerge, BesideMerge, Regenerate, Adapt, Gate, Compensate}`
- `OpContext`, `OpStatus`, `OpOutcome`, `TrustedOp` trait (`FnOp` closure adapter), and `TrustedRegistry`. Planning plugins declare only string operation names; execution looks up pre-registered host handlers.

### `ports` (`src/ports.rs`)
Contains all core dependency-inversion contracts and default adapters:
- `GitWorkspace`
- `PlanStore`
- `StageSlicer` (`ByLevelsSlicer`, `PerNodeSlicer`, `FnSlicer`)
- `SymbolIndexProvider` (`NoopIndexProvider`, `FnIndexProvider`)

### `planner` (`src/planner.rs`)
Executes the in-memory L1-L5 planning pipeline:
- `PlanFragment` and `PlanFragmentBuilder` for plugin inputs.
- `Planner::merge_fragments`: normalizes fragment paths, enforces the strict laminar scope check (`DuplicateScope`, `NonNestedOverlap`), and verifies C1 complete diff coverage (`UnclassifiedPaths`). It resolves node policies via `join_declared` (folding only declared policies so unset default flags never override `adapt_on_manual: true`) and computes transitive hard dependencies across unchanged intermediate nodes. Soft L4 edges (moves, then `Subtree`/`Repo` impact, then `priority` Layer 3) are added without introducing cycles by emitting warnings instead, followed by hard cycle detection (`CycleDetected`).
- `Planner::validate_and_build`: runs an arbitrary `StageSlicer`, rejects empty batches, missing/duplicate/extra nodes, `stage = self` co-batching, or topological violations (`InvalidSlicer`), verifies every referenced non-read-only operation in `TrustedRegistry` (`UntrustedOperation`), and marks the final stage as `gate = true`.

## Transactional Filesystem and Merge Strategies

### `tx` (`src/tx.rs`)
Implements `FileTransaction` using a stage-and-swap protocol:
- Queues `write(rel_path, bytes)`, `delete(rel_path)`, and `guard(rel_path)` paths validated with `ensure_inside_root`.
- Stages new payloads to `*.syncup-new`, moves overwritten/deleted files to `*.syncup-old`, backs up pre-existing guarded files, and tracks guarded non-existent paths (`existed = false`) so files created inside `commit(|| ...)` are also removed on failure.
- On error, reverses all swaps and deletes newly created staged/guarded files; on success, removes `*.syncup-old` backups and prunes emptied parent directories.

### `strategy` (`src/strategy.rs`)
Encapsulates per-file W3 merge semantics under `MergeStrategy::apply(&MergeInput) -> Result<MergeDecision, CoreError>`:
- `PreserveUserStrategy`: retains existing local files and intentional local deletions while seeding brand-new files (`base = None, current = None`).
- `GeneratedStrategy`: materializes `target` verbatim (or deletes when removed from `target`) without raising merge conflicts.
- `ManualOnlyStrategy`: leaves working-tree files untouched and marks diffs as `held = true` whenever `target != base && current != target` so W6 `adaptOnManual` can inspect proposals.
- `AutoThreeWayStrategy`: handles `Add`, `Both Added`, `Delete`, `Modify/Delete`, `Delete/Modify`, binary collisions, fast-forwards, and `git merge-file --zdiff3` text merges, respecting `force && policy.allow_force`.
- `StructuralStrategy` and `StrategyRegistry`: delegates fallback text/binary merges to `AutoThreeWayStrategy` and allows Open/Closed registration of custom strategies per `MergeMode`.

## Persistence, Git Plumbing, Saga, and Execution Modules

### `journal` (`src/journal.rs`)
Persists stage state and validates legal execution transitions:
- `RunState` and `RunStateDiagram`: distinguishes internal transitions (`from_outside = false`) from resume transitions (`from_outside = true`). Calling `--continue` from `Conflicted(W6)` transitions directly to `Checking` (W7), never re-running `Adapting` (W6) and preventing infinite manual-adapt loops.
- `ResolvedInput`: resolves snapshot sources to immutable `Directory(abs_path)`, `GitCommit(sha)` (same repository), or `ExternalGitCommit { repo, sha }` (external upstream repository), verifying availability before `--continue`.
- `FileJournalStore` (implementing `PlanStore`): stores branch-scoped plans at `.syncup/plans/<branch-slug>.<hash4>.json` (`JOURNAL_SCHEMA_VERSION = 1`), adds `.syncup/` to `<git_dir>/info/exclude`, verifies branch match/schema version, and atomically replaces the JSON file.

### `saga` (`src/saga.rs`)
Coordinates durable run state in `RunSaga` over `PlanStore`:
- Enforces initial `RunState::Merging` on `start`, validates transitions with optional diagnostics, resets transient stage fields (`conflicts`, `held`, `paused_head`, `last_diagnostic`) on `advance_after_commit`, and removes the branch journal once the final stage commits.

### `git` (`src/git.rs`)
Implements `GitWorkspace` for `GitRepo` using direct `Command::new("git")` invocations (never `sh -c`):
- Executes `git merge-file --zdiff3` on LF-normalized temporary files and restores `current`'s UTF-8 BOM and CRLF line endings.
- Writes unmerged index stages (`1=base`, `2=ours`, `3=theirs`) with `git update-index --index-info` and creates synthetic target commits for `ORIG_HEAD`, `MERGE_HEAD`, `MERGE_MODE`, and `MERGE_MSG` so IDE merge tools and `git status` inspect paused stages natively.
- Commits stages via `commit-tree`/`update-ref` with fallback identity args, preserving `MERGE_HEAD` as second parent when present, clearing merge metadata files, and skipping empty commits when the tree already equals `HEAD^{tree}`.

### `executor` (`src/executor.rs`)
Wires all abstractions through `EngineBuilder` and runs the W1-W8 stage machine in `Engine`:
- `plan`: runs L1-L5 in memory without touching Git or working tree.
- `apply`: verifies a clean repository and active branch checkout, persists `StoredPlan`, and runs stages through W1 (`Preflight`), W2 (`PreMerge` temp copies in `pre_merge_temp_dir`), and W3 (strategy merge plus `BesideMerge` inside `FileTransaction`). Each stage continues through W5 (`Regenerate`), W6 (`Adapt` in an isolated `proposal_dir` checking `adaptOnManual` on held manual files), and W7 (strict read-only `Gate` checks plus `commit_stage`). On a red gate, W8 runs bounded `Compensate` retries under a repository-wide `FileTransaction` that reverts all modifications if exhausted before pausing in `PausedOnGate` with `paused_head`.
- `continue_run`, `status`, and `abort`: resume paused runs after conflict resolution or developer gate commits, inspect live state plus Git unmerged entries, or abort both `MERGE_HEAD` and the branch journal.

### `diagnostics` (`src/diagnostics.rs`)
Structured diagnostic logging built on `tracing` and `tracing_subscriber`:
- `LogSettings::resolve`: configures threshold, destination (`LogTarget`), and format (`LogFormat`) from `--verbose`, `SYNCUP_LOG` (`trace`/`debug`/`info`/`warn`/`error`/`off`, defaulting to `info`), `SYNCUP_LOG_FILE`, and `SYNCUP_LOG_FORMAT` (`jsonl`/`compact`).
- Redirects records via `SYNCUP_LOG_FILE` into a host-managed file (`LogTarget::ExternalFile`, appending without touching `.syncup/logs/`, `.git/info/exclude`, or host file rotation) or to `stderr`/`-` (`LogTarget::Stderr`). Standalone workspace runs write rotating `.syncup/logs/syncup-YYYYMMDD-HHMMSS-mmm.jsonl` files (`MAX_RETAINED_LOGS = 20`) excluded via `<git_dir>/info/exclude`.
- Pluggable `LogFormatter` strategy: defaults to DotsKit-compatible `JsonLinesFormatter` (`timestamp`, `level`, `category`, `message`, `properties`, `spans`, `exception`), ships `CompactTextFormatter` and `FnLogFormatter`, and exposes `install_scoped_with_formatter` / `init_global_with_formatter` so external consumers can supply custom formats.
- Global error and panic capture: `init_global` (and `init_global_with_formatter`) installs `install_panic_hook` to log unhandled panic payloads, source locations, and backtraces, while `log_core_error` provides unified top-level `CoreError` classification for CLI entrypoints.
- Engine modules (`planner`, `snapshot`, `tx`, `strategy`, `journal`, `saga`, `git`, `executor`) and future modules call standard `tracing::{info, debug, trace, warn, error}` and `*_span!` macros without coupling to sink or formatter setup; `install_scoped` isolates parallel tests.

## Isolated Tests and Branch Coverage (`crates/syncup-core/tests/` and CI)

- [`common/mod.rs`](../../crates/syncup-core/tests/common/mod.rs): shared `TempGitRepo` fixture creating an isolated `tempfile::TempDir` per test case with local non-signing Git config and `GIT_CONFIG_NOSYSTEM=1` (never mutating process `cwd` or global environment variables), so every test executes safely in parallel.
- Parameterized `rstest` suites split by component (203 cases across 8 files: `path_safety.rs`, `policy.rs`, `planner.rs`, `tx.rs`, `strategy.rs`, `journal_and_saga.rs`, `git_executor.rs`, `diagnostics.rs`) without duplicate scenarios.
- Local and CI branch coverage: `cargo +nightly llvm-cov --no-report --workspace --all-targets --branch` exports `target/llvm-cov/summary.json`, and `scripts/check-coverage.py` renders per-file/per-crate branch, region, and line summaries while enforcing `COVERAGE_MIN_BRANCH` (default CI floor `70%`).
