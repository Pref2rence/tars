use super::{
    Connection, ManagedSession, ResolvedCliConfig, Result, Server, Session, failed, invalid, s,
};
use tars_governance::PermissionMode;
use tars_kernel::definition::ModelSwitchTarget;

pub(super) const MODES: [(&str, &str); 4] = [
    ("read-only", "Read only"),
    ("ask", "Ask"),
    ("workspace-access", "Workspace access"),
    ("full-access", "Full access (no approvals)"),
];

struct Model {
    id: String,
    label: String,
    target: ModelSwitchTarget,
}

pub(super) struct Settings {
    models: Vec<Model>,
}

fn current(session: &ManagedSession) -> ModelSwitchTarget {
    let def = session
        .effective_definition()
        .unwrap_or_else(|| session.definition());
    ModelSwitchTarget::from_definition(session.active_profile(), &def)
}

impl Settings {
    pub(super) fn new(config: &ResolvedCliConfig, session: &ManagedSession) -> Self {
        let base = session.definition();
        let mut models = vec![Model {
            id: "original".into(),
            label: format!("{} (original)", base.model),
            target: ModelSwitchTarget::from_definition(None, &base),
        }];
        for (name, profile) in &config.model_profiles {
            for model in profile.available_models() {
                let overrides = tars_config::DefinitionOverrides {
                    model: Some(model.clone()),
                    workspace_root: base.workspace_root.clone(),
                    tools: Some(base.tools.clone()),
                    ..Default::default()
                };
                let Ok(def) = config.config.definition(Some(name), overrides) else {
                    continue;
                };
                models.push(Model {
                    id: format!("{}:{name}:{model}", name.len()),
                    label: format!("{name} / {model}"),
                    target: ModelSwitchTarget::from_definition(Some(name.clone()), &def),
                });
            }
        }
        // A saved override can outlive its profile or differ from today's endpoint.
        let saved = current(session);
        if !models.iter().any(|m| m.target == saved) {
            models.push(Model {
                id: "saved".into(),
                label: format!("{} (saved)", saved.model),
                target: saved,
            });
        }
        Self { models }
    }

    pub(super) fn options(
        &self,
        session: &ManagedSession,
        mode: &'static str,
    ) -> Vec<s::SessionConfigOption> {
        use s::{SessionConfigOptionCategory as Category, SessionConfigSelectOption as Choice};
        let mut options = vec![select(
            "mode",
            "Permissions",
            Category::Mode,
            mode,
            MODES
                .iter()
                .map(|&(id, name)| Choice::new(id, name))
                .collect(),
        )];
        if self.models.len() > 1 {
            let active = current(session);
            if let Some(selected) = self.models.iter().find(|m| m.target == active) {
                let choices = self
                    .models
                    .iter()
                    .map(|m| {
                        let choice = Choice::new(m.id.clone(), m.label.clone());
                        if let Some(modalities) = &m.target.input_modalities {
                            let mut meta = s::Meta::new();
                            meta.insert(
                                "tars.dev/inputModalities".to_owned(),
                                serde_json::json!(modalities),
                            );
                            choice.meta(meta)
                        } else {
                            choice
                        }
                    })
                    .collect();
                options.push(select(
                    "model",
                    "Model",
                    Category::Model,
                    &selected.id,
                    choices,
                ));
            }
        }
        let effort = session.reasoning_effort();
        let levels = efforts(session);
        let choices = levels
            .iter()
            .map(|v| Choice::new(v.clone(), v.clone()))
            .collect();
        options.push(select(
            "thought_level",
            "Reasoning effort",
            Category::ThoughtLevel,
            effort.as_deref().unwrap_or("default"),
            choices,
        ));
        options
    }
}

fn efforts(session: &ManagedSession) -> Vec<String> {
    let mut levels = vec!["default".into(), "off".into()];
    levels.extend(session.enabled_reasoning_efforts());
    if let Some(value) = session.reasoning_effort()
        && !levels.contains(&value)
    {
        levels.push(value);
    }
    levels
}

fn select(
    id: &'static str,
    name: &'static str,
    category: s::SessionConfigOptionCategory,
    value: &str,
    choices: Vec<s::SessionConfigSelectOption>,
) -> s::SessionConfigOption {
    s::SessionConfigOption::new(
        id,
        name,
        s::SessionConfigKind::Select(s::SessionConfigSelect::new(value.to_owned(), choices)),
    )
    .category(category)
}

impl Server {
    pub(super) fn configure(
        &self,
        id: s::SessionId,
        key: &str,
        value: &str,
        cx: Connection,
        respond: impl FnOnce(Result<Vec<s::SessionConfigOption>>) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let (session, _) = match self.reserve(&id) {
            Ok(v) => v,
            Err(e) => return respond(Err(e)),
        };
        let (key, value) = (key.to_owned(), value.to_owned());
        self.tasks.spawn(async move {
            let result = session.change(id, &key, &value, cx).await;
            session.release(|| respond(result));
        });
        Ok(())
    }
}

impl Session {
    async fn change(
        &self,
        id: s::SessionId,
        key: &str,
        value: &str,
        cx: Connection,
    ) -> Result<Vec<s::SessionConfigOption>> {
        let session = &self.managed;
        session
            .wait_saved()
            .await
            .map_err(|_| failed("session save blocked"))?;
        match key {
            "mode" => {
                let mode = value
                    .parse::<PermissionMode>()
                    .ok()
                    .filter(|m| m.as_str() == value)
                    .ok_or_else(|| invalid("invalid permission mode"))?;
                session
                    .set_permission_mode(mode)
                    .map_err(|_| failed("cannot change mode"))?;
            }
            "model" if self.settings.models.len() > 1 => {
                let model = self
                    .settings
                    .models
                    .iter()
                    .find(|m| m.id == value)
                    .ok_or_else(|| invalid("unknown model"))?;
                session
                    .switch_model(model.target.clone())
                    .map_err(|_| failed("cannot switch model"))?;
            }
            "thought_level" if efforts(session).iter().any(|v| v == value) => {
                session
                    .set_reasoning_effort((value != "default").then(|| value.to_owned()))
                    .map_err(|_| failed("cannot set reasoning effort"))?;
            }
            _ => return Err(invalid("invalid configuration option")),
        }
        session
            .wait_saved()
            .await
            .map_err(|_| failed("configuration save failed"))?;
        let mode = session
            .permission_mode()
            .ok_or_else(|| failed("permission mode unavailable"))?
            .0
            .as_str();
        let options = self.settings.options(session, mode);
        if key == "mode" {
            cx.send_notification(s::SessionNotification::new(
                id.clone(),
                s::SessionUpdate::CurrentModeUpdate(s::CurrentModeUpdate::new(mode)),
            ))?;
        }
        if key == "model"
            && let Some(usage) = super::context::usage(session)
        {
            cx.send_notification(s::SessionNotification::new(id.clone(), usage))?;
        }
        cx.send_notification(s::SessionNotification::new(
            id,
            s::SessionUpdate::ConfigOptionUpdate(s::ConfigOptionUpdate::new(options.clone())),
        ))?;
        Ok(options)
    }
}
