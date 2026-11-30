Fixed
- An index whose warm-boot volume probe stalled is now parked in the cold store instead of dropped, so it loads on the first request after its volume answers, with no daemon restart. A request while the volume still stalls answers a retryable `503 index_loading`; the lazy load re-probes the root on one bounded probe thread per root and never marks the entry failed for the stall (#12365).
- `/health` `warmboot_summary.indexes_skipped_tcc` is now the live count of probe-skipped indexes still parked, and `warm_boot_degraded` clears once none remain and nothing else is degraded (#12365).
