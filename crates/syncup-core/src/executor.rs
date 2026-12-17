use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::error::CoreError;
use crate::git::GitRepo;
use crate::journal::{
    FileJournalStore, ResolvedInput, RunState, StoredPlan, JOURNAL_SCHEMA_VERSION,
};
use crate::ops::{OpContext, OpStatus, Phase, TrustedRegistry};
use crate::path_safety::{ensure_inside_root, normalize_rel_path};
use crate::planner::{FullGraph, PlanFragment, Planner, StagePlan};
use crate::policy::{FilePolicy, MergeMode};
use crate::ports::{
    ByLevelsSlicer, GitWorkspace, NoopIndexProvider, PlanStore, StageSlicer, SymbolIndexProvider,
};
use crate::saga::RunSaga;
use crate::snapshot::{load_from_directory, FileContent, IndexDelta, SnapshotSource, Snapshots};
use crate::strategy::{MergeInput, MergeStrategy, StrategyRegistry};
use crate::tx::FileTransaction;

/// Process-friendly exit classification returned by `Engine` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitCode {
    Success = 0,
    Conflict = 1,
    PausedOnGate = 2,
    Aborted = 3,
}

/// Options controlling `Engine::apply`.
#[derive(Debug, Clone)]
pub struct ApplyOptions {
    pub base: SnapshotSource,
    pub target: SnapshotSource,
    pub force: bool,
    pub max_compensate_rounds: usize,
    pub allow_dirty: bool,
}

impl ApplyOptions {
    pub fn new(base: SnapshotSource, target: SnapshotSource) -> Self {
        Self {
            base,
            target,
            force: false,
            max_compensate_rounds: 3,
            allow_dirty: false,
        }
    }
}

/// Outcome returned by `Engine::apply` and `Engine::continue_run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    pub exit_code: ExitCode,
    pub state: Option<RunState>,
    pub stages_completed: usize,
    pub total_stages: usize,
    pub committed_shas: Vec<String>,
    pub conflicts: Vec<String>,
    pub held: Vec<String>,
    pub diagnostic: Option<String>,
    pub warnings: Vec<String>,
}

/// Snapshot of the current active run reported by `Engine::status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusSummary {
    pub active: bool,
    pub branch: Option<String>,
    pub state: Option<RunState>,
    pub current_stage: usize,
    pub total_stages: usize,
    pub conflicts: Vec<String>,
    pub unmerged_git_paths: Vec<String>,
    pub held: Vec<String>,
    pub paused_head: Option<String>,
    pub last_diagnostic: Option<String>,
    pub plan_path: Option<PathBuf>,
}

/// Fluent Builder for wiring Clean Architecture ports, strategies, slicer, and plugins into `Engine`.
pub struct EngineBuilder {
    git: Arc<dyn GitWorkspace>,
    plan_store: Arc<dyn PlanStore>,
    slicer: Arc<dyn StageSlicer>,
    index_provider: Arc<dyn SymbolIndexProvider>,
    registry: TrustedRegistry,
    strategies: StrategyRegistry,
    fragments: Vec<PlanFragment>,
}

impl EngineBuilder {
    pub fn new(repo_root: impl Into<PathBuf>) -> Self {
        Self {
            git: Arc::new(GitRepo::new(repo_root)),
            plan_store: Arc::new(FileJournalStore),
            slicer: Arc::new(ByLevelsSlicer),
            index_provider: Arc::new(NoopIndexProvider),
            registry: TrustedRegistry::new(),
            strategies: StrategyRegistry::new(),
            fragments: Vec::new(),
        }
    }

    pub fn git(mut self, git: Arc<dyn GitWorkspace>) -> Self {
        self.git = git;
        self
    }

    pub fn plan_store(mut self, store: Arc<dyn PlanStore>) -> Self {
        self.plan_store = store;
        self
    }

    pub fn slicer(mut self, slicer: Arc<dyn StageSlicer>) -> Self {
        self.slicer = slicer;
        self
    }

    pub fn index_provider(mut self, provider: Arc<dyn SymbolIndexProvider>) -> Self {
        self.index_provider = provider;
        self
    }

    pub fn registry(mut self, registry: TrustedRegistry) -> Self {
        self.registry = registry;
        self
    }

    pub fn strategies(mut self, strategies: StrategyRegistry) -> Self {
        self.strategies = strategies;
        self
    }

    pub fn strategy(mut self, mode: MergeMode, strategy: Arc<dyn MergeStrategy>) -> Self {
        self.strategies.register(mode, strategy);
        self
    }

    pub fn fragment(mut self, fragment: PlanFragment) -> Self {
        self.fragments.push(fragment);
        self
    }

    pub fn fragments(mut self, fragments: impl IntoIterator<Item = PlanFragment>) -> Self {
        self.fragments.extend(fragments);
        self
    }

    pub fn build(self) -> Engine {
        Engine {
            git: self.git,
            saga: RunSaga::new(self.plan_store),
            slicer: self.slicer,
            index_provider: self.index_provider,
            registry: self.registry,
            strategies: self.strategies,
            fragments: self.fragments,
        }
    }
}

/// Core format-agnostic staged execution engine orchestrating L1-L5 planning and W1-W8 execution.
pub struct Engine {
    git: Arc<dyn GitWorkspace>,
    saga: RunSaga,
    slicer: Arc<dyn StageSlicer>,
    index_provider: Arc<dyn SymbolIndexProvider>,
    registry: TrustedRegistry,
    strategies: StrategyRegistry,
    fragments: Vec<PlanFragment>,
}

