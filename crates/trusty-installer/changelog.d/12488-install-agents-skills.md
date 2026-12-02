Fixed
- `tctl install` now runs the just-placed `tm install` after `tm content update`, so a fresh install deploys tm's agents and skills and `tm doctor` no longer fails its agents, skills, skill_source and deployment rows. A failed deploy, or one skipped because the content step failed, exits non-zero and names `tm install`; the binaries stay installed. `--dry-run` lists the step (#12488).
