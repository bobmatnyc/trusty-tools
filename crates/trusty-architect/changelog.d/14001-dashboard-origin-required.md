Security
- Every write route on the Architect dashboard now refuses a request with no `Origin` header (403 `same-origin Origin required`), as well as one from another origin (403 `cross-origin write refused`). The media archive, the attachment upload, the updates check, `POST /api/batch` and the store's `POST`, `PUT`, `PATCH` and `DELETE` accepted a request that sent no `Origin`; the Python server still checks `Origin` only when it is sent (#14001).
- `POST /api/projects/<verb>` runs the write guard before it reads the request body (#14001).
