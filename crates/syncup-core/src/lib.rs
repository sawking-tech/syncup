//! Format-agnostic staged merge core engine for `syncup`.
//!
//! Organised around Clean Architecture boundaries (`ports`) and classic patterns:
//! - Strategy (`strategy`): per-file merge behaviour keyed by `MergeMode`
//! - Builder (`planner::PlanFragmentBuilder`, `executor::EngineBuilder`)
//! - Saga (`saga::RunSaga`): branch-scoped `StoredPlan` lifecycle & resume transitions
//! - Planner (`planner`): L1-L5 DAG assembly, laminar scope check, slicing & validation
//! - Executor (`executor`): W1-W8 stage pipeline over `GitWorkspace` and `FileTransaction`
//! - Diagnostics (`diagnostics`): structured JSONL `tracing` sink with `.git/info/exclude` & rotation

pub mod diagnostics;
pub mod error;
pub mod executor;
pub mod git;
pub mod journal;
pub mod ops;
pub mod path_safety;
pub mod planner;
pub mod policy;
pub mod ports;
pub mod saga;
pub mod snapshot;
pub mod strategy;
pub mod tx;

pub use diagnostics::{
    format_utc_filename_stamp, format_utc_rfc3339, init_global, init_global_with_formatter,
    install_panic_hook, install_scoped, install_scoped_with_formatter, log_core_error,
    record_panic, CompactTextFormatter, FnLogFormatter, JsonLinesFormatter, LogFormat,
    LogFormatter, LogGuard, LogLevel, LogRecord, LogSettings, LogTarget, SpanRecord, LOGS_FOLDER,
    LOG_ENV_VAR, LOG_FILE_ENV_VAR, LOG_FILE_PREFIX, LOG_FORMAT_ENV_VAR, MAX_RETAINED_LOGS,
};
pub use error::{CoreError, ScopeConflict};
pub use executor::{ApplyOptions, Engine, EngineBuilder, ExitCode, RunOutcome, StatusSummary};
pub use git::{GitRepo, TextMergeOutcome};
pub use journal::{
    FileJournalStore, JournalStore, ResolvedInput, RunState, RunStateDiagram, StoredPlan,
    JOURNAL_SCHEMA_VERSION,
};
pub use ops::{FnOp, OpContext, OpOutcome, OpStatus, Phase, TrustedOp, TrustedRegistry};
pub use planner::{
    slice_by_levels, slice_per_node, FullGraph, PlanFragment, PlanFragmentBuilder, Planner,
    SlicerFn, StagePlan,
};
pub use policy::{FileClass, FilePolicy, Impact, MergeMode, StageKind};
pub use ports::{
    ByLevelsSlicer, FnIndexProvider, FnSlicer, GitWorkspace, NoopIndexProvider, PerNodeSlicer,
    PlanStore, StageSlicer, SymbolIndexProvider,
};
pub use saga::RunSaga;
pub use snapshot::{
    diff_indices, load_from_directory, DiffKind, FileContent, IndexDelta, SnapshotSource, Snapshots,
};
pub use strategy::{
    AutoThreeWayStrategy, GeneratedStrategy, ManualOnlyStrategy, MergeDecision, MergeInput,
    MergeStrategy, PreserveUserStrategy, StrategyRegistry, StructuralStrategy,
};
pub use tx::FileTransaction;
