Added
- `dashboard::serve::annotate`: the items list's movement, message and stale annotations behind injected step-progress and messages readers. A list with no open task reads neither; a tasks list reads step progress for its open tasks only; one messages scan serves every call in a 30 s bucket. A reader error is returned, not served as an unannotated list (#12717).