impl Engine {
    pub fn builder(repo_root: impl Into<PathBuf>) -> EngineBuilder {
        EngineBuilder::new(repo_root)
    }

    /// Computes a full L1-L5 dry-run stage plan without mutating Git or working-tree state.
    pub fn plan(
        &self,
        base: &SnapshotSource,
        target: &SnapshotSource,
    ) -> Result<(FullGraph, Vec<StagePlan>, IndexDelta), CoreError> {
        let span = tracing::info_span!("engine.plan");
        let _entered = span.enter();
        let started = Instant::now();
        let base_snap = load_source_snapshot(base, self.git.as_ref())?;
        let target_snap = load_source_snapshot(target, self.git.as_ref())?;
        let current_snap = load_from_directory(self.git.root())?;
        let snapshots = Snapshots {
            base: base_snap,
            target: target_snap,
            current: current_snap,
        };
        let index_delta = self.index_provider.index_delta(&snapshots)?;
        let (graph, stages) = Planner::plan(
            &snapshots,
            &self.fragments,
            &index_delta,
            &self.registry,
            self.slicer.as_ref(),
        )?;
        tracing::info!(
            stages = stages.len(),
            warnings = graph.warnings.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "engine planned staged merge"
        );
        Ok((graph, stages, index_delta))
    }

    /// Starts a new staged merge run from `base` toward `target`.
    pub fn apply(&self, opts: &ApplyOptions) -> Result<RunOutcome, CoreError> {
        let span = tracing::info_span!("engine.apply");
        let _entered = span.enter();
        let started = Instant::now();
        if !self.git.is_repo()? {
            return Err(CoreError::Git(format!(
                "'{}' is not a Git repository",
                self.git.root().display()
            )));
        }
        let branch = self.git.current_branch()?.ok_or_else(|| {
            CoreError::Git("cannot run syncup on detached HEAD; checkout a branch first".into())
        })?;
        if self.saga.load(self.git.as_ref())?.is_some() {
            return Err(CoreError::Journal(
                "a staged syncup run is already active on this branch; run continue or abort first"
                    .into(),
            ));
        }
        if self.git.merge_in_progress()? {
            return Err(CoreError::Git(
                "a Git merge is already in progress; resolve or abort it first".into(),
            ));
        }
        if !opts.allow_dirty && !self.git.is_clean()? {
            return Err(CoreError::Git(
                "working tree has uncommitted changes; commit or stash them before apply".into(),
            ));
        }

        let base_resolved = ResolvedInput::resolve(&opts.base, self.git.as_ref())?;
        let target_resolved = ResolvedInput::resolve(&opts.target, self.git.as_ref())?;
        let (graph, stages, index_delta) = self.plan(&opts.base, &opts.target)?;

        if stages.is_empty() {
            return Ok(RunOutcome {
                exit_code: ExitCode::Success,
                state: None,
                stages_completed: 0,
                total_stages: 0,
                committed_shas: Vec::new(),
                conflicts: Vec::new(),
                held: Vec::new(),
                diagnostic: Some("nothing to sync".to_string()),
                warnings: graph.warnings,
            });
        }

        let mut path_owners = BTreeMap::new();
        for (node, paths) in &graph.node_paths {
            for p in paths {
                path_owners.insert(p.clone(), node.clone());
            }
        }

        let plan = StoredPlan {
            schema_version: JOURNAL_SCHEMA_VERSION,
            branch,
            base: base_resolved,
            target: target_resolved,
            stages,
            current_stage: 0,
            state: RunState::Merging,
            conflicts: Vec::new(),
            node_policies: graph.node_policy,
            file_policies: graph.policy,
            path_owners,
            index_delta,
            held: Vec::new(),
            paused_head: None,
            last_diagnostic: None,
        };
        let started_plan = self.saga.start(self.git.as_ref(), plan)?;
        let outcome = self.drive(
            started_plan,
            opts.force,
            opts.max_compensate_rounds,
            graph.warnings,
        )?;
        tracing::info!(
            exit_code = ?outcome.exit_code,
            stages_completed = outcome.stages_completed,
            total_stages = outcome.total_stages,
            conflicts = outcome.conflicts.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "engine apply completed"
        );
        Ok(outcome)
    }

