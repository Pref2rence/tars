//! Configuration file, profile, credentials store, and MCP env var diagnostics.

use super::types::{DoctorInput, DoctorItem, DoctorStatus, push_item};
use std::collections::BTreeSet;
use std::path::PathBuf;
use tars_config::{CredentialsError, CredentialsStore, default_config_path};
use tars_kernel::definition::{
    CredentialRef, McpServerConfig, Provider, SessionDefinition, valid_environment_name,
};

pub(super) fn check_config(
    input: &DoctorInput<'_>,
    items: &mut Vec<DoctorItem>,
) -> Option<SessionDefinition> {
    if input.config_disabled {
        push_item(
            items,
            "config",
            "Config file",
            DoctorStatus::Ok,
            "disabled (--no-config)",
            None,
        );
    } else if let Some(path) = input.config_path.or_else(|| input.config.source()) {
        push_item(
            items,
            "config",
            "Config file",
            DoctorStatus::Ok,
            format!("loaded {}", path.display()),
            None,
        );
    } else {
        let detail = match default_config_path() {
            Some(path) => format!("not found at {}", path.display()),
            None => "no user config file found".to_owned(),
        };
        push_item(
            items,
            "config",
            "Config file",
            DoctorStatus::Warn,
            detail,
            Some("run `tars` in a terminal for guided setup or create config.toml".into()),
        );
    }

    for warning in input.config.warnings() {
        push_item(
            items,
            "config",
            "Config warning",
            DoctorStatus::Warn,
            warning.clone(),
            None,
        );
    }

    match input.config.preset(input.profile) {
        Ok(Some(def)) => {
            let name = input
                .profile
                .or_else(|| input.config.default_profile())
                .unwrap_or("default");
            push_item(
                items,
                "config",
                "Profile",
                DoctorStatus::Ok,
                format!(
                    "{name}: provider={}, model={}",
                    def.provider.as_str(),
                    def.model
                ),
                None,
            );
            if def.provider == Provider::Anthropic && def.max_output_tokens.is_none() {
                push_item(
                    items,
                    "config",
                    "Anthropic max_output_tokens",
                    DoctorStatus::Fail,
                    "Anthropic requests require a positive max_output_tokens setting",
                    Some(format!(
                        "set `max_output_tokens = 4096` under [profiles.{name}] in config.toml"
                    )),
                );
            }
            Some(def)
        }
        Ok(None) => {
            let (detail, hint) = if input.config_disabled || input.config.source().is_none() {
                (
                    "no default profile configured",
                    "pass --provider/--model or configure [profiles.default] in config.toml",
                )
            } else {
                (
                    "config loaded without a default profile",
                    "set `default_profile` in config.toml or pass --profile",
                )
            };
            push_item(
                items,
                "config",
                "Profile",
                DoctorStatus::Warn,
                detail,
                Some(hint.to_owned()),
            );
            None
        }
        Err(err) => {
            push_item(
                items,
                "config",
                "Profile",
                DoctorStatus::Fail,
                err.to_string(),
                Some("check [profiles] and default_profile in config.toml".into()),
            );
            None
        }
    }
}

