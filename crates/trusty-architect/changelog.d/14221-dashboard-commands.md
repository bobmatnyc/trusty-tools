Fixed

- `trusty-architect-dashboard-db create items D` accepts a `brief_pending` decision whose detail is under 120 characters, as `dashboard-db.py` does (#14221)
- The dashboard tally, footer and summary count an `interactive` decision as answered, not as still to decide; other interactive items stay open (#14221)
- `trusty-architect-dashboard-db` exits 1 and writes nothing when a sub-question `key`, or a `specs` `url` beside a title with a web address, is a list or an object; sub-question keys of different number types compare by exact value (#14221)