    /// Resumes an active paused/conflicted run after user resolution (`--continue`).
    pub fn continue_run(
        &self,
        force: bool,
        max_compensate_rounds: usize,
    ) -> Result<RunOutcome, CoreError> {
        let span = tracing::info_span!("engine.continue");
        let _entered = span.enter();
        let started = Instant::now();
        if !self.git.is_repo()? {
            return Err(CoreError::Git(format!(
                "'{}' is not a Git repository",
                self.git.root().display()
            )));
        }
        if self.git.current_branch()?.is_none() {
            return Err(CoreError::Git(
                "cannot continue syncup on detached HEAD; checkout the branch first".into(),
            ));
        }
        let plan = self
            .saga
            .load(self.git.as_ref())?
            .ok_or_else(|| CoreError::Journal("no active syncup run on this branch".into()))?;
        plan.base.verify_exists(self.git.as_ref(), "base")?;
        plan.target.verify_exists(self.git.as_ref(), "target")?;

        let next_plan = match plan.state {
            RunState::ConflictedW3 => {
                let unmerged = self.git.unmerged_conflicts()?;
                if !unmerged.is_empty() {
                    let list: Vec<String> = unmerged.into_iter().collect();
                    let total = plan.stages.len();
                    let done = plan.current_stage;
                    return Ok(RunOutcome {
                        exit_code: ExitCode::Conflict,
                        state: Some(RunState::ConflictedW3),
                        stages_completed: done,
                        total_stages: total,
                        committed_shas: Vec::new(),
                        held: plan.held.clone(),
                        conflicts: list,
                        diagnostic: Some(
                            "unresolved Git index conflicts remain; resolve and stage them before continuing"
                                .to_string(),
                        ),
                        warnings: Vec::new(),
                    });
                }
                self.saga
                    .transition(self.git.as_ref(), plan, RunState::Adapting, true, None)?
            }
            RunState::ConflictedW6 => {
                let unmerged = self.git.unmerged_conflicts()?;
                if !unmerged.is_empty() {
                    let list: Vec<String> = unmerged.into_iter().collect();
                    let total = plan.stages.len();
                    let done = plan.current_stage;
                    return Ok(RunOutcome {
                        exit_code: ExitCode::Conflict,
                        state: Some(RunState::ConflictedW6),
                        stages_completed: done,
                        total_stages: total,
                        committed_shas: Vec::new(),
                        held: plan.held.clone(),
                        conflicts: list,
                        diagnostic: Some(
                            "unresolved W6 conflicts remain; resolve and stage them before continuing"
                                .to_string(),
                        ),
                        warnings: Vec::new(),
                    });
                }
                // Anti-loop invariant: Conflicted(W6) transitions straight to Checking (W7),
                // never re-running Adapting (W6).
                self.saga
                    .transition(self.git.as_ref(), plan, RunState::Checking, true, None)?
            }
            RunState::PausedOnGate => {
                self.saga
                    .transition(self.git.as_ref(), plan, RunState::Checking, true, None)?
            }
            RunState::Merging
            | RunState::Adapting
            | RunState::Checking
            | RunState::Advising
            | RunState::Committed => plan,
        };

        let outcome = self.drive(next_plan, force, max_compensate_rounds, Vec::new())?;
        tracing::info!(
            exit_code = ?outcome.exit_code,
            stages_completed = outcome.stages_completed,
            total_stages = outcome.total_stages,
            conflicts = outcome.conflicts.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "engine continue completed"
        );
        Ok(outcome)
    }

    /// Inspects current branch journal and Git unmerged index state without changing anything.
    pub fn status(&self) -> Result<StatusSummary, CoreError> {
        let branch = if self.git.is_repo()? {
            self.git.current_branch()?
        } else {
            None
        };
        let plan_path = if branch.is_some() {
            self.saga.store().plan_path(self.git.as_ref())?
        } else {
            None
        };
        let unmerged_git_paths: Vec<String> = if branch.is_some() {
            self.git.unmerged_conflicts()?.into_iter().collect()
        } else {
            Vec::new()
        };
        let loaded = if branch.is_some() {
            self.saga.load(self.git.as_ref())?
        } else {
            None
        };
        let summary = match loaded {
            Some(plan) => StatusSummary {
                active: true,
                branch: Some(plan.branch),
                state: Some(plan.state),
                current_stage: plan.current_stage,
                total_stages: plan.stages.len(),
                conflicts: plan.conflicts,
                unmerged_git_paths,
                held: plan.held,
                paused_head: plan.paused_head,
                last_diagnostic: plan.last_diagnostic,
                plan_path,
            },
            None => StatusSummary {
                active: false,
                branch,
                state: None,
                current_stage: 0,
                total_stages: 0,
                conflicts: Vec::new(),
                unmerged_git_paths,
                held: Vec::new(),
                paused_head: None,
                last_diagnostic: None,
                plan_path,
            },
        };
        tracing::debug!(
            active = summary.active,
            branch = ?summary.branch,
            state = ?summary.state,
            conflicts = summary.conflicts.len(),
            "inspected branch sync status"
        );
        Ok(summary)
    }

    /// Aborts any active staged run and active Git merge state on the current branch.
    pub fn abort(&self) -> Result<bool, CoreError> {
        let had_plan = self.saga.load(self.git.as_ref())?.is_some();
        let had_merge = self.git.is_repo()? && self.git.merge_in_progress()?;
        tracing::warn!(had_plan, had_merge, "aborting staged run");
        if had_merge {
            self.git.abort_merge()?;
        }
        if had_plan {
            self.saga.clear(self.git.as_ref())?;
        }
        tracing::info!(had_plan, had_merge, "aborted staged run");
        Ok(had_plan || had_merge)
    }

