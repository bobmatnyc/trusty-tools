Added
- `GET /api/architect/events` streams the Architect dashboard's store changes as SSE instead of answering 404, behind the same listener guards as its neighbours: `retry: 3000`, `: open`, one `data:` frame per change and `: hb` after 15 s of silence. A client that leaves releases its subscription, and a graceful shutdown ends the open streams first (#13508).
