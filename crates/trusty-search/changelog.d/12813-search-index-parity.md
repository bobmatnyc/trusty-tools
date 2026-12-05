Fixed
- `search.project.ensure` falls back to `trusty_common::collision_fallback_index_id` (the checkout path digest) when the root's basename id names another tree, the same id trusty-code mints, so a root's index id no longer depends on whether tm or trusty-code registered it first (#12813). It used the registry-derived id, which trusty-code cannot compute.
