# Trusty Assistants window scope

The native Mac and iPhone clients and the Tauri client share these product boundaries. Each launch opens Chat after the signed session is unlocked. Configuration, Canvas and Account settings take over the current window. Returning from Canvas restores the Media selection and filters.

| Window | Responsibilities | Service contract and current limits |
| --- | --- | --- |
| Chat | Select an assistant and thread, read and send messages, attach files, and inspect a reply or its delegation. | The signed assistant directory and per-assistant thread, turn, file and stream APIs own conversation state. A thread belongs to its assistant. |
| Configuration → Assistants | Instructions with review before save, Channels, Connectors, local Mac Hooks, Skills and a Memory browser. | The directory identifies assistants. The proposed console operations below need service support. |
| Configuration → Projects | File roots, assistant associations and skills from the project tree. | Only owner-created projects appear here. A thread in a project shows activity only. Separate revision-checked operations are needed to change access. |
| Configuration → Threads | Group by project or sort by date within an assistant. | The signed thread directory supplies membership, names, hierarchy and dates. |
| Configuration → Media | Group conversation files by project, sort by date, preview, attach to a draft or share. | Signed history and workspace reads support drafts. Folder listings can opt into dates. The viewer copy and registered channel delivery need service support. |
| Canvas | Open a workspace Markdown document from Media, read and edit sections and YAML frontmatter, and retain edits during conflict resolution. | The document service resolves root and relative path, returns blocks and revisions, and checks revisions on save or append. A signed session may edit only documents the service authorizes. |
| Account settings | Show the TA user profile and sign-ins. On Mac, manage paired iPhones. | The signed assistant directory reports connection information. The signed local Mac pairing API owns device administration. Profile edits, provider sign-in management and key operations require TA service contracts. Trusty Secrets owns the values. |

## Client and service responsibilities

The service authorizes reads and writes, scopes records to the caller, and returns durable state and metadata. A missing field means unknown. A missing write contract leaves that action unavailable. A project registry entry alone does not grant access to its filesystem. Workspaces use the same rules on Mac, iPhone and Tauri.

The client owns navigation, sorting and filtering returned data, accessibility, biometric unlock, microphone capture, previews and encrypted local drafts. Cached TA responses can paint the window immediately and refresh from the signed service. Local account lookups, vault commands and filesystem timestamps cannot supply TA records.

## Native client contracts awaiting service support

The Mac gateway forwards the account and project routes and two memory reads (#14672): GET `{instance}/memory` and GET `{instance}/memory/{drawer_id}`, the console's `ta settings memory list` and `get`. Settings > Assistants lists every assistant in the signed directory. Memory shows the selected assistant's drawers read-only, with distinct loading, empty, error and list states. Instructions, Channels, Connectors and Skills say they are unavailable because the service does not provide them yet. Hooks says the app does not read them yet. The gateway denies those paths, every other memory method and path, and media sharing, including for the signed owner. The iPhone shows Memory as unavailable, because the phone gateway does not forward it. The Media pane still supports attaching a file to an unsent draft. Project skills and account sign-ins use their own supported routes. The proposed API helpers below are fixture contracts only. Restore the editors from 2bc00b3c86 alongside each reviewed server route and verify the signed flow before enabling it.

The local Mac gateway restricts console requests to owner administration sessions. A paired phone can only read usage, the profile and an assistant's sign-ins, through the [exact routes in the iPhone README](iPhone/README.md#mac-service). Profile, sign-in and project changes stay on the Mac. Hooks stay on the local Mac. The Hooks pane says it has not read any hooks until a local provider is available. No Hooks request goes to the console. PATCH to assistant-skills carries only an existing ID, enable or disable action and revision. The service must reject unknown IDs and stale revisions. The following are client proposals tested with fixtures. The console currently lacks these handlers.

- Under `/api/console/assistants/{instance}`, read `instructions`, POST a goal and current text to `instructions/suggest`, and PUT only the reviewed text with its original revision. A suggestion must leave saved instructions unchanged.
- GET `channels`, `connectors` or `assistant-skills` returns the instance, revision and entries with unique IDs. Memory has its own served shape, `{instance, palace, state, limit, drawers}`, scoped to the selected assistant’s palace (#14068). The connector list combines the global registry with effective access. PATCH `connectors` changes one grant by registered ID and revision. Enforce grants at tool invocation.
- GET `settings/projects` returns the owner list including hidden projects. POST with the stable ID reads one project. PATCH creates an empty project with its title. Subsequent PATCH requests include ID and revision for rename, hide, show, add-root, remove-root, link and unlink. Hiding leaves access unchanged. Only explicit assistant links confer access. Keep the per-assistant coding folder separate.

## Native project acceptance

1. Verify the signed installed app and service versions. Check profile and linked account reads for assistant, Izzie and CTO. Distinguish a missing profile from service failure.
2. Use an isolated service fixture with the same binaries. Confirm that discovery entries and unfiled threads never populate My projects. Create a project, reopen it and check that the ID persists and access starts empty.
3. Add an existing test folder. Confirm the canonical path, refusal of duplicate and broad roots, and no access until linking. Assign a fixture assistant. Verify the assigned assistant can read a test file and a second assistant cannot.
4. Rename and hide the project. Restart the fixture, show hidden projects, check the same ID, roots and assignments, then show it again. Try an outdated edit and check that it fails without replacing the current state.
5. Remove the assignment, confirm access ends, then remove the root and check that its files remain. Keep real account grants and files untouched.
- POST `{instance}/media/share` accepts an idempotent request ID and an authorized source reference. A viewer copy returns the destination thread and attachment for signed readback in Media. Channel delivery requires an enabled registered destination, current revision, explicit confirmation and matching sent receipt. Check both source and destination permissions on every share.

## References

- [TA release acceptance, DOC-94](https://github.com/bobmatnyc/trusty-tools/blob/main/docs/specs/DOC-94-assistants-release-acceptance.md) is the draft core acceptance spec. It covers stateful API chat, assistant isolation, delegation and project organization.
- [TA chat service contract](https://github.com/bobmatnyc/trusty-tools/blob/main/crates/trusty-assistants/prototype/chat/README.md) documents the prototype routes and their authorization and revision semantics. Verify the installed service version before enabling an operation.
- The four-window layout follows the owner’s workspace brief. Tauri parity and the missing shared-service contracts remain with the TA service owner.
