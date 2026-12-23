Added

- Every `memory_recall` and `memory_recall_deep` hit now carries `palace_id`, the palace that holds the drawer: the searched palace for its own hits, and the rulings palace for a ruling folded in from `TRUSTY_MEMORY_RULINGS_PALACES`. The field is on every row, superseded rows and `max_bytes`-truncated responses included, and uses the same name as `memory_recall_all` rows. A hit whose source palace cannot be established is left out of the response and logged, never labelled with the searched palace (Refs #13536).
