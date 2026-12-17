use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::CoreError;
use crate::git::GitRepo;
use crate::planner::StagePlan;
use crate::policy::FilePolicy;
use crate::ports::{GitWorkspace, PlanStore};
use crate::snapshot::{IndexDelta, SnapshotSource};

pub const JOURNAL_SCHEMA_VERSION: u32 = 1;

/// Execution states of the branch-scoped stage journal (docs/architecture/engine.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RunState {
    Merging,
    #[serde(rename = "Conflicted(W3)")]
    ConflictedW3,
    Adapting,
    #[serde(rename = "Conflicted(W6)")]
    ConflictedW6,
    Checking,
    Advising,
    PausedOnGate,
    Committed,
}

impl fmt::Display for RunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Merging => "Merging",
            Self::ConflictedW3 => "Conflicted(W3)",
            Self::Adapting => "Adapting",
            Self::ConflictedW6 => "Conflicted(W6)",
            Self::Checking => "Checking",
            Self::Advising => "Advising",
            Self::PausedOnGate => "PausedOnGate",
            Self::Committed => "Committed",
        };
        f.write_str(name)
    }
}

/// Validates legal transitions of the stage state machine.
pub struct RunStateDiagram;

impl RunStateDiagram {
    pub fn next_of(state: RunState, from_outside: bool) -> &'static [RunState] {
        if from_outside {
            return match state {
                RunState::ConflictedW3 => &[RunState::Adapting],
                RunState::ConflictedW6 => &[RunState::Checking],
                RunState::PausedOnGate => &[RunState::Checking],
                _ => Self::inside_next(state),
            };
        }
        Self::inside_next(state)
    }

    fn inside_next(state: RunState) -> &'static [RunState] {
        match state {
            RunState::Merging => &[RunState::Adapting, RunState::ConflictedW3],
            RunState::Adapting => &[RunState::Checking, RunState::ConflictedW6],
            RunState::Checking => &[RunState::Committed, RunState::Advising],
            RunState::Advising => &[RunState::PausedOnGate],
            RunState::Committed => &[RunState::Merging],
            RunState::PausedOnGate | RunState::ConflictedW3 | RunState::ConflictedW6 => &[],
        }
    }

    pub fn allows(from: RunState, to: RunState, from_outside: bool) -> bool {
        Self::next_of(from, from_outside).contains(&to)
    }
}

/// Resolved snapshot source persisted in the journal so `--continue` checks input availability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ResolvedInput {
    Directory(PathBuf),
    GitCommit(String),
    ExternalGitCommit { repo: PathBuf, sha: String },
}

impl ResolvedInput {
    pub fn resolve(source: &SnapshotSource, git: &dyn GitWorkspace) -> Result<Self, CoreError> {
        match source {
            SnapshotSource::Directory(p) => {
                let abs = fs::canonicalize(p).map_err(|e| {
                    CoreError::Journal(format!(
                        "snapshot directory '{}' does not exist: {e}",
                        p.display()
                    ))
                })?;
                Ok(Self::Directory(abs))
            }
            SnapshotSource::GitRef {
                repo: src_repo,
                rev,
            } => {
                let git_root_canon = fs::canonicalize(git.root()).ok();
                let src_canon = fs::canonicalize(src_repo).ok();
                let same_repo = src_repo == git.root()
                    || (git_root_canon.is_some() && git_root_canon == src_canon);
                if same_repo {
                    let sha = git.resolve_commit(rev)?;
                    Ok(Self::GitCommit(sha))
                } else {
                    let src = GitRepo::new(src_repo);
                    if src.is_repo().unwrap_or(false) {
                        let abs_repo = src_canon.unwrap_or_else(|| src_repo.clone());
                        let sha = src.resolve_commit(rev)?;
                        Ok(Self::ExternalGitCommit {
                            repo: abs_repo,
                            sha,
                        })
                    } else {
                        let sha = git.resolve_commit(rev)?;
                        Ok(Self::GitCommit(sha))
                    }
                }
            }
        }
    }

    pub fn verify_exists(&self, git: &dyn GitWorkspace, label: &str) -> Result<(), CoreError> {
        match self {
            Self::Directory(path) => {
                if !path.is_dir() {
                    return Err(CoreError::Journal(format!(
                        "recorded {label} directory '{}' no longer exists; restore it or run abort",
                        path.display()
                    )));
                }
                Ok(())
            }
            Self::GitCommit(sha) => {
                if !git.commit_exists(sha)? {
                    return Err(CoreError::Journal(format!(
                        "recorded {label} commit '{sha}' is missing from git; fetch it or run abort"
                    )));
                }
                Ok(())
            }
            Self::ExternalGitCommit { repo, sha } => {
                let external = GitRepo::new(repo);
                if !external.is_repo().unwrap_or(false) || !external.commit_exists(sha)? {
                    return Err(CoreError::Journal(format!(
                        "recorded {label} commit '{sha}' in '{}' is missing; restore it or run abort",
                        repo.display()
                    )));
                }
                Ok(())
            }
        }
    }
}

