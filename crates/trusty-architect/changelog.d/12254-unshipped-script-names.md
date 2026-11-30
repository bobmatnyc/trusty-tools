Fixed
- The store's per-document-files error no longer tells the reader to run `scripts/dashboard-migrate.py`, which the Architect seed does not ship; it now ends "migrate it first", matching the seeded `dashboard_store.py` ([#12254](https://github.com/bobmatnyc/trusty-tools/issues/12254))
