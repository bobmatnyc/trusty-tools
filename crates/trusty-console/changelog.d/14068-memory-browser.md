Added

- The Trusty Assistants page has a Memory view that lists an assistant's saved memory and opens one entry, read only. `GET /api/console/assistants/{id}/memory` and `…/memory/{drawer_id}` serve it under the owner rule of the configuration reads, and an empty memory, a cut list, a missing palace, an unavailable memory service and a timeout each have their own answer ([#14068](https://github.com/bobmatnyc/trusty-tools/issues/14068)).
