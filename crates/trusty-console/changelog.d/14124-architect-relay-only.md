Fixed
- `POST /api/console/assistants/architect/ask` answers 409 with kind `relay_only` and never dials the assistant's socket; `architect` is reached only through the Architect relay (#14124).
