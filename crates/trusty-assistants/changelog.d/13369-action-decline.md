Added
- `ta decline <instance> <pa-id>`, and the owner's chat reply `decline <pa-id>` or `cancel <pa-id>`, decline a pending write action. The decline is stored in `pending_actions.jsonl`, survives a restart, makes a later `ta approve` of the id refuse, and is a no-op when repeated; an approved action cannot be declined (#13369).
