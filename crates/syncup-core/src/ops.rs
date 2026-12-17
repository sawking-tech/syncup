use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::snapshot::IndexDelta;

/// Execution phase of a host-privileged operation within a stage (W1..W8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Preflight,
    PreMerge,
    BesideMerge,
    Regenerate,
    Adapt,
    Gate,
    Compensate,
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Preflight => "preflight",
            Self::PreMerge => "pre_merge",
            Self::BesideMerge => "beside_merge",
            Self::Regenerate => "regenerate",
            Self::Adapt => "adapt",
            Self::Gate => "gate",
            Self::Compensate => "compensate",
        };
        f.write_str(name)
    }
}

/// Outcome status returned by a host-privileged operation (ADR-002).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpStatus {
    Ok,
    Applied,
    Stop,
    Fail,
}

/// Result returned by a `TrustedOp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpOutcome {
    pub status: OpStatus,
    pub diagnostic: String,
}

impl OpOutcome {
    pub fn ok() -> Self {
        Self {
            status: OpStatus::Ok,
            diagnostic: String::new(),
        }
    }

    pub fn applied(diagnostic: impl Into<String>) -> Self {
        Self {
            status: OpStatus::Applied,
            diagnostic: diagnostic.into(),
        }
    }

    pub fn fail(diagnostic: impl Into<String>) -> Self {
        Self {
            status: OpStatus::Fail,
            diagnostic: diagnostic.into(),
        }
    }

    pub fn stop(diagnostic: impl Into<String>) -> Self {
        Self {
            status: OpStatus::Stop,
            diagnostic: diagnostic.into(),
        }
    }
}

/// Typed context passed to a host-privileged operation in the local trusted call registry.
pub struct OpContext<'a> {
    pub repo_root: &'a Path,
    pub stage_id: usize,
    pub nodes: &'a [String],
    pub files: &'a [String],
    pub conflicts: &'a [String],
    pub held: &'a BTreeSet<String>,
    pub index_delta: &'a IndexDelta,
    pub diagnostic: Option<&'a str>,
    pub current_index: Option<&'a BTreeMap<String, String>>,
    pub pre_merge_temp_dir: Option<&'a Path>,
    pub proposal_dir: Option<&'a Path>,
}

/// Contract implemented by every operation registered in the local trusted call registry.
pub trait TrustedOp: Send + Sync {
    fn run(&self, ctx: &OpContext<'_>) -> Result<OpOutcome, CoreError>;
}

/// Closure adapter for implementing `TrustedOp` inline in tests and callers.
pub struct FnOp<F>(pub F);

impl<F> TrustedOp for FnOp<F>
where
    F: Fn(&OpContext<'_>) -> Result<OpOutcome, CoreError> + Send + Sync,
{
    fn run(&self, ctx: &OpContext<'_>) -> Result<OpOutcome, CoreError> {
        (self.0)(ctx)
    }
}

/// Local registry of trusted host-privileged operations (ADR-002).
#[derive(Default, Clone)]
pub struct TrustedRegistry {
    ops: BTreeMap<String, Arc<dyn TrustedOp>>,
}

impl TrustedRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, name: impl Into<String>, op: Arc<dyn TrustedOp>) {
        self.ops.insert(name.into(), op);
    }

    pub fn register_fn<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(&OpContext<'_>) -> Result<OpOutcome, CoreError> + Send + Sync + 'static,
    {
        self.ops.insert(name.into(), Arc::new(FnOp(f)));
    }

    pub fn contains(&self, name: &str) -> bool {
        self.ops.contains_key(name)
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn TrustedOp>> {
        self.ops.get(name)
    }
}