    fn drive(
        &self,
        mut plan: StoredPlan,
        force: bool,
        max_compensate_rounds: usize,
        warnings: Vec<String>,
    ) -> Result<RunOutcome, CoreError> {
        let total_stages = plan.stages.len();
        let mut committed_shas = Vec::new();
        let mut stages_completed = plan.current_stage;

        loop {
            let stage = plan.stages[plan.current_stage].clone();
            let stage_span = tracing::info_span!(
                "stage",
                stage_id = stage.stage_id,
                state = %plan.state
            );
            let _stage_entered = stage_span.enter();
            match plan.state {
                RunState::Merging => match self.run_w1_w3(&mut plan, &stage, force)? {
                    W3Step::Proceed { held } => {
                        plan.held = held.into_iter().collect();
                        plan.conflicts.clear();
                        plan = self.saga.transition(
                            self.git.as_ref(),
                            plan,
                            RunState::Adapting,
                            false,
                            None,
                        )?;
                    }
                    W3Step::Conflict {
                        conflicts,
                        held,
                        diagnostic,
                    } => {
                        plan.held = held.into_iter().collect();
                        plan.conflicts = conflicts.clone();
                        plan = self.saga.transition(
                            self.git.as_ref(),
                            plan,
                            RunState::ConflictedW3,
                            false,
                            Some(diagnostic.clone()),
                        )?;
                        tracing::info!(
                            stage_id = stage.stage_id,
                            conflicts = conflicts.len(),
                            "paused on W3 conflicts"
                        );
                        return Ok(RunOutcome {
                            exit_code: ExitCode::Conflict,
                            state: Some(plan.state),
                            stages_completed,
                            total_stages,
                            committed_shas,
                            conflicts,
                            held: plan.held,
                            diagnostic: Some(diagnostic),
                            warnings,
                        });
                    }
                },
                RunState::Adapting => match self.run_w5_w6(&plan, &stage)? {
                    W6Step::Proceed => {
                        plan.conflicts.clear();
                        plan = self.saga.transition(
                            self.git.as_ref(),
                            plan,
                            RunState::Checking,
                            false,
                            None,
                        )?;
                    }
                    W6Step::Conflict {
                        conflicts,
                        diagnostic,
                    } => {
                        plan.conflicts = conflicts.clone();
                        plan = self.saga.transition(
                            self.git.as_ref(),
                            plan,
                            RunState::ConflictedW6,
                            false,
                            Some(diagnostic.clone()),
                        )?;
                        tracing::info!(
                            stage_id = stage.stage_id,
                            conflicts = conflicts.len(),
                            "paused on W6 adapt conflicts"
                        );
                        return Ok(RunOutcome {
                            exit_code: ExitCode::Conflict,
                            state: Some(plan.state),
                            stages_completed,
                            total_stages,
                            committed_shas,
                            conflicts,
                            held: plan.held,
                            diagnostic: Some(diagnostic),
                            warnings,
                        });
                    }
                },
                RunState::Checking => match self.run_w7_w8(&stage, max_compensate_rounds)? {
                    W7Step::Green => {
                        let msg = format!(
                            "syncup stage {}: {}",
                            stage.stage_id,
                            stage.nodes.join(", ")
                        );
                        if let Some(sha) = self.git.commit_stage(&msg)? {
                            committed_shas.push(sha);
                        }
                        stages_completed += 1;
                        plan = self.saga.transition(
                            self.git.as_ref(),
                            plan,
                            RunState::Committed,
                            false,
                            None,
                        )?;
                        match self.saga.advance_after_commit(self.git.as_ref(), plan)? {
                            Some(next_plan) => plan = next_plan,
                            None => {
                                return Ok(RunOutcome {
                                    exit_code: ExitCode::Success,
                                    state: None,
                                    stages_completed,
                                    total_stages,
                                    committed_shas,
                                    conflicts: Vec::new(),
                                    held: Vec::new(),
                                    diagnostic: None,
                                    warnings,
                                });
                            }
                        }
                    }
                    W7Step::GateRed { diagnostic } => {
                        plan = self.saga.transition(
                            self.git.as_ref(),
                            plan,
                            RunState::Advising,
                            false,
                            Some(diagnostic.clone()),
                        )?;
                        plan.paused_head = Some(self.git.head_sha()?);
                        plan = self.saga.transition(
                            self.git.as_ref(),
                            plan,
                            RunState::PausedOnGate,
                            false,
                            Some(diagnostic.clone()),
                        )?;
                        tracing::info!(
                            stage_id = stage.stage_id,
                            diagnostic = %diagnostic,
                            "paused on red gate"
                        );
                        return Ok(RunOutcome {
                            exit_code: ExitCode::PausedOnGate,
                            state: Some(plan.state),
                            stages_completed,
                            total_stages,
                            committed_shas,
                            conflicts: Vec::new(),
                            held: plan.held,
                            diagnostic: Some(diagnostic),
                            warnings,
                        });
                    }
                },
                RunState::Committed => {
                    stages_completed = plan.current_stage + 1;
                    match self.saga.advance_after_commit(self.git.as_ref(), plan)? {
                        Some(next_plan) => plan = next_plan,
                        None => {
                            return Ok(RunOutcome {
                                exit_code: ExitCode::Success,
                                state: None,
                                stages_completed,
                                total_stages,
                                committed_shas,
                                conflicts: Vec::new(),
                                held: Vec::new(),
                                diagnostic: None,
                                warnings,
                            });
                        }
                    }
                }
                RunState::Advising => {
                    plan.paused_head = Some(self.git.head_sha()?);
                    let diag = plan.last_diagnostic.clone();
                    plan = self.saga.transition(
                        self.git.as_ref(),
                        plan,
                        RunState::PausedOnGate,
                        false,
                        diag.clone(),
                    )?;
                    return Ok(RunOutcome {
                        exit_code: ExitCode::PausedOnGate,
                        state: Some(plan.state),
                        stages_completed,
                        total_stages,
                        committed_shas,
                        conflicts: Vec::new(),
                        held: plan.held,
                        diagnostic: diag,
                        warnings,
                    });
                }
                RunState::ConflictedW3 | RunState::ConflictedW6 | RunState::PausedOnGate => {
                    return Ok(RunOutcome {
                        exit_code: if plan.state == RunState::PausedOnGate {
                            ExitCode::PausedOnGate
                        } else {
                            ExitCode::Conflict
                        },
                        state: Some(plan.state),
                        stages_completed,
                        total_stages,
                        committed_shas,
                        conflicts: plan.conflicts,
                        held: plan.held,
                        diagnostic: plan.last_diagnostic,
                        warnings,
                    });
                }
            }
        }
    }

