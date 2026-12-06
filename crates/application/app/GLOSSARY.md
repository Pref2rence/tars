# Application

Multi-agent **Session** aggregate root, coordination, turn checkpoints, and interrupted material repair.

## Language

**Session**:
The persistent multi-agent aggregate root created and reopened by users, coordinating one root **Agent Unit** and any spawned child **Agent Unit** instances.
_Avoid_: TurnEngine, conversation

**Agent Unit**:
A single runtime participant inside a **Session**—either the root participant or a spawned child—pairing its **Turn Engine** with its assembled resources.
_Avoid_: Agent, preset, worker

**Turn**:
One interactive user submission boundary within a **Session**, delimiting **Turn Checkpoint** snapshots and rewind points.
_Avoid_: Work, round, operation

**Operation**:
An idempotently persisted cross-agent coordination command (spawning or messaging a child **Agent Unit**) managed by the session coordinator.
_Avoid_: Work, task

**Prompt History**:
The cross-session chronological log of user-submitted composer inputs used for interactive recall and reverse search.
_Avoid_: History, compaction history

**Turn Checkpoint**:
A pre-write snapshot of workspace files and conversation offset captured per **Turn** to support diff inspection and rollback.
_Avoid_: Snapshot, backup

**Material Repair**:
Inspection and recovery of an interrupted **Conversation** containing unpaired tool calls or orphaned reasoning items before new **Work** is admitted.
_Avoid_: Recovery, rollback
