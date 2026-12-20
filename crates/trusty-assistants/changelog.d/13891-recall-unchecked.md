Fixed

- A memory recall now fails with "memory could not be checked" when no hit could be matched to the assistant's own memory, because trusty-memory sent no `palace_id` or searched another palace than the approved one. Before, it returned an empty page that said "a narrower query may find others", so the assistant could report that nothing was saved. Recalls that return hits, or find none, are unchanged (Refs #13891).