    fn run_w1_w3(
        &self,
        plan: &mut StoredPlan,
        stage: &StagePlan,
        force: bool,
    ) -> Result<W3Step, CoreError> {
        let base_snap = load_resolved_snapshot(&plan.base, self.git.as_ref())?;
        let target_snap = load_resolved_snapshot(&plan.target, self.git.as_ref())?;
        let current_snap = load_from_directory(self.git.root())?;

        // W1 Preflight
        let preflight_ctx = OpContext {
            repo_root: self.git.root(),
            stage_id: stage.stage_id,
            nodes: &stage.nodes,
            files: &stage.paths,
            conflicts: &[],
            held: &BTreeSet::new(),
            index_delta: &plan.index_delta,
            diagnostic: None,
            current_index: None,
            pre_merge_temp_dir: None,
            proposal_dir: None,
        };
        run_strict_phase(&self.registry, stage, Phase::Preflight, &preflight_ctx)?;

        // W2 PreMerge: copy stage files into a temporary directory before working-tree overwrites.
        let pre_merge_tmp = tempfile::tempdir()?;
        seed_temp_dir(pre_merge_tmp.path(), &stage.paths, &current_snap)?;
        let current_index = self.index_provider.current_index(&current_snap)?;
        let pre_merge_ctx = OpContext {
            repo_root: self.git.root(),
            stage_id: stage.stage_id,
            nodes: &stage.nodes,
            files: &stage.paths,
            conflicts: &[],
            held: &BTreeSet::new(),
            index_delta: &plan.index_delta,
            diagnostic: None,
            current_index: Some(&current_index),
            pre_merge_temp_dir: Some(pre_merge_tmp.path()),
            proposal_dir: None,
        };
        run_strict_phase(&self.registry, stage, Phase::PreMerge, &pre_merge_ctx)?;

        // W3 Merge (Strategy pattern)
        let mut tx = FileTransaction::new(self.git.root());
        let mut held = BTreeSet::new();
        let mut conflicts: Vec<(String, Option<StageBlobs>)> = Vec::new();
        let mut conflict_messages = Vec::new();

        for rel_path in &stage.paths {
            let pol = effective_policy_for_path(plan, stage, rel_path);
            let strategy = self.strategies.strategy_for(pol.merge);
            let input = MergeInput {
                path: rel_path,
                policy: &pol,
                base: base_snap.get(rel_path),
                target: target_snap.get(rel_path),
                current: current_snap.get(rel_path),
                force,
                git: self.git.as_ref(),
            };
            let decision = strategy.apply(&input)?;
            if let Some(content) = decision.write {
                tx.write(rel_path.clone(), content.to_bytes());
            } else if decision.delete {
                tx.delete(rel_path.clone());
            }
            if decision.held {
                held.insert(rel_path.clone());
            }
            if decision.conflict {
                conflict_messages.push(decision.message);
                conflicts.push((rel_path.clone(), decision.index_stages));
            }
            tx.guard(rel_path.clone());
        }

        let conflict_names: Vec<String> = conflicts.iter().map(|(p, _)| p.clone()).collect();
        tx.commit(|| {
            let beside_ctx = OpContext {
                repo_root: self.git.root(),
                stage_id: stage.stage_id,
                nodes: &stage.nodes,
                files: &stage.paths,
                conflicts: &conflict_names,
                held: &held,
                index_delta: &plan.index_delta,
                diagnostic: None,
                current_index: Some(&current_index),
                pre_merge_temp_dir: Some(pre_merge_tmp.path()),
                proposal_dir: None,
            };
            run_strict_phase(&self.registry, stage, Phase::BesideMerge, &beside_ctx)
        })?;

        if !conflicts.is_empty() {
            let target_entries: Vec<(String, Option<Vec<u8>>)> = stage
                .paths
                .iter()
                .map(|p| (p.clone(), target_snap.get(p).map(FileContent::to_bytes)))
                .collect();
            let msg = format!(
                "syncup stage {}: {}",
                stage.stage_id,
                stage.nodes.join(", ")
            );
            self.git.begin_merge_state(&msg, &target_entries)?;
            for (rel_path, stages_opt) in &conflicts {
                if let Some((base_b, ours_b, theirs_b)) = stages_opt {
                    let base_oid = match base_b {
                        Some(b) => Some(self.git.hash_object_write(b)?),
                        None => None,
                    };
                    let ours_oid = match ours_b {
                        Some(b) => Some(self.git.hash_object_write(b)?),
                        None => None,
                    };
                    let theirs_oid = match theirs_b {
                        Some(b) => Some(self.git.hash_object_write(b)?),
                        None => None,
                    };
                    self.git.stage_conflict_in_index(
                        rel_path,
                        base_oid.as_deref(),
                        ours_oid.as_deref(),
                        theirs_oid.as_deref(),
                    )?;
                }
            }
            return Ok(W3Step::Conflict {
                conflicts: conflict_names,
                held,
                diagnostic: conflict_messages.join("; "),
            });
        }

        Ok(W3Step::Proceed { held })
    }

