use super::super::managed::ManagedSession;
use super::super::saving;
use super::super::types::*;
use super::SessionHost;
use std::sync::Arc;
use tars_execution::session::ConversationId;

impl SessionHost {
    /// List complete final records and individual corruption/lock observations.
    /// This does not resolve credentials or construct sessions.
    pub async fn list(&self) -> Result<Vec<SessionListing>, ApplicationError> {
        let store = self
            .inner
            .store
            .clone()
            .ok_or(ApplicationError::StoreUnavailable)?;
        let listed = saving::io(&self.inner, move || store.list_summaries()).await?;
        Ok(listed
            .into_iter()
            .map(|item| {
                let id: ConversationId = item.conversation_id.into();
                let created_at_ms = tars_kernel::time::created_at_from_id(id.as_str());
                SessionListing {
                    local: self.lookup(&id),
                    conversation_id: id,
                    record: item
                        .record
                        .map(|record| SavedSessionSummary {
                            block_count: record.block_count,
                            definition: record.definition,
                            model_override: record.model_override,
                            revision: record.revision,
                            title: record.title,
                            created_at_ms,
                            updated_at_ms: record.updated_at_ms,
                        })
                        .map_err(Arc::new),
                    active: item.active.map_err(Arc::new),
                }
            })
            .collect())
    }

    /// Resolve a session selector (`<full-id>`, unique `<prefix>`, or `"latest"`)
    /// read-only against the persistent store without constructing sessions.
    pub async fn resolve_session_selector(
        &self,
        selector: &str,
    ) -> Result<ConversationId, SessionSelectorError> {
        let trimmed = selector.trim();
        if trimmed.is_empty() {
            return Err(SessionSelectorError::EmptySelector);
        }
        let store = self
            .inner
            .store
            .clone()
            .ok_or(SessionSelectorError::StoreUnavailable)?;
        let owned_selector = trimmed.to_owned();
        let resolution = saving::io(&self.inner, move || store.resolve_selector(&owned_selector))
            .await
            .map_err(|err| match err {
                ApplicationError::StoreUnavailable => SessionSelectorError::StoreUnavailable,
                ApplicationError::Store(store_err) => SessionSelectorError::Store(store_err),
                other => SessionSelectorError::Store(Arc::new(
                    tars_store_sqlite::StoreError::InvalidDatabase(other.to_string()),
                )),
            })?;
        match resolution {
            tars_store_sqlite::SelectorResolution::Matched(id) => Ok(ConversationId::from(id)),
            tars_store_sqlite::SelectorResolution::NotFound => {
                Err(SessionSelectorError::NotFound {
                    selector: trimmed.to_owned(),
                })
            }
            tars_store_sqlite::SelectorResolution::Ambiguous {
                total_matches,
                candidates,
            } => {
                let candidates = candidates
                    .into_iter()
                    .map(|item| {
                        let short_id = item.conversation_id.chars().take(8).collect();
                        let conversation_id = ConversationId::from(item.conversation_id);
                        match item.record {
                            Ok(rec) => SessionCandidate {
                                conversation_id,
                                short_id,
                                title: rec.title,
                                model: rec
                                    .definition
                                    .with_model_override(rec.model_override.as_ref())
                                    .model,
                                updated_at_ms: rec.updated_at_ms,
                            },
                            Err(_) => SessionCandidate {
                                conversation_id,
                                short_id,
                                title: None,
                                model: "(corrupt)".to_owned(),
                                updated_at_ms: 0,
                            },
                        }
                    })
                    .collect();
                Err(SessionSelectorError::Ambiguous {
                    selector: trimmed.to_owned(),
                    total_matches,
                    candidates,
                })
            }
        }
    }

