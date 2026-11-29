Fixed
- The console's Projects page hides a project that `tm projects decommission` marked in the registry (`decommissioned_at`) and lists it under Archived as decommissioned, also when `local/project-lifecycle.json` is absent; lifecycle-file archived and decommissioned rows behave as before ([#10350](https://github.com/bobmatnyc/trusty-tools/issues/10350))
