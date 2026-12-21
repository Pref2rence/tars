# Catalog

Reusable static blueprints for subagents, on-demand skills, and user-invoked custom slash commands.

## Language

**Agent Preset** (unified **Agent Profile**):
A reusable static blueprint—built-in, user (`~/.tars/agents/*.md`), or trusted workspace (`.tars/agents/*.md`)—used for both primary entry agents (via `.tars/workspace.toml` `default_profile`) and child **Agent Unit**s (`spawn_agent`), decoupling role prompt, `system_prompt_mode`, tools, and MCP IDs from user-global **Model Profiles** (referencing them only by name via `model.profile`).
_Avoid_: Agent, subagent, agent definition, workspace model profile

**Model Profile**:
A user-global provider connection entry (`[profiles.<name>]` in `~/.tars/config.toml` + `0600` `credentials.toml`) owning `provider`, `model`, `endpoint`, credentials, and `model_limits`.
_Avoid_: Workspace profile, agent preset

**Skill**:
A discoverable, on-demand capability package loaded into context only when explicitly requested during **Work**.
_Avoid_: Plugin, macro

**Custom Slash Command**:
A user-authored Markdown prompt template discovered from user or trusted workspace directories and expanded with positional arguments before submission.
_Avoid_: Macro, alias
