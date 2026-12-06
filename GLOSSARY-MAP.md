# Glossary Map

TARS is organized into six bounded contexts with strictly unidirectional dependencies.

## Contexts

- [Kernel](./crates/kernel/GLOSSARY.md): shared foundational identities, execution specifications, and tool contracts
- [Governance](./crates/domain/governance/GLOSSARY.md): permission evaluation, trust boundaries, approvals, and user clarifications
- [Catalog](./crates/domain/catalog/GLOSSARY.md): reusable agent blueprints, skills, and custom slash commands
- [Context](./crates/domain/context/GLOSSARY.md): conversation prelude, compaction history, system reminders, and media assets
- [Execution](./crates/domain/execution/GLOSSARY.md): single-agent turn execution, token usage, causal mailboxes, and background tasks
- [Application](./crates/application/app/GLOSSARY.md): multi-agent session aggregate, coordination, checkpoints, and material repair

## Relationships

- **Application → Execution, Context, Governance, Catalog**: orchestrates **Session** lifecycles, **Operation** admission, and **Turn** boundaries over pure domain rules
- **Execution → Catalog, Kernel**: runs **Work** inside a **Turn Engine** using **Agent Preset** constraints and shared **Conversation** identities
- **Context → Catalog, Governance, Kernel**: assembles **Session Prelude** and **Compaction History** using discovered **Skill** entries and active **Permission Mode**
- **Governance → Kernel**: evaluates **Permission Mode**, **Command Rule**, and **Managed Tool** classifications
- **Catalog → Kernel**: resolves **Agent Preset** model choices against **Model Profile** and **Session Definition** contracts
