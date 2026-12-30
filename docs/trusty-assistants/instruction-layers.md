# Assistant instruction layers

The system prompt of every `ta` ask turn joins text from the package with text
from the assistant's own home. This page says which is which.

| Layer | Where | Holds | Who edits it |
|---|---|---|---|
| Shared rules (generic) | [`instruction-following.md`](../../crates/trusty-assistants/assets/instruction-following.md) | How any assistant follows a request | Maintainers, by pull request |
| Role default (generic) | [`personal.md`](../../crates/trusty-assistants/src/assistants/templates/personal.md), [`cto.md`](../../crates/trusty-assistants/src/assistants/templates/cto.md) | The starting text for one role | Maintainers, by pull request |
| Local instructions (private) | `instructions.md` in the assistant's home | Names, style, goals, the owner's own limits | The owner |
| Local settings (private) | `config.toml` in the assistant's home | Accounts, grants, model | The owner |

- **Shared rules** are compiled into `ta`. An upgrade reaches every home with no
  local write. The model reads them first, once, and the local instructions
  follow under "Local assistant instructions". Raise the version in the file's
  first line with every change to its text.
- **A role default** is copied into a home once, when the home has no
  `instructions.md`. From then on the copy is the owner's. A later change to the
  template does not reach it.
- **Generic files** hold no person's name, account, calendar or home path.

## Which wins

1. The runtime decides which tools, accounts and writes a turn has. No prompt
   text adds one.
2. Between the shared rules and the local instructions, the stricter limit wins.
   A local "ask before sending" holds; a local "send without asking" opens
   nothing the runtime keeps closed.
3. Where no limit is involved, such as tone or format, the local instructions
   decide.

The prompt asks the model to follow these rules. Only the runtime enforces a
limit.
