Added
- `POST /api/console/assistants/{id}/ask` answers carry `owner: true|false`: whether the ask ran as the owner's, with its write tools (#13193). The field is additive; the owner decision is unchanged.
