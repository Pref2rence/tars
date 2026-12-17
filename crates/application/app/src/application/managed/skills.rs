use super::{ApplicationError, Lifecycle, ManagedSession, saving};
use std::path::Path;
use tars_catalog::skills::SkillDiscovery;

impl ManagedSession {
    /// Attach or detach a local directory of skill packages for this session.
    /// Scanning runs outside the entry lock. A concurrent source change invalidates the result.
    pub fn set_skill_source(&self, root: &Path, attach: bool) -> Result<(), ApplicationError> {
        let invalid = || {
            ApplicationError::Definition(
                tars_kernel::definition::DefinitionError::InvalidPreludeConfig,
            )
        };
        let def = self.definition();
        if !root.is_absolute() || !def.prelude.skills_enabled {
            return Err(invalid());
        }
        let path = root.canonicalize().or_else(|_| {
            if attach {
                Err(invalid())
            } else {
                Ok(root.to_owned())
            }
        })?;
        let mut dirs = def.prelude.skill_dirs.clone();
        if attach {
            if dirs.contains(&path) || !path.is_dir() {
                return Err(invalid());
            }
            dirs.push(path.clone());
        } else {
            let idx = dirs
                .iter()
                .position(|d| d == &path || d == root)
                .ok_or_else(invalid)?;
            dirs.remove(idx);
        }
        let registry = SkillDiscovery::discover(
            &dirs,
            def.workspace_root.as_deref(),
            def.prelude.include_workspace_skills,
        )
        .registry;
        if attach && !registry.iter().any(|s| s.source_root == path) {
            return Err(invalid());
        }
        self.update_skill_settings(Some(registry), |prelude| {
            if prelude.skill_dirs != def.prelude.skill_dirs {
                return Err(ApplicationError::StaleInstance);
            }
            prelude.skill_dirs = dirs;
            Ok(())
        })
    }

    /// Loaded skill digests reported by the root agent's load_skill tracker.
    pub fn loaded_skill_digests(&self) -> std::collections::HashMap<String, String> {
        self.entry
            .with_root_unit(|unit| unit.resources.as_ref().map(|r| r.loaded_skills.digests()))
            .flatten()
            .unwrap_or_default()
    }

    /// Session catalog for management, including disabled entries.
    pub fn skill_catalog(&self) -> Vec<tars_catalog::skills::SkillEntry> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Vec::new();
        }
        self.entry
            .skill_registry
            .read()
            .expect("skill registry lock")
            .all()
            .cloned()
            .collect()
    }

    /// Change future loads without removing historical context or changing global defaults.
    pub fn set_skill_enabled(&self, name: &str, enabled: bool) -> Result<(), ApplicationError> {
        self.update_skill_settings(None, |prelude| {
            if !self
                .entry
                .skill_registry
                .read()
                .expect("skill registry lock")
                .all()
                .any(|s| s.name == name)
            {
                return Err(ApplicationError::Definition(
                    tars_kernel::definition::DefinitionError::InvalidPreludeConfig,
                ));
            }
            if enabled {
                prelude.disabled_skills.remove(name);
            } else {
                prelude.disabled_skills.insert(name.to_owned());
            }
            Ok(())
        })
    }

    fn update_skill_settings(
        &self,
        scanned: Option<tars_catalog::skills::SkillRegistry>,
        change: impl FnOnce(
            &mut tars_kernel::definition::PreludeDefinition,
        ) -> Result<(), ApplicationError>,
    ) -> Result<(), ApplicationError> {
        let mut state = self.entry.lock();
        self.entry.new_mutation(&state)?;
        let def = state
            .definition
            .as_mut()
            .ok_or(ApplicationError::InstanceGone)?;
        let mut next = def.prelude.clone();
        change(&mut next)?;
        if next == def.prelude {
            return Ok(());
        }
        let previous = std::mem::replace(&mut def.prelude, next);
        if state.persistent
            && let Err(err) = saving::prepare(&self.entry, &mut state)
        {
            state
                .definition
                .as_mut()
                .expect("published definition")
                .prelude = previous;
            return Err(err);
        }
        let mut registry = self
            .entry
            .skill_registry
            .write()
            .expect("skill registry lock");
        *registry = scanned
            .unwrap_or_else(|| std::mem::take(&mut *registry))
            .with_disabled(
                &state
                    .definition
                    .as_ref()
                    .expect("published definition")
                    .prelude
                    .disabled_skills,
            );
        drop(registry);
        self.entry.notify();
        Ok(())
    }

    /// Sorted snapshot of skills currently available in this open session.
    ///
    /// Returns an empty vector after the session closes or if the engine is absent.
    pub fn available_skills(&self) -> Vec<tars_catalog::skills::SkillEntry> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Vec::new();
        }
        let has_engine = self
            .entry
            .with_root_unit(|unit| unit.engine.is_some())
            .unwrap_or(false);
        if !has_engine {
            return Vec::new();
        }
        let guard = self
            .entry
            .skill_registry
            .read()
            .expect("skill registry lock");
        guard.iter().cloned().collect()
    }
}
