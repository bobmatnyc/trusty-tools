Fixed

- In micro mode a failed model call that may have been charged, retried or not, now makes the tokens and cost read as unknown in the meter, the final `usage:` line, `tcode run-task --json` and the stored transcript. The totals used to leave it out and read as known. `session.get_transcript` gives the number of such calls as `uncertain_calls`; they are not turns. Every failure counts, a refused connection included, unless it happened before anything was sent, such as a missing credential. A micro run that sent nothing now reports zero instead of unknown. The other modes are unchanged. (#13793)
- Known limit: on Bedrock the AWS SDK repeats some failed attempts by itself. `tcode` does not see those attempts, so a run can still show known totals after one. (#13793)
