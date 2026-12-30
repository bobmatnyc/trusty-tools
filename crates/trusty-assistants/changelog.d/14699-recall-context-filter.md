Fixed
- A bound memory recall held to the own palace now also drops the `context` rows that another palace returned, or that name no palace, as it drops such hits. The memory daemon returns each searched palace's identity and essential rows in `context`, apart from `results` (refs [#14699](https://github.com/bobmatnyc/trusty-tools/issues/14699))
