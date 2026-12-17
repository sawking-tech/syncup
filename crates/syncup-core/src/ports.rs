use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::error::CoreError;
use crate::git::TextMergeOutcome;
use crate::journal::StoredPlan;
use crate::planner::{slice_by_levels, slice_per_node, FullGraph};
use crate::snapshot::{FileContent, IndexDelta, Snapshots};

/// Git workspace abstraction enabling dependency inversion and isolated testing.
pub trait GitWorkspace: Send + Sync {
    fn root(&self) -> &Path;
    fn is_repo(&self) -> Result<bool, CoreError>;
    fn is_clean(&self) -> Result<bool, CoreError>;
    fn head_sha(&self) -> Result<String, CoreError>;
    fn git_dir(&self) -> Result<PathBuf, CoreError>;
    fn current_branch(&self) -> Result<Option<String>, CoreError>;
    fn merge_in_progress(&self) -> Result<bool, CoreError>;
    fn unmerged_conflicts(&self) -> Result<BTreeSet<String>, CoreError>;
    fn resolve_commit(&self, rev: &str) -> Result<String, CoreError>;
    fn commit_exists(&self, sha: &str) -> Result<bool, CoreError>;
    fn load_snapshot_from_ref(&self, rev: &str)
        -> Result<BTreeMap<String, FileContent>, CoreError>;
    fn ensure_excluded(&self, pattern: &str) -> Result<(), CoreError>;
    fn merge_text_3way(
        &self,
        current: &FileContent,
        base: &FileContent,
        target: &FileContent,
        prefer_target: bool,
        zdiff3: bool,
    ) -> Result<TextMergeOutcome, CoreError>;
    fn hash_object_write(&self, bytes: &[u8]) -> Result<String, CoreError>;
    fn stage_conflict_in_index(
        &self,
        rel_path: &str,
        base_blob: Option<&str>,
        ours_blob: Option<&str>,
        theirs_blob: Option<&str>,
    ) -> Result<(), CoreError>;
    fn begin_merge_state(
        &self,
        message: &str,
        target_entries: &[(String, Option<Vec<u8>>)],
    ) -> Result<(), CoreError>;
    fn commit_stage(&self, message: &str) -> Result<Option<String>, CoreError>;
    fn abort_merge(&self) -> Result<(), CoreError>;
}

/// Branch-scoped storage contract for paused/active `StoredPlan` runs.
pub trait PlanStore: Send + Sync {
    fn plan_path(&self, git: &dyn GitWorkspace) -> Result<Option<PathBuf>, CoreError>;
    fn load(&self, git: &dyn GitWorkspace) -> Result<Option<StoredPlan>, CoreError>;
    fn save(&self, git: &dyn GitWorkspace, plan: &StoredPlan) -> Result<(), CoreError>;
    fn remove(&self, git: &dyn GitWorkspace) -> Result<(), CoreError>;
}

/// Pluggable L5 stage slicer partitioning an active `FullGraph` into ordered node batches.
pub trait StageSlicer: Send + Sync {
    fn slice(&self, graph: &FullGraph) -> Vec<Vec<String>>;
}

/// Default slicer grouping by ASAP topological depth while keeping `stage = self` isolated.
#[derive(Debug, Clone, Copy, Default)]
pub struct ByLevelsSlicer;

impl StageSlicer for ByLevelsSlicer {
    fn slice(&self, graph: &FullGraph) -> Vec<Vec<String>> {
        slice_by_levels(graph)
    }
}

/// Conservative slicer running one active node per stage in deterministic topological order.
#[derive(Debug, Clone, Copy, Default)]
pub struct PerNodeSlicer;

impl StageSlicer for PerNodeSlicer {
    fn slice(&self, graph: &FullGraph) -> Vec<Vec<String>> {
        slice_per_node(graph)
    }
}

/// Closure adapter for `StageSlicer`.
pub struct FnSlicer<F>(pub F);

impl<F> StageSlicer for FnSlicer<F>
where
    F: Fn(&FullGraph) -> Vec<Vec<String>> + Send + Sync,
{
    fn slice(&self, graph: &FullGraph) -> Vec<Vec<String>> {
        (self.0)(graph)
    }
}

/// Optional symbol/entity index extractor supplied by a format plugin or caller.
pub trait SymbolIndexProvider: Send + Sync {
    fn index_delta(&self, snapshots: &Snapshots) -> Result<IndexDelta, CoreError>;
    fn current_index(
        &self,
        current: &BTreeMap<String, FileContent>,
    ) -> Result<BTreeMap<String, String>, CoreError>;
}

/// Default index provider producing no extra symbol moves, deletions, or map entries.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopIndexProvider;

impl SymbolIndexProvider for NoopIndexProvider {
    fn index_delta(&self, _snapshots: &Snapshots) -> Result<IndexDelta, CoreError> {
        Ok(IndexDelta::default())
    }

    fn current_index(
        &self,
        _current: &BTreeMap<String, FileContent>,
    ) -> Result<BTreeMap<String, String>, CoreError> {
        Ok(BTreeMap::new())
    }
}

/// Closure-based `SymbolIndexProvider`.
pub struct FnIndexProvider<FD, FC> {
    pub delta_fn: FD,
    pub current_fn: FC,
}

impl<FD, FC> SymbolIndexProvider for FnIndexProvider<FD, FC>
where
    FD: Fn(&Snapshots) -> Result<IndexDelta, CoreError> + Send + Sync,
    FC: Fn(&BTreeMap<String, FileContent>) -> Result<BTreeMap<String, String>, CoreError>
        + Send
        + Sync,
{
    fn index_delta(&self, snapshots: &Snapshots) -> Result<IndexDelta, CoreError> {
        (self.delta_fn)(snapshots)
    }

    fn current_index(
        &self,
        current: &BTreeMap<String, FileContent>,
    ) -> Result<BTreeMap<String, String>, CoreError> {
        (self.current_fn)(current)
    }
}
