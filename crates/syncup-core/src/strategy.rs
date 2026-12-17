use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::CoreError;
use crate::policy::{FilePolicy, MergeMode};
use crate::ports::GitWorkspace;
use crate::snapshot::FileContent;

/// Immutable inputs passed to a per-file `MergeStrategy` during W3.
pub struct MergeInput<'a> {
    pub path: &'a str,
    pub policy: &'a FilePolicy,
    pub base: Option<&'a FileContent>,
    pub target: Option<&'a FileContent>,
    pub current: Option<&'a FileContent>,
    pub force: bool,
    pub git: &'a dyn GitWorkspace,
}

/// Raw `(base, ours, theirs)` blobs staged as unmerged entries 1/2/3 in the Git index.
pub type IndexStageBlobs = (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>);

/// Decision produced by a `MergeStrategy` for a single working-tree file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeDecision {
    pub write: Option<FileContent>,
    pub delete: bool,
    pub conflict: bool,
    pub held: bool,
    /// Optional raw blobs `(base, ours, theirs)` to record as stages 1/2/3 in the Git index.
    pub index_stages: Option<IndexStageBlobs>,
    pub message: String,
}

impl MergeDecision {
    pub fn noop(message: impl Into<String>) -> Self {
        Self {
            write: None,
            delete: false,
            conflict: false,
            held: false,
            index_stages: None,
            message: message.into(),
        }
    }

    pub fn held(message: impl Into<String>) -> Self {
        Self {
            write: None,
            delete: false,
            conflict: false,
            held: true,
            index_stages: None,
            message: message.into(),
        }
    }

    pub fn write(content: FileContent, message: impl Into<String>) -> Self {
        Self {
            write: Some(content),
            delete: false,
            conflict: false,
            held: false,
            index_stages: None,
            message: message.into(),
        }
    }

    pub fn delete(message: impl Into<String>) -> Self {
        Self {
            write: None,
            delete: true,
            conflict: false,
            held: false,
            index_stages: None,
            message: message.into(),
        }
    }

    pub fn conflict(
        write: Option<FileContent>,
        base: Option<Vec<u8>>,
        ours: Option<Vec<u8>>,
        theirs: Option<Vec<u8>>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            write,
            delete: false,
            conflict: true,
            held: false,
            index_stages: Some((base, ours, theirs)),
            message: message.into(),
        }
    }
}

