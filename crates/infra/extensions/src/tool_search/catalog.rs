//! Source-agnostic catalog of deferred tool metadata used by `tool_search`.

use causa::kernel::ToolDefinition;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Metadata describing one deferred tool without retaining its full JSON schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeferredToolEntry {
    /// Canonical model-facing tool name.
    pub name: String,
    /// Owning source identifier (e.g., MCP server ID or future built-in group ID).
    pub source_id: String,
    /// Concise tool description supplied by the source.
    pub description: String,
    /// Top-level JSON parameter property names extracted from `parameters.properties`.
    pub property_names: Vec<String>,
    /// Serialized byte length of the full [`ToolDefinition`] JSON.
    pub schema_bytes: usize,
}

impl DeferredToolEntry {
    /// Construct a [`DeferredToolEntry`] from a [`ToolDefinition`] and its owning `source_id`.
    pub fn from_definition(source_id: impl Into<String>, definition: &ToolDefinition) -> Self {
        let property_names = extract_property_names(&definition.parameters);
        Self {
            name: definition.name.clone(),
            source_id: source_id.into(),
            description: tars_kernel::policy::without_permission_mode_hint(&definition.description)
                .to_owned(),
            property_names,
            schema_bytes: serialized_tool_definition_bytes(definition),
        }
    }
}

/// Compute the serialized JSON byte size of a [`ToolDefinition`].
pub fn serialized_tool_definition_bytes(definition: &ToolDefinition) -> usize {
    serde_json::to_vec(definition).map_or(0, |bytes| bytes.len())
}

fn extract_property_names(parameters: &Value) -> Vec<String> {
    parameters
        .get("properties")
        .and_then(Value::as_object)
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default()
}

/// Thread-safe, source-agnostic catalog of currently deferred tool entries.
///
/// Entries are keyed deterministically by canonical tool name. A monotonic
/// [`Self::version`] counter increments only when catalog contents actually change.
#[derive(Debug, Default)]
pub struct DeferredToolCatalog {
    entries: RwLock<BTreeMap<String, DeferredToolEntry>>,
    version: AtomicU64,
}

impl DeferredToolCatalog {
    /// Construct an empty deferred tool catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a catalog pre-populated with `entries`.
    pub fn from_entries(entries: impl IntoIterator<Item = DeferredToolEntry>) -> Self {
        let mut map = BTreeMap::new();
        for entry in entries {
            map.insert(entry.name.clone(), entry);
        }
        Self {
            entries: RwLock::new(map),
            version: AtomicU64::new(0),
        }
    }

    /// Monotonic version incremented whenever the catalog entries change.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    /// Number of deferred tools currently registered.
    pub fn len(&self) -> usize {
        self.entries.read().expect("deferred catalog lock").len()
    }

    /// Whether no deferred tools are registered.
    pub fn is_empty(&self) -> bool {
        self.entries
            .read()
            .expect("deferred catalog lock")
            .is_empty()
    }

    /// Sum of serialized JSON schema byte sizes across all registered entries.
    pub fn total_bytes(&self) -> usize {
        self.entries
            .read()
            .expect("deferred catalog lock")
            .values()
            .map(|entry| entry.schema_bytes)
            .sum()
    }

    /// Whether `name` exists in the deferred catalog.
    pub fn contains(&self, name: &str) -> bool {
        self.entries
            .read()
            .expect("deferred catalog lock")
            .contains_key(name)
    }

    /// Look up one deferred tool entry by canonical name.
    pub fn get(&self, name: &str) -> Option<DeferredToolEntry> {
        self.entries
            .read()
            .expect("deferred catalog lock")
            .get(name)
            .cloned()
    }

    pub(super) fn names(&self) -> std::collections::HashSet<String> {
        self.entries
            .read()
            .expect("deferred catalog lock")
            .keys()
            .cloned()
            .collect()
    }

    /// Snapshot all deferred tool entries sorted by canonical tool name.
    pub fn entries(&self) -> Vec<DeferredToolEntry> {
        self.entries
            .read()
            .expect("deferred catalog lock")
            .values()
            .cloned()
            .collect()
    }

    /// Snapshot deferred tool names grouped deterministically by `source_id`.
    pub fn grouped_by_source(&self) -> BTreeMap<String, Vec<String>> {
        let guard = self.entries.read().expect("deferred catalog lock");
        let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for entry in guard.values() {
            grouped
                .entry(entry.source_id.clone())
                .or_default()
                .push(entry.name.clone());
        }
        grouped
    }

    /// Replace all entries belonging to `source_id` atomically.
    ///
    /// Returns `true` (and increments [`Self::version`]) when the catalog changed.
    pub fn replace_source(
        &self,
        source_id: &str,
        next_entries: impl IntoIterator<Item = DeferredToolEntry>,
    ) -> bool {
        let mut guard = self.entries.write().expect("deferred catalog lock");
        let mut next = guard.clone();
        next.retain(|_, entry| entry.source_id != source_id);
        for entry in next_entries {
            next.insert(entry.name.clone(), entry);
        }
        if next == *guard {
            return false;
        }
        *guard = next;
        self.version.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// Remove all entries belonging to `source_id`.
    ///
    /// Returns `true` (and increments [`Self::version`]) if any entries were removed.
    pub fn remove_source(&self, source_id: &str) -> bool {
        let mut guard = self.entries.write().expect("deferred catalog lock");
        let before = guard.len();
        guard.retain(|_, entry| entry.source_id != source_id);
        if guard.len() == before {
            return false;
        }
        self.version.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// Replace the entire catalog atomically.
    ///
    /// Returns `true` (and increments [`Self::version`]) when the catalog changed.
    pub fn replace_all(&self, next_entries: impl IntoIterator<Item = DeferredToolEntry>) -> bool {
        let mut next = BTreeMap::new();
        for entry in next_entries {
            next.insert(entry.name.clone(), entry);
        }
        let mut guard = self.entries.write().expect("deferred catalog lock");
        if next == *guard {
            return false;
        }
        *guard = next;
        self.version.fetch_add(1, Ordering::SeqCst);
        true
    }
}