    /// Inspect one saved session record read-only without resolving credentials,
    /// locking, or mutating any Context, history, or artifact files.
    pub async fn inspect(
        &self,
        id: &ConversationId,
    ) -> Result<SavedSessionInspection, ApplicationError> {
        let store = self
            .inner
            .store
            .clone()
            .ok_or(ApplicationError::StoreUnavailable)?;
        let raw_id = id.as_str().to_owned();
        let created_at_ms = tars_kernel::time::created_at_from_id(id.as_str());
        let inspection = saving::io(&self.inner, move || {
            let Some(record) = store.read_saved(&raw_id)? else {
                return Ok(None);
            };
            let effective_definition = record.effective_definition();
            let usage = record.session_usage();
            let bytes = tars_context::compact::estimate::context_bytes(&record.context);
            let anchor = crate::assembly::resolve_persisted_anchor(
                bytes,
                record.prompt_anchor(),
                Some(&usage),
                !record.history.is_empty(),
            );
            let estimate_tokens =
                tars_context::compact::estimate::estimate_with_anchor(bytes, anchor);
            let context_usage = ContextUsage {
                estimate_tokens,
                context_window: effective_definition.context_window,
                auto_compact: record
                    .auto_compact
                    .unwrap_or(effective_definition.auto_compact),
                compact_threshold: record
                    .compact_threshold
                    .unwrap_or(effective_definition.compact_threshold),
            };
            let work_capacity = WorkCapacity {
                used: 0,
                capacity: record.definition.retained_work_capacity,
            };
            let skills_count = if record.definition.prelude.skills_enabled {
                tars_catalog::skills::SkillDiscovery::discover(
                    &record.definition.prelude.skill_dirs,
                    record.definition.workspace_root.as_deref(),
                    record.definition.prelude.include_workspace_skills,
                )
                .registry
                .len()
            } else {
                0
            };
            let dynamic_context_file_exists = match &record.definition.prelude.dynamic_custom {
                Some(tars_context::prelude::DynamicCustomSlot::File(path)) => {
                    Some(std::fs::metadata(path).is_ok_and(|meta| meta.is_file()))
                }
                _ => None,
            };
            let agent_rows = store.list_agents(&raw_id)?;
            let op_rows = store.list_operations(&raw_id)?;
            let mut agents = Vec::with_capacity(agent_rows.len());
            for agent in agent_rows {
                let context: causa::kernel::Context =
                    crate::material::decode_stored(agent.context_json.as_bytes())?;
                let history: Vec<tars_context::compact::HistoryRecordEntry> =
                    serde_json::from_str(&agent.history_index_json)
                        .map_err(tars_store_sqlite::StoreError::from)?;
                let operation_count = op_rows
                    .iter()
                    .filter(|op| op.target_agent_id == agent.agent_id)
                    .count();
                let pending_events = store
                    .list_pending_inbox_events(&raw_id, &agent.agent_id)?
                    .len();
                agents.push(SavedAgentSummary {
                    is_entry: agent.agent_id == raw_id,
                    agent_id: agent.agent_id,
                    name: agent.name,
                    preset_name: agent.preset_name,
                    interaction: agent.interaction,
                    material_revision: agent.material_revision,
                    block_count: context.blocks().len(),
                    history_records: history.len(),
                    operation_count,
                    pending_events,
                    created_at_ms: agent.created_at_ms,
                    updated_at_ms: agent.updated_at_ms,
                });
            }
            Ok(Some(SavedSessionInspection {
                conversation_id: record.conversation_id.into(),
                definition: record.definition,
                model_override: record.model_override,
                revision: record.revision,
                block_count: record.context.blocks().len(),
                context_usage,
                work_capacity,
                history_records: record.history.len(),
                usage,
                title: record.title,
                created_at_ms,
                updated_at_ms: record.updated_at_ms,
                skills_count,
                dynamic_context_file_exists,
                agents,
            }))
        })
        .await?
        .ok_or(ApplicationError::NotFound)?;
        Ok(inspection)
    }

