# Execution

Single-agent turn execution, token accounting, causal inter-agent messaging, and finite background task tracking.

## Language

**Turn Engine**:
The execution driver for a single **Agent Unit**'s **Conversation** context, admitting **Work** and supervising model rounds without owning session-wide policies.
_Avoid_: Session, runner

**Work**:
One accepted execution unit on a **Turn Engine**, spanning one or more model rounds and tool batches until completion, cancellation, or interruption.
_Avoid_: Turn, job, operation

**Agent Mailbox**:
The causal, persisted inbox delivering completion and message notifications between **Agent Unit** instances with coalescing and wakeup control.
_Avoid_: Queue, event bus

**Background Task**:
A tracked finite asynchronous operation whose completion blocks headless **Session** convergence and triggers reactive wakeups.
_Avoid_: Job, worker thread
