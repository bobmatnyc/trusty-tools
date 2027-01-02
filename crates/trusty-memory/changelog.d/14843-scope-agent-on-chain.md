Security

- The project-scope gate no longer gives External access to an unbound caller with Claude Code on its process chain. tm answers unbound for a session it lost on a restart or failed to register, and an agent that ran an allowlisted executable then had full access to every palace. Such a caller is now Unknown and is denied in enforce mode, as is a chain whose agent check cannot be read. A caller started detached, with launchd as the allowlisted executable's parent, is still External; that gap is recorded in `known_gap_detached_caller_is_external` (Refs #14699, #14843).