    /// Inspect one persisted agent in a saved session without resolving credentials,
    /// locking, or mutating any Context, history, or database files.
    ///
    /// `agent_selector` matches an exact `agent_id` first, then a unique `name`
    /// within the session (returning [`ApplicationError::AmbiguousAgent`] when multiple
    /// agents share that name, or [`ApplicationError::NotFound`] when absent).
    pub async fn inspect_agent(
        &self,
        id: &ConversationId,
        agent_selector: &str,
    ) -> Result<SavedAgentInspection, ApplicationError> {
        let store = self
            .inner
            .store
            .clone()
            .ok_or(ApplicationError::StoreUnavailable)?;
        let raw_id = id.as_str().to_owned();
        let selector = agent_selector.to_owned();
        saving::io_semaphore(
            &self.inner.io,
            move || -> Result<SavedAgentInspection, ApplicationError> {
                let Some(record) = store.read_saved(&raw_id)? else {
                    return Err(ApplicationError::NotFound);
                };
                let agent_rows = store.list_agents(&raw_id)?;
                let agent = resolve_agent_row(&agent_rows, &raw_id, Some(&selector))?;
                let is_entry = agent.agent_id == raw_id;
                let definition: tars_kernel::definition::SessionDefinition =
                    serde_json::from_str(&agent.definition_json)
                        .map_err(tars_store_sqlite::StoreError::from)?;
                let context: causa::kernel::Context =
                    crate::material::decode_stored(agent.context_json.as_bytes())
                        .map_err(tars_store_sqlite::StoreError::from)?;
                let history: Vec<tars_context::compact::HistoryRecordEntry> =
                    serde_json::from_str(&agent.history_index_json)
                        .map_err(tars_store_sqlite::StoreError::from)?;
                let (usage, persisted_anchor) = match agent.usage_json.as_deref() {
                    Some(raw) => {
                        let wire = serde_json::from_str::<tars_store_sqlite::WireSessionUsage>(raw)
                            .map_err(tars_store_sqlite::StoreError::from)?;
                        (wire.to_session_usage(), wire.prompt_anchor())
                    }
                    None if is_entry => (record.session_usage(), record.prompt_anchor()),
                    None => (tars_execution::usage::SessionUsage::default(), None),
                };
                let bytes = tars_context::compact::estimate::context_bytes(&context);
                let anchor = crate::assembly::resolve_persisted_anchor(
                    bytes,
                    persisted_anchor,
                    Some(&usage),
                    !history.is_empty(),
                );
                let estimate_tokens =
                    tars_context::compact::estimate::estimate_with_anchor(bytes, anchor);
                let context_usage = ContextUsage {
                    estimate_tokens,
                    context_window: definition.context_window,
                    auto_compact: if is_entry {
                        record.auto_compact.unwrap_or(definition.auto_compact)
                    } else {
                        definition.auto_compact
                    },
                    compact_threshold: if is_entry {
                        record
                            .compact_threshold
                            .unwrap_or(definition.compact_threshold)
                    } else {
                        definition.compact_threshold
                    },
                };
                let op_rows = store.list_operations(&raw_id)?;
                let operations = op_rows
                    .into_iter()
                    .filter(|op| op.target_agent_id == agent.agent_id)
                    .map(|op| SavedOperationSummary {
                        operation_id: op.operation_id,
                        parent_operation_id: op.parent_operation_id,
                        parent_agent_id: op.parent_agent_id,
                        on_parent_complete: op.on_parent_complete,
                        depth: op.depth,
                        status: op.status,
                        result_bytes: op.result_bytes,
                        created_at_ms: op.created_at_ms,
                        finished_at_ms: op.finished_at_ms,
                    })
                    .collect();
                let pending_events = store
                    .list_pending_inbox_events(&raw_id, &agent.agent_id)?
                    .len();
                Ok(SavedAgentInspection {
                    conversation_id: record.conversation_id.into(),
                    agent_id: agent.agent_id.clone(),
                    name: agent.name.clone(),
                    preset_name: agent.preset_name.clone(),
                    interaction: agent.interaction,
                    is_entry,
                    definition,
                    material_revision: agent.material_revision,
                    block_count: context.blocks().len(),
                    context_usage,
                    history_records: history.len(),
                    usage,
                    operations,
                    pending_events,
                    created_at_ms: agent.created_at_ms,
                    updated_at_ms: agent.updated_at_ms,
                })
            },
        )
        .await
    }

    /// Expand the saved conversation history of one persisted agent without resolving
    /// credentials, acquiring the writer OS lock, or mutating any files.
    ///
    /// When `agent_selector` is `None`, the root entry agent (`id.as_str()`) is expanded.
    /// When `Some`, `agent_selector` matches an exact `agent_id` first, then a unique `name`.
    pub async fn read_saved_history(
        &self,
        id: &ConversationId,
        agent_selector: Option<&str>,
        last_n: Option<usize>,
    ) -> Result<tars_context::compact::ExpandedConversation, ApplicationError> {
        let store = self
            .inner
            .store
            .clone()
            .ok_or(ApplicationError::StoreUnavailable)?;
        let raw_id = id.as_str().to_owned();
        let selector = agent_selector.map(str::to_owned);
        saving::io_semaphore(
            &self.inner.io,
            move || -> Result<tars_context::compact::ExpandedConversation, ApplicationError> {
                let Some(record) = store.read_saved(&raw_id)? else {
                    return Err(ApplicationError::NotFound);
                };
                let (agent_id, context, history) = if let Some(sel) = selector.as_deref() {
                    let agent_rows = store.list_agents(&raw_id)?;
                    let agent = resolve_agent_row(&agent_rows, &raw_id, Some(sel))?;
                    if agent.agent_id == raw_id {
                        (raw_id.clone(), record.context, record.history)
                    } else {
                        let context: causa::kernel::Context =
                            crate::material::decode_stored(agent.context_json.as_bytes())
                                .map_err(tars_store_sqlite::StoreError::from)?;
                        let history: Vec<tars_context::compact::HistoryRecordEntry> =
                            serde_json::from_str(&agent.history_index_json)
                                .map_err(tars_store_sqlite::StoreError::from)?;
                        (agent.agent_id.clone(), context, history)
                    }
                } else {
                    (raw_id.clone(), record.context, record.history)
                };
                let history_store =
                    tars_store_sqlite::history::HistoryStore::open_read_only_for_agent(
                        store.root(),
                        &raw_id,
                        &agent_id,
                    );
                Ok(tars_context::compact::expand_conversation(
                    context.blocks(),
                    &history,
                    last_n,
                    |record_id| history_store.read(record_id),
                ))
            },
        )
        .await
    }

