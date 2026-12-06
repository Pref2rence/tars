# Catalog

Reusable static blueprints for subagents, on-demand skills, and user-invoked custom slash commands.

## Language

**Agent Preset**:
A reusable static blueprint—either built-in or discovered from workspace manifests—that constrains a child **Agent Unit**'s prompt, tools, and **Model Profile** choice.
_Avoid_: Agent, subagent, agent definition

**Skill**:
A discoverable, on-demand capability package loaded into context only when explicitly requested during **Work**.
_Avoid_: Plugin, macro

**Custom Slash Command**:
A user-authored Markdown prompt template discovered from user or trusted workspace directories and expanded with positional arguments before submission.
_Avoid_: Macro, alias
