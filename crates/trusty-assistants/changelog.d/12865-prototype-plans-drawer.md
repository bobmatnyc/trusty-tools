Added
- The chat prototype's drawer lists the selected assistant's scheduled plans (title, next run, cadence, zone, state) from the console's `GET /api/console/assistants/{id}/plans`, through a new `GET /api/plans` prototype route. A missing console route, a missing `ta` or a bad body shows "Scheduled plans unavailable" with the reason; mock mode never lists a plan (#12865).