    /// Export a session's detached Context and any referenced `media:sha256:*`
    /// sidecar blobs without modifying the source session.
    ///
    /// Works for both an open idle session in this host and a saved closed
    /// session in the store. Fails closed if any referenced media blob is
    /// missing or corrupt.
    pub async fn export_session_materials(
        &self,
        id: &ConversationId,
        path: impl AsRef<std::path::Path>,
    ) -> Result<crate::material::ExportedMaterials, ApplicationError> {
        let output_path = path.as_ref().to_path_buf();
        let open_entry = {
            let entries = self
                .inner
                .entries
                .lock()
                .expect("directory has no callbacks");
            entries.get(id).cloned()
        };
        if let Some(entry) = open_entry {
            let managed = ManagedSession { entry };
            let snapshot = managed.read_materials()?;
            let detached = snapshot.detached_context();
            let refs = tars_context::media::collect_context_managed_media_refs(&detached);
            let vault = managed.media_vault();
            return saving::io_semaphore(&self.inner.io, move || {
                let blobs = vault.snapshot_blobs_for_refs(&refs)?;
                let blob_map: std::collections::BTreeMap<String, Vec<u8>> = blobs
                    .into_iter()
                    .map(|(reference, bytes)| (reference, bytes.to_vec()))
                    .collect();
                Ok::<_, ApplicationError>(crate::material::save_new_with_media(
                    &output_path,
                    &detached,
                    &blob_map,
                )?)
            })
            .await;
        }

        let store = self
            .inner
            .store
            .clone()
            .ok_or(ApplicationError::StoreUnavailable)?;
        let raw_id = id.as_str().to_owned();
        saving::io_semaphore(&self.inner.io, move || {
            let Some(record) = store.read_saved(&raw_id)? else {
                return Err(ApplicationError::NotFound);
            };
            let detached =
                crate::material::detach_history_references(&record.context, &record.history);
            let refs = tars_context::media::collect_context_managed_media_refs(&detached);
            let blobs = store.load_managed_media_blobs(&raw_id, &record)?;
            let blob_map: std::collections::BTreeMap<String, Vec<u8>> = blobs
                .into_iter()
                .filter(|(reference, _)| refs.contains(reference))
                .collect();
            Ok::<_, ApplicationError>(crate::material::save_new_with_media(
                &output_path,
                &detached,
                &blob_map,
            )?)
        })
        .await
    }
}

fn resolve_agent_row<'a>(
    agents: &'a [tars_store_sqlite::StoredAgentRow],
    entry_agent_id: &str,
    selector: Option<&str>,
) -> Result<&'a tars_store_sqlite::StoredAgentRow, ApplicationError> {
    let Some(selector) = selector else {
        return agents
            .iter()
            .find(|agent| agent.agent_id == entry_agent_id)
            .ok_or(ApplicationError::NotFound);
    };
    if let Some(exact) = agents.iter().find(|agent| agent.agent_id == selector) {
        return Ok(exact);
    }
    let named: Vec<&tars_store_sqlite::StoredAgentRow> = agents
        .iter()
        .filter(|agent| agent.name == selector)
        .collect();
    match named.as_slice() {
        [] => Err(ApplicationError::NotFound),
        [single] => Ok(single),
        many => Err(ApplicationError::AmbiguousAgent {
            name: selector.to_owned(),
            candidates: many.iter().map(|agent| agent.agent_id.clone()).collect(),
        }),
    }
}
