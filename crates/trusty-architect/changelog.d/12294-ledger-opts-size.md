Fixed
- A new D or A item written by `datg` or `ilio apply` stores each option as `{l}` or `{l, rec: true}`, as the Architect's Python at 06fd9c9f8e does: no `desc` and no `rec: false`, so the ledger stays smaller. The planned `ilio` op still carries every `desc` for the dashboard item. Options already in a ledger keep their `desc` and `rec: false`, and a missing `rec` reads as false (#12294).