    fn run_w5_w6(&self, plan: &StoredPlan, stage: &StagePlan) -> Result<W6Step, CoreError> {
        let base_snap = load_resolved_snapshot(&plan.base, self.git.as_ref())?;
        let target_snap = load_resolved_snapshot(&plan.target, self.git.as_ref())?;
        let mut current_snap = load_from_directory(self.git.root())?;
        let held_set: BTreeSet<String> = plan.held.iter().cloned().collect();

        // W5 Regenerate inside FileTransaction guarding stage paths
        let has_regen = stage
            .ops_by_phase
            .get(&Phase::Regenerate)
            .is_some_and(|v| !v.is_empty());
        if has_regen {
            let mut regen_tx = FileTransaction::new(self.git.root());
            for p in &stage.paths {
                regen_tx.guard(p.clone());
            }
            regen_tx.commit(|| {
                let regen_ctx = OpContext {
                    repo_root: self.git.root(),
                    stage_id: stage.stage_id,
                    nodes: &stage.nodes,
                    files: &stage.paths,
                    conflicts: &[],
                    held: &held_set,
                    index_delta: &plan.index_delta,
                    diagnostic: None,
                    current_index: None,
                    pre_merge_temp_dir: None,
                    proposal_dir: None,
                };
                run_strict_phase(&self.registry, stage, Phase::Regenerate, &regen_ctx)
            })?;
            current_snap = load_from_directory(self.git.root())?;
        }

        // W6 Adapt: run Adapt ops with a temporary proposal_dir so held manual files
        // can be conflict-checked safely before mutating the working tree.
        let adapt_ops = stage
            .ops_by_phase
            .get(&Phase::Adapt)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if adapt_ops.is_empty() {
            return Ok(W6Step::Proceed);
        }

        let proposal_tmp = tempfile::tempdir()?;
        seed_temp_dir(proposal_tmp.path(), &stage.paths, &current_snap)?;
        let current_index = self.index_provider.current_index(&current_snap)?;
        let adapt_ctx = OpContext {
            repo_root: self.git.root(),
            stage_id: stage.stage_id,
            nodes: &stage.nodes,
            files: &stage.paths,
            conflicts: &[],
            held: &held_set,
            index_delta: &plan.index_delta,
            diagnostic: None,
            current_index: Some(&current_index),
            pre_merge_temp_dir: None,
            proposal_dir: Some(proposal_tmp.path()),
        };

        let mut stopped_msgs = Vec::new();
        for op_name in adapt_ops {
            let op = self
                .registry
                .get(op_name)
                .ok_or_else(|| CoreError::UntrustedOperation {
                    op: op_name.clone(),
                    phase: Phase::Adapt.to_string(),
                })?;
            let out = op.run(&adapt_ctx)?;
            match out.status {
                OpStatus::Ok | OpStatus::Applied => {}
                OpStatus::Fail => {
                    return Err(CoreError::OperationFailed {
                        op: op_name.clone(),
                        message: format!("[{}] {}", Phase::Adapt, out.diagnostic),
                    });
                }
                OpStatus::Stop => {
                    stopped_msgs.push(if out.diagnostic.is_empty() {
                        format!("adapt op '{op_name}' requested manual review")
                    } else {
                        out.diagnostic
                    });
                }
            }
        }

        let proposals = load_from_directory(proposal_tmp.path())?;
        let mut apply_tx = FileTransaction::new(self.git.root());
        let mut w6_conflicts: Vec<(String, Option<StageBlobs>)> = Vec::new();
        let mut diag_parts = stopped_msgs.clone();

        for (rel_path, proposed) in &proposals {
            let current_opt = current_snap.get(rel_path);
            let unchanged = current_opt.is_some_and(|c| c.same_content_as(proposed));
            if unchanged {
                continue;
            }
            let pol = effective_policy_for_path(plan, stage, rel_path);
            if held_set.contains(rel_path) {
                if !pol.adapt_on_manual {
                    continue;
                }
                match current_opt {
                    Some(current_fc) => {
                        let base_fc = base_snap.get(rel_path);
                        let merged_conflict = if !current_fc.is_binary() && !proposed.is_binary() {
                            let merge_base = base_fc
                                .filter(|b| !b.is_binary())
                                .cloned()
                                .unwrap_or_else(|| FileContent::from_text(""));
                            let res = self.git.merge_text_3way(
                                current_fc,
                                &merge_base,
                                proposed,
                                false,
                                true,
                            )?;
                            if res.conflicts > 0 {
                                apply_tx.write(rel_path.clone(), res.content.to_bytes());
                                true
                            } else {
                                apply_tx.write(rel_path.clone(), res.content.to_bytes());
                                false
                            }
                        } else {
                            true
                        };
                        if merged_conflict {
                            diag_parts.push(format!(
                                "W6 adapt proposal conflicted with manual edits on '{rel_path}'"
                            ));
                            w6_conflicts.push((
                                rel_path.clone(),
                                Some((
                                    base_fc.map(FileContent::to_bytes),
                                    Some(current_fc.to_bytes()),
                                    Some(proposed.to_bytes()),
                                )),
                            ));
                        }
                    }
                    None => {
                        // File does not exist locally yet; proposal can stage for review or add cleanly.
                        apply_tx.write(rel_path.clone(), proposed.to_bytes());
                    }
                }
            } else {
                apply_tx.write(rel_path.clone(), proposed.to_bytes());
            }
        }

        if !stopped_msgs.is_empty() && w6_conflicts.is_empty() {
            for rel_path in &stage.paths {
                let pol = effective_policy_for_path(plan, stage, rel_path);
                if held_set.contains(rel_path) && pol.adapt_on_manual {
                    let b = base_snap.get(rel_path).map(FileContent::to_bytes);
                    let c = current_snap.get(rel_path).map(FileContent::to_bytes);
                    let t = target_snap.get(rel_path).map(FileContent::to_bytes);
                    w6_conflicts.push((rel_path.clone(), Some((b, c, t))));
                }
            }
            if w6_conflicts.is_empty() {
                for rel_path in &stage.paths {
                    let b = base_snap.get(rel_path).map(FileContent::to_bytes);
                    let c = current_snap.get(rel_path).map(FileContent::to_bytes);
                    let t = target_snap.get(rel_path).map(FileContent::to_bytes);
                    w6_conflicts.push((rel_path.clone(), Some((b, c, t))));
                }
            }
        }

        apply_tx.commit(|| Ok(()))?;

        if !w6_conflicts.is_empty() {
            let conflict_names: Vec<String> = w6_conflicts.iter().map(|(p, _)| p.clone()).collect();
            let target_entries: Vec<(String, Option<Vec<u8>>)> = stage
                .paths
                .iter()
                .map(|p| {
                    let bytes = proposals
                        .get(p)
                        .or_else(|| target_snap.get(p))
                        .map(FileContent::to_bytes);
                    (p.clone(), bytes)
                })
                .collect();
            let msg = format!(
                "syncup stage {} (W6 adapt conflict): {}",
                stage.stage_id,
                stage.nodes.join(", ")
            );
            self.git.begin_merge_state(&msg, &target_entries)?;
            for (rel_path, stages_opt) in &w6_conflicts {
                if let Some((base_b, ours_b, theirs_b)) = stages_opt {
                    let base_oid = match base_b {
                        Some(b) => Some(self.git.hash_object_write(b)?),
                        None => None,
                    };
                    let ours_oid = match ours_b {
                        Some(b) => Some(self.git.hash_object_write(b)?),
                        None => None,
                    };
                    let theirs_oid = match theirs_b {
                        Some(b) => Some(self.git.hash_object_write(b)?),
                        None => None,
                    };
                    self.git.stage_conflict_in_index(
                        rel_path,
                        base_oid.as_deref(),
                        ours_oid.as_deref(),
                        theirs_oid.as_deref(),
                    )?;
                }
            }
            return Ok(W6Step::Conflict {
                conflicts: conflict_names,
                diagnostic: diag_parts.join("; "),
            });
        }

        Ok(W6Step::Proceed)
    }