pub(super) fn check_credentials(
    input: &DoctorInput<'_>,
    resolved_profile: Option<&SessionDefinition>,
    items: &mut Vec<DoctorItem>,
) {
    let profile_cred = resolved_profile.map(|def| &def.credential);
    let mut insecure_store_path: Option<PathBuf> = None;
    let loaded_store = match input.credentials_path {
        None => {
            match profile_cred {
                Some(CredentialRef::Store(name)) => {
                    let detail = if input.config_disabled {
                        "disabled (--no-config); active profile requires credentials store"
                    } else {
                        "credentials.toml path could not be resolved"
                    };
                    push_item(
                        items,
                        "credentials",
                        "Credentials store",
                        DoctorStatus::Fail,
                        detail,
                        Some(format!(
                            "omit --no-config and run `tars auth set {name}`, or pass --api-key-env <VAR>"
                        )),
                    );
                }
                Some(CredentialRef::Environment(_)) => {
                    let detail = if input.config_disabled {
                        "disabled (--no-config); active profile uses environment variable"
                    } else {
                        "not configured (active profile uses environment variable)"
                    };
                    push_item(
                        items,
                        "credentials",
                        "Credentials store",
                        DoctorStatus::Ok,
                        detail,
                        None,
                    );
                }
                None => {
                    if input.config_disabled {
                        push_item(
                            items,
                            "credentials",
                            "Credentials store",
                            DoctorStatus::Ok,
                            "disabled (--no-config)",
                            None,
                        );
                    } else {
                        push_item(
                            items,
                            "credentials",
                            "Credentials store",
                            DoctorStatus::Warn,
                            "credentials.toml path could not be resolved",
                            Some("set HOME/TARS_HOME or pass --api-key-env <VAR>".into()),
                        );
                    }
                }
            }
            None
        }
        Some(path) => match CredentialsStore::load_optional(path) {
            Ok(Some(store)) => {
                let count = store.list_names().len();
                let noun = if count == 1 { "entry" } else { "entries" };
                push_item(
                    items,
                    "credentials",
                    "Credentials store",
                    DoctorStatus::Ok,
                    format!("loaded {} ({count} {noun})", path.display()),
                    None,
                );
                Some(store)
            }
            Ok(None) => {
                match profile_cred {
                    Some(CredentialRef::Store(name)) => {
                        push_item(
                            items,
                            "credentials",
                            "Credentials store",
                            DoctorStatus::Fail,
                            format!("not found at {}", path.display()),
                            Some(format!("run `tars auth set {name}`")),
                        );
                    }
                    Some(CredentialRef::Environment(_)) => {
                        push_item(
                            items,
                            "credentials",
                            "Credentials store",
                            DoctorStatus::Ok,
                            format!(
                                "not created at {} (active profile uses environment variable)",
                                path.display()
                            ),
                            None,
                        );
                    }
                    None => {
                        push_item(
                            items,
                            "credentials",
                            "Credentials store",
                            DoctorStatus::Warn,
                            format!("not found at {}", path.display()),
                            Some("run `tars auth set <name>` to store an API key".into()),
                        );
                    }
                }
                None
            }
            Err(CredentialsError::InsecurePermissions {
                path: bad_path,
                mode,
            }) => {
                push_item(
                    items,
                    "credentials",
                    "Credentials store",
                    DoctorStatus::Fail,
                    format!("insecure permissions {mode:04o} on {}", bad_path.display()),
                    Some(format!("run: chmod 600 {}", bad_path.display())),
                );
                insecure_store_path = Some(bad_path);
                None
            }
            Err(err) => {
                push_item(
                    items,
                    "credentials",
                    "Credentials store",
                    DoctorStatus::Fail,
                    err.to_string(),
                    Some(format!(
                        "fix or recreate {} (e.g. `tars auth set <name>`)",
                        path.display()
                    )),
                );
                None
            }
        },
    };

    if let Some(def) = resolved_profile {
        match &def.credential {
            CredentialRef::Environment(env_name) => {
                if env_var_is_set(env_name) {
                    push_item(
                        items,
                        "credentials",
                        format!("Env {env_name}"),
                        DoctorStatus::Ok,
                        "set",
                        None,
                    );
                } else {
                    push_item(
                        items,
                        "credentials",
                        format!("Env {env_name}"),
                        DoctorStatus::Fail,
                        "not set",
                        Some(format!("export {env_name}=...")),
                    );
                }
            }
            CredentialRef::Store(name) => match &loaded_store {
                Some(store) if store.get(name).is_some() => {
                    push_item(
                        items,
                        "credentials",
                        format!("Store {name}"),
                        DoctorStatus::Ok,
                        "stored",
                        None,
                    );
                }
                Some(_) => {
                    push_item(
                        items,
                        "credentials",
                        format!("Store {name}"),
                        DoctorStatus::Fail,
                        "not found in credentials store",
                        Some(format!("run `tars auth set {name}`")),
                    );
                }
                None => {
                    let hint = if let Some(bad_path) = &insecure_store_path {
                        format!("run: chmod 600 {}", bad_path.display())
                    } else if input.credentials_path.is_none() && input.config_disabled {
                        format!(
                            "omit --no-config and run `tars auth set {name}`, or pass --api-key-env <VAR>"
                        )
                    } else {
                        format!("run `tars auth set {name}`")
                    };
                    push_item(
                        items,
                        "credentials",
                        format!("Store {name}"),
                        DoctorStatus::Fail,
                        "unavailable (credentials store not loaded)",
                        Some(hint),
                    );
                }
            },
        }
    }

    let servers: Vec<&McpServerConfig> = match resolved_profile {
        Some(def) => def.mcp_servers.iter().collect(),
        None => input.config.mcp_servers().values().collect(),
    };

    for server in servers {
        for var in collect_required_mcp_env_vars(server) {
            if env_var_is_set(&var) {
                push_item(
                    items,
                    "credentials",
                    format!("MCP env {var} ({})", server.id),
                    DoctorStatus::Ok,
                    "set",
                    None,
                );
            } else {
                let status = if server.required {
                    DoctorStatus::Fail
                } else {
                    DoctorStatus::Warn
                };
                push_item(
                    items,
                    "credentials",
                    format!("MCP env {var} ({})", server.id),
                    status,
                    "not set",
                    Some(format!("export {var}=...")),
                );
            }
        }
    }
}

fn env_var_is_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|val| !val.is_empty())
}

fn collect_required_mcp_env_vars(server: &McpServerConfig) -> BTreeSet<String> {
    let mut vars = BTreeSet::new();
    if let Some(url) = &server.url {
        extract_required_template_vars(url, &mut vars);
    }
    for arg in &server.args {
        extract_required_template_vars(arg, &mut vars);
    }
    for val in server.env.values() {
        extract_required_template_vars(val, &mut vars);
    }
    for val in server.headers.values() {
        extract_required_template_vars(val, &mut vars);
    }
    vars
}

fn extract_required_template_vars(template: &str, out: &mut BTreeSet<String>) {
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            let start = i + 2;
            let Some(end) = template[start..].find('}') else {
                break;
            };
            let content = &template[start..start + end];
            if !content.contains(":-") && valid_environment_name(content) {
                out.insert(content.to_owned());
            }
            i = start + end + 1;
        } else {
            i += 1;
        }
    }
}
