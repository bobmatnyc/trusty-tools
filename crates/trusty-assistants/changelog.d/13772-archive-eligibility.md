Fixed

- An archive or label call through the ask path's approved-write wrapper now
  passes one archive-eligibility rule before the owner-approval step
  ([#13772](https://github.com/bobmatnyc/trusty-tools/issues/13772)). A
  message is eligible only when it asks for no action, carries no important
  information, was read in full, and has evidence beyond a model or keyword
  guess. The rule reads only facts code built from the message; facts the
  model writes into the call are ignored. No code builds those facts yet, so
  every such call answers `review` for now. A message that fails is neither
  run nor proposed; the call answers `keep` or `review` with a short reason
  for the owner. The Gmail label tool is now a gated write on the ask path.
  Not covered: the older agent runtime's direct `modify_gmail_messages` path,
  granted by the `gmail-labels-apply` skill
  (`src/skills/manifest/builtin/gworkspace.rs`), has no approval step and is
  not gated by this change.
