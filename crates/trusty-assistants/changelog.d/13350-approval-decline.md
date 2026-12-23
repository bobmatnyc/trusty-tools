Added
- `ta decline <instance> <key>`, and the owner's chat reply `decline <key>` or `cancel <key>`, decline a proposed handoff. The decline is stored in the approvals ledger, survives a restart, makes a later `ta approve` of the key refuse, and is a no-op when repeated (#13350).
