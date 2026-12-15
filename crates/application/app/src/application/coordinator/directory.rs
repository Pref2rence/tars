//! Agent lookup under the coordinator mutex. A restored agent with no pending
//! events needs no inbox or execution unit until it is explicitly accessed.
use crate::application::agent::{AgentSnapshot, AgentUnit};
use causa::kernel::Context;
use std::cell::LazyCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tars_kernel::definition::SessionDefinition;

pub(super) type IdleMaterials = (
    Context,
    SessionDefinition,
    Vec<tars_context::compact::HistoryRecordEntry>,
);
type DeferredUnit = LazyCell<Box<AgentUnit>, Box<dyn FnOnce() -> Box<AgentUnit> + Send>>;

enum Slot {
    Ready(Box<AgentUnit>),
    Stored {
        initial: Box<AgentSnapshot>,
        workspace: bool,
        gate: Arc<Mutex<()>>,
        build: Box<dyn FnOnce(IdleMaterials) -> AgentUnit + Send>,
    },
    Deferred {
        initial: Box<AgentSnapshot>,
        workspace: bool,
        unit: DeferredUnit,
    },
    Corrupt {
        initial: Box<AgentSnapshot>,
        workspace: bool,
        error: Arc<tars_store_sqlite::StoreError>,
    },
}

impl Slot {
    fn initialized(&self) -> Option<&AgentUnit> {
        match self {
            Self::Stored { .. } | Self::Corrupt { .. } => None,
            Self::Ready(unit) => Some(unit),
            Self::Deferred { unit, .. } => LazyCell::get(unit).map(Box::as_ref),
        }
    }

    fn initialized_mut(&mut self) -> Option<&mut AgentUnit> {
        match self {
            Self::Stored { .. } | Self::Corrupt { .. } => None,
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

    pub(super) fn store(
        &mut self,
        initial: AgentSnapshot,
        workspace: bool,
        build: impl FnOnce(IdleMaterials) -> AgentUnit + Send + 'static,
    ) {
        self.0.insert(
            initial.agent_id.clone(),
            Slot::Stored {
                initial: Box::new(initial),
                workspace,
                gate: Arc::new(Mutex::new(())),
                build: Box::new(build),
            },
        );
    }

    pub(super) fn corrupt_slot(
        &mut self,
        initial: AgentSnapshot,
        workspace: bool,
        error: Arc<tars_store_sqlite::StoreError>,
    ) {
        self.0.insert(
            initial.agent_id.clone(),
            Slot::Corrupt {
                initial: Box::new(initial),
                workspace,
                error,
            },
        );
    }

    pub(super) fn corrupt(&self, id: &str) -> Option<Arc<tars_store_sqlite::StoreError>> {
        match self.0.get(id)? {
            Slot::Corrupt { error, .. } => Some(error.clone()),
            _ => None,
        }
    }

    pub(super) fn stored(&self, id: &str) -> Option<(Arc<Mutex<()>>, u64)> {
        match self.0.get(id)? {
            Slot::Stored { gate, initial, .. } => Some((gate.clone(), initial.material_revision)),
            _ => None,
        }
    }

    pub(super) fn install(&mut self, id: &str, materials: IdleMaterials) {
        if matches!(self.0.get(id), Some(Slot::Stored { .. }))
            && let Some(Slot::Stored { build, .. }) = self.0.remove(id)
        {
            self.insert(id.to_owned(), build(materials));
        }
    }

    pub(super) fn contains_key(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    pub(super) fn snapshot(&self, id: &str) -> Option<AgentSnapshot> {
        let slot = self.0.get(id)?;
        match slot {
            Slot::Stored { initial, .. } | Slot::Corrupt { initial, .. } => {
                Some(initial.as_ref().clone())
            }
            Slot::Deferred { initial, unit, .. } if LazyCell::get(unit).is_none() => {
                Some(initial.as_ref().clone())
            }
            _ => slot.initialized().map(AgentUnit::snapshot),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn includes_workspace(&self, id: &str) -> bool {
        match self.0.get(id) {
            Some(Slot::Ready(unit)) => unit.mcp_scope.includes_workspace(),
            Some(
                Slot::Stored { workspace, .. }
                | Slot::Deferred { workspace, .. }
                | Slot::Corrupt { workspace, .. },
            ) => *workspace,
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
            Slot::Stored { .. } | Slot::Corrupt { .. } => return None,
            Slot::Ready(unit) => unit,
            Slot::Deferred { unit, .. } => LazyCell::force(unit).as_ref(),
        })
    }

    pub(super) fn get_mut(&mut self, id: &str) -> Option<&mut AgentUnit> {
        Some(match self.0.get_mut(id)? {
            Slot::Stored { .. } | Slot::Corrupt { .. } => return None,
            Slot::Ready(unit) => unit,
            Slot::Deferred { unit, .. } => LazyCell::force_mut(unit).as_mut(),
        })
    }
}
