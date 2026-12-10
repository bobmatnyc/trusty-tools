# Trusty Assistants window scope

The native Mac and iPhone clients and the Tauri client share these product boundaries. Each launch opens Chat after the signed session is unlocked. Assets, Canvas and Settings take over the current window. Returning from Canvas restores the Media selection and filters.

| Window | Responsibilities | Service contract and current limits |
| --- | --- | --- |
| Chat | Select an assistant and thread, read and send messages, attach files, and inspect a reply or its delegation. | The signed assistant directory and per-assistant thread, turn, file and stream APIs own conversation state. A thread belongs to its assistant. |
| Assets | Browse Assistants, Projects, Threads and Media. Threads may be flat or hierarchical. Show project roots and open the threads for a project. Filter thread media by project, thread and type. | The thread directory supplies the project registry and thread hierarchy. Thread histories supply attachments, outputs and share times. Document roots and listings come from the document service. File creation and modification sorts require those timestamps from the service. Project configuration needs scoped operations for root, search indexes and project-specific skills. |
| Canvas | Open a workspace Markdown document from Media, read and edit sections and YAML frontmatter, and retain edits during conflict resolution. | The document service resolves root and relative path, returns blocks and revisions, and checks revisions on save or append. A signed session may edit only documents the service authorizes. |
| Settings | Show the TA user profile, sign-ins and project-scoped keys. On Mac, manage paired iPhones. | The signed assistant directory reports connection information. The signed local Mac pairing API owns device administration. Profile edits, provider sign-in management and key operations require TA service contracts. Trusty Secrets owns the values. |

## Client and service responsibilities

The service authorizes reads and writes, scopes records to the caller, and returns durable state and metadata. A missing field means unknown. A missing write contract leaves that action unavailable. A project registry entry alone does not grant access to its filesystem. Workspaces use the same rules on Mac, iPhone and Tauri.

The client owns navigation, sorting and filtering returned data, accessibility, biometric unlock, microphone capture, previews and encrypted local drafts. Cached TA responses can paint the window immediately and refresh from the signed service. Local account lookups, vault commands and filesystem timestamps cannot supply TA records.

## References

- [TA release acceptance, DOC-94](https://github.com/bobmatnyc/trusty-tools/blob/main/docs/specs/DOC-94-assistants-release-acceptance.md) is the draft core acceptance spec. It covers stateful API chat, assistant isolation, delegation and project organization.
- [TA chat service contract](https://github.com/bobmatnyc/trusty-tools/blob/main/crates/trusty-assistants/prototype/chat/README.md) documents the prototype routes and their authorization and revision semantics. Verify the installed service version before enabling an operation.
- The four-window layout follows the owner’s workspace brief. Tauri parity and the missing shared-service contracts remain with the TA service owner.
