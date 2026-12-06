use super::super::saving;
use super::super::types::*;
use super::super::{PromptHistoryItem, TrustedWorkspaceFolder};
use super::{SessionHost, map_workflow_store_error};
use std::path::{Path, PathBuf};

impl SessionHost {
    /// Return whether `workspace_root` has been trusted at the folder level.
    ///
    /// Returns `Ok(false)` when this host has no persistent store (`store = None`),
    /// when `<store_root>/tars.db` does not exist yet, when the database is still on
    /// schema v1, or when `workspace_root` does not exist on disk.
    pub async fn is_workspace_folder_trusted(
        &self,
        workspace_root: &Path,
    ) -> Result<bool, ApplicationError> {
        let Some(store) = self.inner.store.clone() else {
            return Ok(false);
        };
        let path = workspace_root.to_path_buf();
        saving::io_semaphore(&self.inner.io, move || {
            store
                .is_workspace_folder_trusted(&path)
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// Persist folder-level trust for `workspace_root`.
    ///
    /// Canonicalizes `workspace_root`, verifies it is a directory, and stores its
    /// hash and canonical path in `trusted_workspaces`. Does not trust `.tars/`
    /// rules or agent definitions. Fails with [`ApplicationError::StoreUnavailable`]
    /// when this host has no persistent store.
    pub async fn trust_workspace_folder(
        &self,
        workspace_root: &Path,
    ) -> Result<(), ApplicationError> {
        let store = self
            .inner
            .store
            .clone()
            .ok_or(ApplicationError::StoreUnavailable)?;
        let path = workspace_root.to_path_buf();
        saving::io_semaphore(&self.inner.io, move || {
            store
                .trust_workspace_folder(&path)
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// List all persisted trusted workspace folders ordered by most recently trusted first.
    ///
    /// Returns an empty list when this host has no persistent store (`store = None`),
    /// when `<store_root>/tars.db` does not exist yet, or when the database is on schema v1.
    pub async fn list_trusted_workspace_folders(
        &self,
    ) -> Result<Vec<TrustedWorkspaceFolder>, ApplicationError> {
        let Some(store) = self.inner.store.clone() else {
            return Ok(Vec::new());
        };
        saving::io_semaphore(&self.inner.io, move || {
            store
                .list_trusted_workspace_folders()
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// Revoke folder-level trust for `workspace_root`, returning whether a record was removed.
    ///
    /// Never creates `<store_root>/tars.db` or upgrades a schema v1 database, and never
    /// touches `sessions` or `workspace_trust`. Fails with
    /// [`ApplicationError::StoreUnavailable`] when this host has no persistent store.
    pub async fn revoke_workspace_folder_trust(
        &self,
        workspace_root: &Path,
    ) -> Result<bool, ApplicationError> {
        let store = self
            .inner
            .store
            .clone()
            .ok_or(ApplicationError::StoreUnavailable)?;
        let path = workspace_root.to_path_buf();
        saving::io_semaphore(&self.inner.io, move || {
            store
                .revoke_workspace_folder_trust(&path)
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// Return whether automatic repair for potential side-effect interrupts has
    /// been explicitly persisted for `workspace_root`.
    ///
    /// Returns `Ok(false)` when this host has no persistent store (`store = None`),
    /// when `<store_root>/tars.db` does not exist yet, when on schema `< 9`, or
    /// when `workspace_root` does not exist on disk.
    pub async fn is_workspace_auto_repair_enabled(
        &self,
        workspace_root: &Path,
    ) -> Result<bool, ApplicationError> {
        let Some(store) = self.inner.store.clone() else {
            return Ok(false);
        };
        let path = workspace_root.to_path_buf();
        saving::io_semaphore(&self.inner.io, move || {
            store
                .is_workspace_auto_repair_enabled(&path)
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// Enable or disable automatic repair for potential side-effect interrupts
    /// for `workspace_root` in `<store_root>/tars.db`.
    ///
    /// Fails with [`ApplicationError::StoreUnavailable`] when this host has no
    /// persistent store.
    pub async fn set_workspace_auto_repair(
        &self,
        workspace_root: &Path,
        enabled: bool,
    ) -> Result<(), ApplicationError> {
        let store = self
            .inner
            .store
            .clone()
            .ok_or(ApplicationError::StoreUnavailable)?;
        let path = workspace_root.to_path_buf();
        saving::io_semaphore(&self.inner.io, move || {
            store
                .set_workspace_auto_repair(&path, enabled)
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// Record a submitted user prompt in persistent prompt history.
    ///
    /// No-ops and returns `Ok(())` when this host has no persistent store
    /// (`store = None`) or when `prompt_text` is empty/whitespace-only.
    pub async fn record_prompt_history(
        &self,
        workspace_root: Option<PathBuf>,
        prompt_text: String,
    ) -> Result<(), ApplicationError> {
        let Some(store) = self.inner.store.clone() else {
            return Ok(());
        };
        saving::io_semaphore(&self.inner.io, move || {
            store
                .record_prompt_history(workspace_root.as_deref(), &prompt_text)
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// List recorded user prompt history newest-first.
    ///
    /// Returns an empty list when this host has no persistent store
    /// (`store = None`), when `<store_root>/tars.db` does not exist yet, or when
    /// the database is on schema v1–v3.
    pub async fn list_prompt_history(
        &self,
        workspace_root: Option<PathBuf>,
        current_workspace_only: bool,
        limit: usize,
    ) -> Result<Vec<PromptHistoryItem>, ApplicationError> {
        let Some(store) = self.inner.store.clone() else {
            return Ok(Vec::new());
        };
        saving::io_semaphore(&self.inner.io, move || {
            store
                .list_prompt_history(workspace_root.as_deref(), current_workspace_only, limit)
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// Persist the user's most recently chosen interactive reasoning effort for
    /// `model` in SQLite (`model_reasoning_preferences`).
    ///
    /// No-ops and returns `Ok(())` when this host has no persistent store
    /// (`store = None`).
    pub async fn record_model_reasoning_effort(
        &self,
        model: String,
        effort: String,
    ) -> Result<(), ApplicationError> {
        let Some(store) = self.inner.store.clone() else {
            return Ok(());
        };
        saving::io_semaphore(&self.inner.io, move || {
            store
                .record_model_reasoning_effort(&model, &effort)
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// Read the last recorded interactive reasoning effort preference for `model`
    /// from SQLite (`model_reasoning_preferences`).
    ///
    /// Returns `Ok(None)` when this host has no persistent store (`store = None`),
    /// when `<store_root>/tars.db` does not exist yet, or on schema v1–v7.
    pub async fn preferred_reasoning_effort(
        &self,
        model: String,
    ) -> Result<Option<String>, ApplicationError> {
        let Some(store) = self.inner.store.clone() else {
            return Ok(None);
        };
        saving::io_semaphore(&self.inner.io, move || {
            store
                .read_model_reasoning_effort(&model)
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// Remove any remembered interactive reasoning effort preference for `model`
    /// from SQLite (`model_reasoning_preferences`).
    ///
    /// No-ops and returns `Ok(())` when this host has no persistent store (`store = None`).
    pub async fn clear_model_reasoning_effort(
        &self,
        model: String,
    ) -> Result<(), ApplicationError> {
        let Some(store) = self.inner.store.clone() else {
            return Ok(());
        };
        saving::io_semaphore(&self.inner.io, move || {
            store
                .clear_model_reasoning_effort(&model)
                .map_err(map_workflow_store_error)
        })
        .await
    }

    /// Load all remembered interactive reasoning effort preferences (`model -> effort`)
    /// from SQLite (`model_reasoning_preferences`).
    ///
    /// Returns an empty map when this host has no persistent store (`store = None`),
    /// when `<store_root>/tars.db` does not exist yet, or on schema v1–v7.
    pub async fn list_model_reasoning_efforts(
        &self,
    ) -> Result<std::collections::BTreeMap<String, String>, ApplicationError> {
        let Some(store) = self.inner.store.clone() else {
            return Ok(std::collections::BTreeMap::new());
        };
        saving::io_semaphore(&self.inner.io, move || {
            store
                .list_model_reasoning_efforts()
                .map_err(map_workflow_store_error)
        })
        .await
    }
}
