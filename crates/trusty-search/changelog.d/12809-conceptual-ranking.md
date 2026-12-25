Changed

- Conceptual queries now weigh meaning 0.7 and words 0.3 instead of 0.8 and 0.2, in every mode, so a file that both lanes find can rank above one that is only similar in meaning ([#12809](https://github.com/bobmatnyc/trusty-tools/issues/12809))
- A conceptual query at the default mode or `mode: "all"` now halves the score of dated test reports before the page is cut. A test report is a prose file with a `YYYY-MM-DD` date in its name, inside a folder named in the new `[search].test_report_dirs` setting of `~/.trusty-search/config.toml` (default `regression-testing`, `test-reports`, `test-results`; `[]` switches the rule off). An invalid list stops the daemon from starting. No reindex is needed ([#12809](https://github.com/bobmatnyc/trusty-tools/issues/12809))
