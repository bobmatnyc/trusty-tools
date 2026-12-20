Fixed
- On the ask path, `memory_list`, `kg_query` and `kg_list_subjects` are sent the palace id the sharing check approved, not the palace name, and are refused when that id has no palace yet and an alias now redirects it, so an alias created or re-pointed during a turn no longer reaches another palace. A call naming another palace is still refused (#13892).
