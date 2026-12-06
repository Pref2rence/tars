# Kernel

Shared foundational vocabulary and immutable contracts consumed across every TARS bounded context.

## Language

**Conversation**:
A uniquely identified, persistent dialogue stream whose materials evolve over **Work** runs.
_Avoid_: Thread, chat

**Session Definition**:
The immutable baseline specification captured when a **Session** is created, fixing its model, workspace root, tools, limits, and initial **Permission Mode**.
_Avoid_: Config, session settings

**Model Profile**:
A named, credential-free model configuration preset combining provider protocol, endpoint, credential reference, and per-model limits.
_Avoid_: Profile, provider preset

**Workspace Path**:
A validated, normalized relative path inside a workspace root that rejects traversal and version-control metadata directories.
_Avoid_: File path, relative string

**Permission Mode**:
The execution policy governing whether a **Managed Tool** call runs directly, requests **Approval**, or is refused.
_Avoid_: Access mode, sandbox mode

**Managed Tool**:
A model-callable capability whose classification, single-pass preflight preparation, approval preview, and execution follow one uniform lifecycle.
_Avoid_: Tool handler, plugin tool