/// Validated plan and current execution state persisted under `.syncup/plans/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredPlan {
    pub schema_version: u32,
    pub branch: String,
    pub base: ResolvedInput,
    pub target: ResolvedInput,
    pub stages: Vec<StagePlan>,
    pub current_stage: usize,
    pub state: RunState,
    pub conflicts: Vec<String>,
    pub node_policies: BTreeMap<String, FilePolicy>,
    pub file_policies: BTreeMap<String, FilePolicy>,
    #[serde(default)]
    pub path_owners: BTreeMap<String, String>,
    pub index_delta: IndexDelta,
    #[serde(default)]
    pub held: Vec<String>,
    #[serde(default)]
    pub paused_head: Option<String>,
    #[serde(default)]
    pub last_diagnostic: Option<String>,
}

impl StoredPlan {
    pub fn transition(mut self, to: RunState, from_outside: bool) -> Result<Self, CoreError> {
        if !RunStateDiagram::allows(self.state, to, from_outside) {
            return Err(CoreError::InvalidStateTransition {
                from: self.state.to_string(),
                to: to.to_string(),
                reason: format!(
                    "allowed next states (from_outside={from_outside}): {:?}",
                    RunStateDiagram::next_of(self.state, from_outside)
                ),
            });
        }
        self.state = to;
        Ok(self)
    }
}

/// Filesystem branch-scoped `PlanStore` under `.syncup/plans/<branch-slug>.<hash4>.json`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FileJournalStore;

pub type JournalStore = FileJournalStore;

impl FileJournalStore {
    pub fn plan_path_for_branch(root: &Path, branch: &str) -> PathBuf {
        let slug: String = branch
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let mut hasher = Sha256::new();
        hasher.update(branch.as_bytes());
        let digest = hasher.finalize();
        let hash4 = format!("{:02x}{:02x}", digest[0], digest[1]);
        root.join(".syncup")
            .join("plans")
            .join(format!("{slug}.{hash4}.json"))
    }
}

impl PlanStore for FileJournalStore {
    fn plan_path(&self, git: &dyn GitWorkspace) -> Result<Option<PathBuf>, CoreError> {
        Ok(git
            .current_branch()?
            .map(|b| Self::plan_path_for_branch(git.root(), &b)))
    }

    fn load(&self, git: &dyn GitWorkspace) -> Result<Option<StoredPlan>, CoreError> {
        let Some(branch) = git.current_branch()? else {
            return Ok(None);
        };
        let path = Self::plan_path_for_branch(git.root(), &branch);
        if !path.exists() {
            tracing::debug!(path = %path.display(), found = false, "checked branch journal");
            return Ok(None);
        }
        let text = fs::read_to_string(&path)?;
        let plan: StoredPlan = serde_json::from_str(&text).map_err(|e| {
            tracing::warn!(path = %path.display(), error = %e, "corrupt journal encountered");
            CoreError::Journal(format!(
                "corrupt journal '{}': {e}; remove it or run abort",
                path.display()
            ))
        })?;
        if plan.schema_version != JOURNAL_SCHEMA_VERSION {
            tracing::warn!(
                path = %path.display(),
                schema_version = plan.schema_version,
                expected = JOURNAL_SCHEMA_VERSION,
                "unsupported journal schema version"
            );
            return Err(CoreError::Journal(format!(
                "unsupported journal schema version {} in '{}' (expected {JOURNAL_SCHEMA_VERSION})",
                plan.schema_version,
                path.display()
            )));
        }
        if plan.branch != branch {
            return Ok(None);
        }
        tracing::debug!(
            path = %path.display(),
            found = true,
            state = %plan.state,
            stage = plan.current_stage,
            "loaded branch journal"
        );
        Ok(Some(plan))
    }

    fn save(&self, git: &dyn GitWorkspace, plan: &StoredPlan) -> Result<(), CoreError> {
        git.ensure_excluded(".syncup/")?;
        let path = Self::plan_path_for_branch(git.root(), &plan.branch);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut json = serde_json::to_string_pretty(plan)?.replace("\r\n", "\n");
        json.push('\n');

        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, json.as_bytes())?;
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        fs::rename(&tmp_path, &path)?;
        tracing::debug!(
            path = %path.display(),
            state = %plan.state,
            stage = plan.current_stage,
            "saved branch journal"
        );
        Ok(())
    }

    fn remove(&self, git: &dyn GitWorkspace) -> Result<(), CoreError> {
        if let Some(path) = self.plan_path(git)? {
            if path.exists() {
                fs::remove_file(&path)?;
                tracing::debug!(path = %path.display(), "removed branch journal");
            }
        }
        Ok(())
    }
}