    fn run_w7_w8(
        &self,
        stage: &StagePlan,
        max_compensate_rounds: usize,
    ) -> Result<W7Step, CoreError> {
        let first_gate = self.check_all_gates(stage)?;
        if first_gate.is_none() {
            return Ok(W7Step::Green);
        }
        let mut last_diag = first_gate.unwrap();

        let comp_ops = stage
            .ops_by_phase
            .get(&Phase::Compensate)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if comp_ops.is_empty() || max_compensate_rounds == 0 {
            return Ok(W7Step::GateRed {
                diagnostic: last_diag,
            });
        }

        // Guard ALL existing working-tree files plus stage paths inside an atomic
        // FileTransaction so compensation edits roll back completely if W8 still fails.
        let snapshot_before = load_from_directory(self.git.root())?;
        let mut tx = FileTransaction::new(self.git.root());
        for rel in snapshot_before.keys() {
            tx.guard(rel.clone());
        }
        for rel in &stage.paths {
            tx.guard(rel.clone());
        }

        let empty_index_delta = IndexDelta::default();
        let comp_result: Result<(), CoreError> = tx.commit(|| {
            for _round in 0..max_compensate_rounds {
                for op_name in comp_ops {
                    let op = self.registry.get(op_name).ok_or_else(|| {
                        CoreError::UntrustedOperation {
                            op: op_name.clone(),
                            phase: Phase::Compensate.to_string(),
                        }
                    })?;
                    let comp_ctx = OpContext {
                        repo_root: self.git.root(),
                        stage_id: stage.stage_id,
                        nodes: &stage.nodes,
                        files: &stage.paths,
                        conflicts: &[],
                        held: &BTreeSet::new(),
                        index_delta: &empty_index_delta,
                        diagnostic: Some(&last_diag),
                        current_index: None,
                        pre_merge_temp_dir: None,
                        proposal_dir: None,
                    };
                    let out = op.run(&comp_ctx)?;
                    match out.status {
                        OpStatus::Ok | OpStatus::Applied => {}
                        OpStatus::Stop | OpStatus::Fail => {
                            return Err(CoreError::OperationFailed {
                                op: op_name.clone(),
                                message: format!("[{}] {}", Phase::Compensate, out.diagnostic),
                            });
                        }
                    }
                }
                match self.check_all_gates(stage)? {
                    None => return Ok(()),
                    Some(new_diag) => last_diag = new_diag,
                }
            }
            Err(CoreError::OperationFailed {
                op: comp_ops.join(","),
                message: last_diag.clone(),
            })
        });

        match comp_result {
            Ok(()) => Ok(W7Step::Green),
            Err(CoreError::OperationFailed { message, .. }) => Ok(W7Step::GateRed {
                diagnostic: message,
            }),
            Err(e) => Err(e),
        }
    }

