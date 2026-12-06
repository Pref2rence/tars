# Governance

Permission evaluation, trust authorization, command rules, user approvals, and structured clarifications.

## Language

**Folder Trust**:
A path-bound authorization confirming that a user trusts opening a workspace directory, independent of any configuration file content.
_Avoid_: Trust, workspace trust

**Workspace Artifact Trust**:
A content-hash authorization confirming that a user trusts specific workspace-local rule, agent preset, or extension definitions.
_Avoid_: Trust, folder trust

**Command Rule**:
A user-, workspace-, or session-scoped prefix rule that unconditionally allows or denies a shell command before interactive confirmation.
_Avoid_: Whitelist, allowlist

**Approval**:
An explicit interactive confirmation decision granted or denied by the user for a single **Managed Tool** invocation.
_Avoid_: Grant, authorization

**Clarification**:
A structured multiple-choice or free-text question routed to the user when an agent requires input to proceed.
_Avoid_: Prompt, dialog
