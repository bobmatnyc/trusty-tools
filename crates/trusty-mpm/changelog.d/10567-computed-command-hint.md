Fixed
- The PM guard's refusal of a `sh -c`, `bash -c` or `eval` string whose command word is computed (for example `$S/gate-log`) now names that word and the rewrite: write the path literally in the string, or put the command in a script file and run that file. It no longer tells the agent to stop and report to the Architect. The command is still refused (#10567).