    fn check_all_gates(&self, stage: &StagePlan) -> Result<Option<String>, CoreError> {
        let gate_ops = stage
            .ops_by_phase
            .get(&Phase::Gate)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if gate_ops.is_empty() {
            return Ok(None);
        }

        let empty_index_delta = IndexDelta::default();
        let empty_held = BTreeSet::new();
        let ctx = OpContext {
            repo_root: self.git.root(),
            stage_id: stage.stage_id,
            nodes: &stage.nodes,
            files: &stage.paths,
            conflicts: &[],
            held: &empty_held,
            index_delta: &empty_index_delta,
            diagnostic: None,
            current_index: None,
            pre_merge_temp_dir: None,
            proposal_dir: None,
        };

        for op_name in gate_ops {
            let op = self
                .registry
                .get(op_name)
                .ok_or_else(|| CoreError::UntrustedOperation {
                    op: op_name.clone(),
                    phase: Phase::Gate.to_string(),
                })?;
            let out = op.run(&ctx)?;
            tracing::debug!(
                phase = %Phase::Gate,
                op_id = op_name,
                status = ?out.status,
                "executed trusted operation"
            );
            match out.status {
                OpStatus::Ok | OpStatus::Applied => {}
                OpStatus::Stop | OpStatus::Fail => {
                    let msg = if out.diagnostic.is_empty() {
                        format!("gate '{op_name}' failed")
                    } else {
                        out.diagnostic
                    };
                    return Ok(Some(msg));
                }
            }
        }
        Ok(None)
    }
}

type StageBlobs = (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>);

enum W3Step {
    Proceed {
        held: BTreeSet<String>,
    },
    Conflict {
        conflicts: Vec<String>,
        held: BTreeSet<String>,
        diagnostic: String,
    },
}

enum W6Step {
    Proceed,
    Conflict {
        conflicts: Vec<String>,
        diagnostic: String,
    },
}

enum W7Step {
    Green,
    GateRed { diagnostic: String },
}

fn load_source_snapshot(
    source: &SnapshotSource,
    git: &dyn GitWorkspace,
) -> Result<BTreeMap<String, FileContent>, CoreError> {
    match source {
        SnapshotSource::Directory(dir) => load_from_directory(dir),
        SnapshotSource::GitRef { repo, rev } => {
            if repo == git.root() {
                git.load_snapshot_from_ref(rev)
            } else {
                let other = GitRepo::new(repo);
                if other.is_repo().unwrap_or(false) {
                    other.load_snapshot_from_ref(rev)
                } else {
                    git.load_snapshot_from_ref(rev)
                }
            }
        }
    }
}

fn load_resolved_snapshot(
    resolved: &ResolvedInput,
    git: &dyn GitWorkspace,
) -> Result<BTreeMap<String, FileContent>, CoreError> {
    match resolved {
        ResolvedInput::Directory(dir) => load_from_directory(dir),
        ResolvedInput::GitCommit(sha) => git.load_snapshot_from_ref(sha),
        ResolvedInput::ExternalGitCommit { repo, sha } => {
            GitRepo::new(repo).load_snapshot_from_ref(sha)
        }
    }
}

fn effective_policy_for_path(plan: &StoredPlan, stage: &StagePlan, rel_path: &str) -> FilePolicy {
    let owner = plan
        .path_owners
        .get(rel_path)
        .or_else(|| (stage.nodes.len() == 1).then(|| &stage.nodes[0]));
    let mut acc: Option<FilePolicy> = None;
    if let Some(node_pol) = owner.and_then(|n| plan.file_policies.get(n)) {
        acc = Some(*node_pol);
    }
    if let Some(file_pol) = plan.file_policies.get(rel_path) {
        acc = Some(match acc {
            Some(prev) => prev.join(file_pol),
            None => *file_pol,
        });
    }
    acc.unwrap_or_default()
}

fn run_strict_phase(
    registry: &TrustedRegistry,
    stage: &StagePlan,
    phase: Phase,
    ctx: &OpContext<'_>,
) -> Result<(), CoreError> {
    let Some(ops) = stage.ops_by_phase.get(&phase) else {
        return Ok(());
    };
    for op_name in ops {
        let op = registry
            .get(op_name)
            .ok_or_else(|| CoreError::UntrustedOperation {
                op: op_name.clone(),
                phase: phase.to_string(),
            })?;
        let out = op.run(ctx)?;
        tracing::debug!(
            phase = %phase,
            op_id = op_name,
            status = ?out.status,
            "executed trusted operation"
        );
        match out.status {
            OpStatus::Ok | OpStatus::Applied => {}
            OpStatus::Stop | OpStatus::Fail => {
                return Err(CoreError::OperationFailed {
                    op: op_name.clone(),
                    message: format!("[{phase}] {}", out.diagnostic),
                });
            }
        }
    }
    Ok(())
}

fn seed_temp_dir(
    dir: &Path,
    paths: &[String],
    snap: &BTreeMap<String, FileContent>,
) -> Result<(), CoreError> {
    for rel in paths {
        let clean = normalize_rel_path(rel)?;
        if let Some(content) = snap.get(&clean) {
            let dest = ensure_inside_root(dir, &clean)?;
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(dest, content.to_bytes())?;
        }
    }
    Ok(())
}
