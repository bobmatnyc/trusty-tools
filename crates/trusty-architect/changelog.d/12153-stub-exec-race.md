Fixed
- Tests that write a stub executable and then run it write it through the crate's `exec_stub::write_executable`, so a sibling test's fork can no longer fail the run with "Text file busy" (ETXTBSY). Test-only; no runtime change (Refs [#12153](https://github.com/bobmatnyc/trusty-tools/issues/12153))
