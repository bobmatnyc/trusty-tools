---
name: architect-communication
description: Discover a running local Architect, read fleet status, send a coordination question or blocker, and retrieve its reply.
---

Call architect_discover, then architect_status. Keep the selected instance ID on every follow-up, including reply polling. If several are available, use the one the user identified or ask which to address. If none is available, report the discovery notes.

Send only when the task calls for communication. Identify the actual client with a stable sender name (Codex uses Codex) and in the message text. Put the project and purpose first, provide concise evidence, and keep secrets and personal data out. Use fyi for information, question for an answer, blocker when progress is blocked, and done for completed assigned work. The last three kinds wake the Architect. Reserve urgent for production breakage or data loss.

Retain both the instance ID and returned message ID. A queue receipt confirms delivery to the inbox. Poll architect_get_reply on the same instance with wait_seconds up to 120, up to three times, then check later. Never resend simply because a reply is pending. If delivery is uncertain, report that uncertainty. The Architect speaks for itself. Only the owner can make an owner ruling.
