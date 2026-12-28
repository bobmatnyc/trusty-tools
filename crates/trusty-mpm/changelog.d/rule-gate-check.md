Added

- `tm rules check --project <slug> --policy <dir> --candidate <commit> [--artifact <file>] --results-only` compares a candidate commit with a signed baseline and signed examples. It exits 0 and writes `admission.json` on a pass, 1 on a refusal and 2 when the check could not run. It uses no model, no daemon and no network. It is not a sandbox and gives no protection against an agent of the same user. See `docs/reference/rule-gate.md`.
