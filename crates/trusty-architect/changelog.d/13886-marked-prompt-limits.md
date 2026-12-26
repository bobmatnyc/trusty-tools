Security
- Every prompt with a line that starts with the secondary-user marker now runs under tool limits. When no staged request matches it, every tool is denied, the session gets a `GUARDED TURN:` line, and another user's staged request stays staged. Before, such a turn ran with every tool (#13886).
- `secondary-guard prompt` blocks a marked prompt, and a prompt that takes the staged request, when the limits cannot be written, there is no users directory, or the hook input cannot be read. The limits are written before the staged request is used up (#13886).
- Only an owner prompt ends a secondary user's tool limits. A poll wake, a task notification, a peer session's message, a heartbeat, a relay of the Architect's, a slash command, the self-clear resume and the daily reconcile leave them in place (#13886).
- A prompt with the marker at the start of a later line gives no owner signal and acks no reminder, and two different markers in one prompt take no request (#13886).
