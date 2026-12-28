# Start a cloud session from a session template

- **Date:** 2026-12-24
- **State:** decided by the owner for the form (2026-12-25); the first part is built, not merged; the rest is proposed
- **Follow-up:** [#14197](https://github.com/bobmatnyc/trusty-tools/issues/14197)

## Decision

Requested by the owner: a cloud session starts from a session template, generic or customised. Customisation happens locally, before the session is commissioned.

Decided by the owner on 2026-12-25: a template is a folder on the user's Mac with one settings file and an optional
instructions file.

Built in the first part ([usage and limits](../../../scripts/trusty-cloud/README.md#session-templates)): `template.toml` and
`CLAUDE.md`, `start --template <folder>`, the generic template, the refusals, the copy and hashes in the run directory, and the
delivery of `CLAUDE.md` to the node's `$HOME/.claude/`. The budget is a hard cap: a run is refused before it starts when the
signer allows more. A folder with `agents/` is refused, not ignored. The instructions reach the PM only. A pattern check does
not prove that no secret is there. Tested with a fake `tcode` and a fake node only: what reaches a model's prompt has an opt-in
test that needs a built `tcode` and has not been run.

The proposal, of which the rest is not decided:

- A template is a local directory with `template.toml` and, optionally, `CLAUDE.md` and `agents/`.
- The generic template ships in `scripts/trusty-cloud/templates/default/`. The user takes it as it is, or copies it to `~/.config/trusty-cloud/templates/<name>/` and edits the copy.
- `template.toml` holds existing `start` options: model (`--model-id`), deadline, budget and image. The turn limit option is `--pm-max-turns` ([#14192](https://github.com/bobmatnyc/trusty-tools/issues/14192)). Repository, commit, task and test stay per-run arguments. Command-line flags override the template.
- `start --template <dir>` resolves the template locally and copies its optional files into the node's `$HOME/.claude/`. For `agents/` the driver would point `CLAUDE_CONFIG_DIR` there; `CLAUDE.md` does not need it.
- The run record pins the repository, commit and base tree; the harness commit and image digest; the content tag and hash; the template hash and file copies; model and region per role; turns, deadline, budget, task, test command, test image digest and driver commit. This reproduces the inputs, not the model's output.
- Only files in the template directory are copied. Secret-shaped content and home-directory paths are refused. Credential files, `.env` files, provider keys, keychain items, memory stores, `CLAUDE.local.md`, MCP definitions that carry env or headers, and the user's own `CLAUDE.md` and settings never go to the node.

Limits of the proposal: a repository agent beats a template agent of the same name; the template does not copy skills, although `tcode` reads a user-level skills tier (also from `CLAUDE_CONFIG_DIR`); and the copied files do not reach the micro coder.

## Reason

A local session takes its setup from layered files: project and host config, instruction files, agents and skills. No single object holds it, and a new node has an empty home. Tracked files already travel with the checkout and are reused, as is the agent content built into the image.

| New part | Why nothing simpler works |
|---|---|
| Template file and loader | Flags alone cannot be saved, edited or hashed as one object. |
| Copy into the node's home | The home is empty. Files placed in the work tree enter the patch, or make the patched tree differ from the tested tree. |
| Resolved record in the run directory | A later template edit would change what the run appears to have used. |

## Alternatives

- Commit the files to the target repository. It needs no code and suits project rules. It gives no generic template, and each personal change needs a commit.
- Reuse the trusty-mpm harness manifest. `tcode` reads no manifest, so the driver needs a deploy and translation step.
- Build one image per template. Every edit needs a rebuild and a new tag.

## Open questions

| Question | Proposed answer |
|---|---|
| Must template instructions reach the micro coder? | Yes, for `CLAUDE.md`: the coder does the editing, so a customisation it never sees has little effect. It needs a small `tcode` change: the delegated coder is told to read the user-level `CLAUDE.md` when that file exists. Not built. Until then the run record says which agents received the files, and the template is documented as steering the PM only. |
| Are templates personal only, or can a team commit one to a repository? | Personal only at first. A team can already commit project rules and agents. |

## Replaces

Nothing. Without `--template`, `start` works as before.
