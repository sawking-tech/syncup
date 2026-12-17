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
        let mut next = plan.transition(to, from_outside)?;
        next.last_diagnostic = diagnostic;
        self.store.save(git, &next)?;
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
            self.store.remove(git)?;
            return Ok(None);
        }
        plan.current_stage += 1;
        let next = plan.transition(RunState::Merging, false)?;
        self.store.save(git, &next)?;
        Ok(Some(next))
    }

    pub fn clear(&self, git: &dyn GitWorkspace) -> Result<(), CoreError> {
        self.store.remove(git)
    }
}
