# Desktop delegated conversations

A real delegation opens its child conversation in the resizable right sidebar,
alongside the main conversation. There is no manual child creation. Use **+** to open Files, Git changes,
Blackboard, the event tree, or an already-delegated child. A file selected in
Files opens its own named tab. Each real child has a separate tab; closing a
tab does not cancel the task or discard its in-memory draft. The center
timeline and composer stay available, and the open tabs are scoped to the
parent conversation for this Desktop session. For an eligible local native delegation
that is still running, the child page sends directly to its loop through the
Desktop's existing local host. It cannot route messages by a role name, to the
parent, or to a replacement session.

The UI distinguishes these delivery states:

- **Queued:** the local child accepted the message into its steering queue.
- **Received:** the child event log confirms that its loop consumed the message.
- **Unconfirmed:** the run ended or disconnected without a matching receipt.
  The Desktop never automatically resends it.

On a child receipt or terminal state, the Desktop saves up to 128 recent
entries in the local workspace database, separate from the parent transcript.
Reopening the app does not restore any write capability, pending command, or
unsent child draft. Archived parent data is preserved; permanently deleting
the parent or its project deletes the underlying child views.

The native delegation owns a temporary in-memory runtime, so completed
delegations and restored records are read-only. A genuine post-completion
conversation would require a resumable runtime owner for the original child,
not starting a new session with the old label. Older delegation logs and
backends without an addressable channel are also read-only.