/// Strategy contract for computing the W3 merge result of a single path.
pub trait MergeStrategy: Send + Sync {
    fn apply(&self, input: &MergeInput<'_>) -> Result<MergeDecision, CoreError>;
}

fn traced_decision(
    input: &MergeInput<'_>,
    res: Result<MergeDecision, CoreError>,
) -> Result<MergeDecision, CoreError> {
    if let Ok(ref decision) = res {
        let kind = if decision.conflict {
            "conflict"
        } else if decision.held {
            "held"
        } else if decision.write.is_some() {
            "write"
        } else if decision.delete {
            "delete"
        } else {
            "noop"
        };
        tracing::trace!(
            path = input.path,
            mode = ?input.policy.merge,
            decision = kind,
            detail = %decision.message,
            "merge strategy decision"
        );
    }
    res
}

/// Preserves existing local files (and intentional local deletions since base).
#[derive(Debug, Clone, Copy, Default)]
pub struct PreserveUserStrategy;

impl MergeStrategy for PreserveUserStrategy {
    fn apply(&self, input: &MergeInput<'_>) -> Result<MergeDecision, CoreError> {
        let decision = if input.current.is_none() && input.base.is_none() {
            if let Some(target) = input.target {
                MergeDecision::write(
                    target.clone(),
                    format!("preserve-user: seeded new file '{}'", input.path),
                )
            } else {
                MergeDecision::noop(format!(
                    "preserve-user: kept existing state for '{}'",
                    input.path
                ))
            }
        } else {
            MergeDecision::noop(format!(
                "preserve-user: kept existing state for '{}'",
                input.path
            ))
        };
        traced_decision(input, Ok(decision))
    }
}

/// Overwrites generated paths directly from `target` (or removes them if target deleted them).
#[derive(Debug, Clone, Copy, Default)]
pub struct GeneratedStrategy;

impl MergeStrategy for GeneratedStrategy {
    fn apply(&self, input: &MergeInput<'_>) -> Result<MergeDecision, CoreError> {
        let decision = match (input.target, input.current) {
            (Some(target), Some(current)) if current.same_content_as(target) => {
                MergeDecision::noop(format!(
                    "generated: '{}' already matches target",
                    input.path
                ))
            }
            (Some(target), _) => MergeDecision::write(
                target.clone(),
                format!("generated: wrote target version of '{}'", input.path),
            ),
            (None, Some(_)) => MergeDecision::delete(format!(
                "generated: deleted '{}' removed in target",
                input.path
            )),
            (None, None) => MergeDecision::noop(format!(
                "generated: '{}' absent in both target and workspace",
                input.path
            )),
        };
        traced_decision(input, Ok(decision))
    }
}

/// Holds manual files untouched during W3; marks them held when target changed so W6 can advise.
#[derive(Debug, Clone, Copy, Default)]
pub struct ManualOnlyStrategy;

impl MergeStrategy for ManualOnlyStrategy {
    fn apply(&self, input: &MergeInput<'_>) -> Result<MergeDecision, CoreError> {
        let target_differs_from_base = match (input.base, input.target) {
            (Some(b), Some(t)) => !b.same_content_as(t),
            (None, None) => false,
            _ => true,
        };
        let already_matches_target = match (input.current, input.target) {
            (Some(c), Some(t)) => c.same_content_as(t),
            (None, None) => true,
            _ => false,
        };
        let decision = if target_differs_from_base && !already_matches_target {
            MergeDecision::held(format!(
                "manual-only: held '{}' for user control (adaptOnManual={})",
                input.path, input.policy.adapt_on_manual
            ))
        } else {
            MergeDecision::noop(format!(
                "manual-only: '{}' requires no manual hold",
                input.path
            ))
        };
        traced_decision(input, Ok(decision))
    }
}

/// Standard Git 3-way merge using `git merge-file` for text and conflict markers on collision.
#[derive(Debug, Clone, Copy, Default)]
pub struct AutoThreeWayStrategy;

impl MergeStrategy for AutoThreeWayStrategy {
    fn apply(&self, input: &MergeInput<'_>) -> Result<MergeDecision, CoreError> {
        let res = self.apply_inner(input);
        traced_decision(input, res)
    }
}

impl AutoThreeWayStrategy {
    fn apply_inner(&self, input: &MergeInput<'_>) -> Result<MergeDecision, CoreError> {
        let effective_force = input.force && input.policy.allow_force;

        match (input.base, input.target, input.current) {
            (None, None, _) => Ok(MergeDecision::noop("no change")),
            (None, Some(t), None) => Ok(MergeDecision::write(
                t.clone(),
                format!("auto: added new file '{}'", input.path),
            )),
            (None, Some(t), Some(c)) => {
                if c.same_content_as(t) {
                    return Ok(MergeDecision::noop(format!(
                        "auto: both added identical '{}'",
                        input.path
                    )));
                }
                if effective_force {
                    return Ok(MergeDecision::write(
                        t.clone(),
                        format!("auto(--force): overwrote both-added '{}'", input.path),
                    ));
                }
                if !c.is_binary() && !t.is_binary() {
                    let empty = FileContent::from_text("");
                    let merged = input.git.merge_text_3way(c, &empty, t, false, true)?;
                    if merged.conflicts == 0 {
                        return Ok(MergeDecision::write(
                            merged.content,
                            format!("auto: cleanly combined both-added '{}'", input.path),
                        ));
                    }
                    return Ok(MergeDecision::conflict(
                        Some(merged.content),
                        None,
                        Some(c.to_bytes()),
                        Some(t.to_bytes()),
                        format!("conflict(both-added): '{}'", input.path),
                    ));
                }
                Ok(MergeDecision::conflict(
                    None,
                    None,
                    Some(c.to_bytes()),
                    Some(t.to_bytes()),
                    format!("conflict(binary both-added): '{}'", input.path),
                ))
            }
            (Some(_), None, None) => Ok(MergeDecision::noop(format!(
                "auto: '{}' already deleted locally",
                input.path
            ))),
            (Some(b), None, Some(c)) => {
                if c.same_content_as(b) || effective_force {
                    return Ok(MergeDecision::delete(format!(
                        "auto: deleted '{}'",
                        input.path
                    )));
                }
                Ok(MergeDecision::conflict(
                    None,
                    Some(b.to_bytes()),
                    Some(c.to_bytes()),
                    None,
                    format!(
                        "conflict(modify/delete): '{}' modified locally, deleted in target",
                        input.path
                    ),
                ))
            }
            (Some(b), Some(t), None) => {
                if b.same_content_as(t) {
                    return Ok(MergeDecision::noop(format!(
                        "auto: kept local deletion of unchanged '{}'",
                        input.path
                    )));
                }
                if effective_force {
                    return Ok(MergeDecision::write(
                        t.clone(),
                        format!("auto(--force): restored '{}' from target", input.path),
                    ));
                }
                Ok(MergeDecision::conflict(
                    None,
                    Some(b.to_bytes()),
                    None,
                    Some(t.to_bytes()),
                    format!(
                        "conflict(delete/modify): '{}' deleted locally, modified in target",
                        input.path
                    ),
                ))
            }
            (Some(b), Some(t), Some(c)) => {
                if c.same_content_as(t) {
                    return Ok(MergeDecision::noop(format!(
                        "auto: '{}' already up to date",
                        input.path
                    )));
                }
                if c.same_content_as(b) {
                    return Ok(MergeDecision::write(
                        t.clone(),
                        format!("auto: fast-forwarded '{}'", input.path),
                    ));
                }
                if b.same_content_as(t) {
                    return Ok(MergeDecision::noop(format!(
                        "auto: target unchanged for '{}', kept local edits",
                        input.path
                    )));
                }
                if c.is_binary() || b.is_binary() || t.is_binary() {
                    if effective_force {
                        return Ok(MergeDecision::write(
                            t.clone(),
                            format!("auto(--force): took binary target for '{}'", input.path),
                        ));
                    }
                    return Ok(MergeDecision::conflict(
                        None,
                        Some(b.to_bytes()),
                        Some(c.to_bytes()),
                        Some(t.to_bytes()),
                        format!("conflict(binary): '{}'", input.path),
                    ));
                }

                let merged = input.git.merge_text_3way(c, b, t, effective_force, true)?;
                if merged.conflicts == 0 {
                    Ok(MergeDecision::write(
                        merged.content,
                        format!("auto: 3-way merged '{}'", input.path),
                    ))
                } else {
                    Ok(MergeDecision::conflict(
                        Some(merged.content),
                        Some(b.to_bytes()),
                        Some(c.to_bytes()),
                        Some(t.to_bytes()),
                        format!("conflict({} hunk(s)): '{}'", merged.conflicts, input.path),
                    ))
                }
            }
        }
    }
}

/// Structural merge fallback delegating text/binary merge to `AutoThreeWayStrategy`
/// when no format-specific structural driver handled the file in W5.
#[derive(Debug, Clone, Copy, Default)]
pub struct StructuralStrategy;

impl MergeStrategy for StructuralStrategy {
    fn apply(&self, input: &MergeInput<'_>) -> Result<MergeDecision, CoreError> {
        AutoThreeWayStrategy.apply(input)
    }
}

/// Extensible strategy registry mapping `MergeMode` to a `MergeStrategy`.
#[derive(Clone)]
pub struct StrategyRegistry {
    strategies: BTreeMap<MergeMode, Arc<dyn MergeStrategy>>,
}

impl Default for StrategyRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl StrategyRegistry {
    pub fn new() -> Self {
        let mut strategies: BTreeMap<MergeMode, Arc<dyn MergeStrategy>> = BTreeMap::new();
        strategies.insert(MergeMode::Auto, Arc::new(AutoThreeWayStrategy));
        strategies.insert(MergeMode::Structural, Arc::new(StructuralStrategy));
        strategies.insert(MergeMode::Generated, Arc::new(GeneratedStrategy));
        strategies.insert(MergeMode::PreserveUser, Arc::new(PreserveUserStrategy));
        strategies.insert(MergeMode::ManualOnly, Arc::new(ManualOnlyStrategy));
        Self { strategies }
    }

    pub fn register(&mut self, mode: MergeMode, strategy: Arc<dyn MergeStrategy>) {
        self.strategies.insert(mode, strategy);
    }

    pub fn strategy_for(&self, mode: MergeMode) -> &Arc<dyn MergeStrategy> {
        &self.strategies[&mode]
    }
}
