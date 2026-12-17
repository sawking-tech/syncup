use std::path::PathBuf;

/// Detailed scope conflict metadata for [`CoreError::DuplicateScope`] and
/// [`CoreError::NonNestedOverlap`], boxed to keep [`CoreError`] compact on the stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeConflict {
    pub node_a: String,
    pub sources_a: Vec<String>,
    pub node_b: String,
    pub sources_b: Vec<String>,
    pub paths: Vec<String>,
}

/// Errors returned by the format-agnostic `syncup` core engine.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("invalid relative path '{path}': {reason}")]
    InvalidPath { path: String, reason: String },

    #[error("path '{path}' escapes repository root '{root}'")]
    PathEscape { path: String, root: PathBuf },

    #[error(
        "duplicate scope with distinct node IDs '{}' ({:?}) and '{}' ({:?}) on paths {:?}",
        .0.node_a,
        .0.sources_a,
        .0.node_b,
        .0.sources_b,
        .0.paths
    )]
    DuplicateScope(Box<ScopeConflict>),

    #[error(
        "non-nested partial overlap between nodes '{}' ({:?}) and '{}' ({:?}) on paths {:?}",
        .0.node_a,
        .0.sources_a,
        .0.node_b,
        .0.sources_b,
        .0.paths
    )]
    NonNestedOverlap(Box<ScopeConflict>),

    #[error("unclassified diff paths: {paths:?}")]
    UnclassifiedPaths { paths: Vec<String> },

    #[error("hard dependency cycle detected: {} (sources: {sources:?})", cycle.join(" -> "))]
    CycleDetected {
        cycle: Vec<String>,
        sources: Vec<String>,
    },

    #[error("invalid slicer output: {0}")]
    InvalidSlicer(String),

    #[error("untrusted or missing mutating operation '{op}' in phase '{phase}'")]
    UntrustedOperation { op: String, phase: String },

    #[error("invalid state transition from {from} to {to}: {reason}")]
    InvalidStateTransition {
        from: String,
        to: String,
        reason: String,
    },

    #[error("journal error: {0}")]
    Journal(String),

    #[error("git error: {0}")]
    Git(String),

    #[error("transaction error: {0}")]
    Transaction(String),

    #[error("diagnostics error: {0}")]
    Diagnostics(String),

    #[error("operation '{op}' failed: {message}")]
    OperationFailed { op: String, message: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}
