Fixed
- The `project_dir` isolation check behind `propose_handoff` and `ta approve` no longer reads `$HOME` itself. `ta approve` and the ask path read the user home once and pass it in; a home that is unknown or does not resolve still refuses the handoff. Tests that change `$HOME` no longer break the approval tests run in the same binary (#12453).
