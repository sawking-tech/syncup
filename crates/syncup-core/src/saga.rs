use std::sync::Arc;

use crate::error::CoreError;
use crate::journal::{RunState, StoredPlan};
use crate::ports::{GitWorkspace, PlanStore};

/// Saga coordinator owning persisted state transitions and journal cleanup across pause/resume.
#[derive(Clone)]
pub struct RunSaga {
    store: Arc<dyn PlanStore>,
}

impl RunSaga {
    pub fn new(store: Arc<dyn PlanStore>) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &dyn PlanStore {
        self.store.as_ref()
    }

    pub fn load(&self, git: &dyn GitWorkspace) -> Result<Option<StoredPlan>, CoreError> {
        self.store.load(git)
    }

    /// Persists a newly started run (must begin in `RunState::Merging`).
    pub fn start(&self, git: &dyn GitWorkspace, plan: StoredPlan) -> Result<StoredPlan, CoreError> {
        if plan.state != RunState::Merging {
            return Err(CoreError::InvalidStateTransition {
                from: "None".to_string(),
                to: plan.state.to_string(),
                reason: "new run must start in Merging".to_string(),
            });
        }
        self.store.save(git, &plan)?;
        tracing::info!(
            branch = %plan.branch,
            stages = plan.stages.len(),
            "started run saga"
        );
        Ok(plan)
    }

    /// Applies a validated internal or resume (`from_outside = true`) state transition and persists it.
    pub fn transition(
        &self,
        git: &dyn GitWorkspace,
        plan: StoredPlan,
        to: RunState,
        from_outside: bool,
        diagnostic: Option<String>,
    ) -> Result<StoredPlan, CoreError> {
        let prev = plan.state;
        let mut next = plan.transition(to, from_outside)?;
        next.last_diagnostic = diagnostic;
        self.store.save(git, &next)?;
        tracing::info!(
            branch = %next.branch,
            from = %prev,
            to = %next.state,
            stage = next.current_stage,
            from_outside,
            "saga state transition"
        );
        Ok(next)
    }

    /// Records the stage commit and advances to the next stage (or removes the journal when complete).
    pub fn advance_after_commit(
        &self,
        git: &dyn GitWorkspace,
        mut plan: StoredPlan,
    ) -> Result<Option<StoredPlan>, CoreError> {
        plan.conflicts.clear();
        plan.held.clear();
        plan.paused_head = None;
        plan.last_diagnostic = None;
        if plan.current_stage + 1 >= plan.stages.len() {
            let branch = plan.branch.clone();
            self.store.remove(git)?;
            tracing::info!(
                branch = %branch,
                stage = plan.current_stage,
                finished = true,
                "advanced saga after stage commit"
            );
            return Ok(None);
        }
        plan.current_stage += 1;
        let next = plan.transition(RunState::Merging, false)?;
        self.store.save(git, &next)?;
        tracing::info!(
            branch = %next.branch,
            stage = next.current_stage,
            finished = false,
            "advanced saga after stage commit"
        );
        Ok(Some(next))
    }

    pub fn clear(&self, git: &dyn GitWorkspace) -> Result<(), CoreError> {
        self.store.remove(git)?;
        tracing::info!("cleared branch saga journal");
        Ok(())
    }
}
