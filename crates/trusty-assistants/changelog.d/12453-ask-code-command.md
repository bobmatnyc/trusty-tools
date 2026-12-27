Added
- Every assistant answers `/code <task>` and `/code-status <key>` from the owner's verified channel without a model call: `/code` records a Trusty Code proposal for the owner to approve with `ta approve`, and `/code-status` only reads its state. Any other origin is refused (#12453).
- A tm or tc proposal is refused, with the reason in the reply, when the assistant's `project_dir` is not an existing directory, is the home directory or a parent of it, or is also another assistant's `project_dir` (#12453).
