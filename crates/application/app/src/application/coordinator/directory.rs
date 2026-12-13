//! Agent lookup under the coordinator mutex. A restored agent with no pending
//! events needs no inbox or execution unit until it is explicitly accessed.
use crate::application::agent::{AgentSnapshot, AgentUnit};
use std::cell::LazyCell;
use std::collections::HashMap;

type DeferredUnit = LazyCell<Box<AgentUnit>, Box<dyn FnOnce() -> Box<AgentUnit> + Send>>;

enum Slot {
    Ready(Box<AgentUnit>),
    Deferred {
        initial: Box<AgentSnapshot>,
        workspace: bool,
        unit: DeferredUnit,
    },
}

impl Slot {
    fn initialized(&self) -> Option<&AgentUnit> {
        match self {
            Self::Ready(unit) => Some(unit),
            Self::Deferred { unit, .. } => LazyCell::get(unit).map(Box::as_ref),
        }
    }

    fn initialized_mut(&mut self) -> Option<&mut AgentUnit> {
        match self {
            Self::Ready(unit) => Some(unit),
            Self::Deferred { unit, .. } => LazyCell::get_mut(unit).map(Box::as_mut),
        }
    }
}

#[derive(Default)]
pub(super) struct AgentDirectory(HashMap<String, Slot>);

impl AgentDirectory {
    pub(super) fn insert(&mut self, id: String, unit: AgentUnit) {
        self.0.insert(id, Slot::Ready(Box::new(unit)));
    }

    pub(super) fn defer(
        &mut self,
        initial: AgentSnapshot,
        workspace: bool,
        build: impl FnOnce() -> AgentUnit + Send + 'static,
    ) {
        let unit: DeferredUnit = LazyCell::new(Box::new(move || Box::new(build())));
        self.0.insert(
            initial.agent_id.clone(),
            Slot::Deferred {
                initial: Box::new(initial),
                workspace,
                unit,
            },
        );
    }

    pub(super) fn contains_key(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    pub(super) fn snapshot(&self, id: &str) -> Option<AgentSnapshot> {
        let slot = self.0.get(id)?;
        match slot {
            Slot::Deferred { initial, unit, .. } if LazyCell::get(unit).is_none() => {
                Some(initial.as_ref().clone())
            }
            _ => slot.initialized().map(AgentUnit::snapshot),
        }
    }

    pub(super) fn includes_workspace(&self, id: &str) -> bool {
        match self.0.get(id) {
            Some(Slot::Ready(unit)) => unit.mcp_scope.includes_workspace(),
            Some(Slot::Deferred { workspace, .. }) => *workspace,
            None => false,
        }
    }

    // Only initialized agents can have queued events, an owner or live work.
    pub(super) fn initialized(&self, id: &str) -> Option<&AgentUnit> {
        self.0.get(id)?.initialized()
    }

    pub(super) fn initialized_mut(&mut self) -> impl Iterator<Item = (&String, &mut AgentUnit)> {
        self.0
            .iter_mut()
            .filter_map(|(id, slot)| Some((id, slot.initialized_mut()?)))
    }

    /// Targeted requests may initialize a unit. The closure only uses owned
    /// reopen data and must never do I/O or acquire the coordinator lock.
    pub(super) fn get(&self, id: &str) -> Option<&AgentUnit> {
        Some(match self.0.get(id)? {
            Slot::Ready(unit) => unit,
            Slot::Deferred { unit, .. } => LazyCell::force(unit).as_ref(),
        })
    }

    pub(super) fn get_mut(&mut self, id: &str) -> Option<&mut AgentUnit> {
        Some(match self.0.get_mut(id)? {
            Slot::Ready(unit) => unit,
            Slot::Deferred { unit, .. } => LazyCell::force_mut(unit).as_mut(),
        })
    }
}
