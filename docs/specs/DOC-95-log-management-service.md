# DOC-95 — Log management service

**Status:** Draft
**Subsystem:** trusty-common (`log_retention` module); trusty-mpm (`tm logs sweep`, `tm logs status`, `tm doctor` row, launchd job `com.trusty.logs.sweep`); every trusty producer that writes a log file under `~/`
**Owner:** owner
**Last-updated:** 2026-12-04
**Spec ID:** `SPEC-LOGSVC-01~draft` … `SPEC-LOGSVC-13~draft` (DOC-95)
**Builds on:** [DOC-38](./spec-linked-documentation.md#SPEC-SLD-01~draft) (spec grammar).
**Cross-ref:** [DOC-33](./tm-meta-harness-logging.md) (its Design 4 proposed a 30-day prune inside the tm daemon; no code implements it, and this spec governs log retention for tm daily files instead).

"MUST" and "MUST NOT" mark testable requirements. The retention numbers are parameters. Their defaults await the owner's approval. They are collected in section 5 and nowhere else. Every other section refers to them by name, so a change to a default touches one place. Everything outside section 5 is decided.

## 1. Purpose {#SPEC-LOGSVC-01~draft}

**ID:** SPEC-LOGSVC-01~draft

Trusty processes write log files that nothing prunes. On the reference host they hold about 5.6 GB. The largest single set is the tm daemon's daily files, 4.45 GB in 181 files. Several launchd-held files grow with no bound, and one job restarts about every 10 seconds and writes an error each time.

Trusty has one log management service. This spec defines it:

- one owner process, an hourly launchd job `com.trusty.logs.sweep` that runs `tm logs sweep`;
- one shared retention module, `log_retention` in trusty-common, with a pure `plan()` and an `apply()` that supports dry-run.

## 2. Scope {#SPEC-LOGSVC-02~draft}

**ID:** SPEC-LOGSVC-02~draft

In scope:

- Age, size, file-count and total-size retention for log files that trusty producers write under `~/`.
- Rolled and dated files (deleted when over budget) and launchd-held live files (copied and truncated in place).
- A status file, a history file and a `tm doctor` row for the service.

Out of scope:

- **The console restart loop.** `com.trusty.console` restarts about every 10 seconds. Another session owns that bug. This service only bounds the size of the console's log files.
- Log upload and shipping (`trusty_common::log_drain`). The sweeper deletes locally and uploads nothing.
- Non-log files: JSON state, `audit.jsonl`, `errors.jsonl` and any file not named by a registry entry.
- Search's `stderr.log`, which a user newsyslog job rotates (section 8).
- Hosts without macOS launchd. The module is portable; the job is macOS-only first (section 13).

## 3. Hard requirements {#SPEC-LOGSVC-03~draft}

**ID:** SPEC-LOGSVC-03~draft

These hold for every phase and every host. They are decided, and none depends on the pending retention defaults.

| ID | Requirement |
|---|---|
| LR1 | The first live run of `tm logs sweep` on any host MUST be a dry run. `--apply` MUST be refused (the run downgrades to a dry run and says so) until `status.json` records a completed dry run on that host. |
| LR2 | No delete phase runs on the reference host before the Architect's go. A delete phase is any phase that removes, truncates or replaces a log file there. Dry runs on the reference host are allowed. |
| LR3 | The sweeper MUST NEVER restart, stop, kill or signal any job or process. It MUST NOT call `launchctl kickstart`, `launchctl kill`, `launchctl stop`, `launchctl bootout`, `kill`, `pkill` or `killall`, and MUST NOT send a signal through libc. There is no exception, including for the console loop. |
| LR4 | `tm logs sweep` is dry-run by default. A delete needs `--apply` and `logs.enabled: true` in config (default `false`). |
| LR5 | The sweeper MUST skip a file whenever it cannot prove the action is safe (section 10). |
| LR6 | The sweeper MUST only touch paths named by the registry or by `logs.targets`, only under `$HOME`, and only files that match the log-name filter (section 9). A target root that is `$HOME` or an ancestor of `$HOME` is rejected. |
| LR7 | Search's `stderr.log` stays with its newsyslog job. The sweeper skips it. |
| LR8 | A file whose name does not match the log-name filter (section 9) is a non-log file. The sweeper never touches it, even inside a registered root. |
| LR9 | A file held open is never deleted. It is copied and truncated (section 8) or skipped. |
| LR10 | Copytruncate accepts a loss window of a few milliseconds: lines written between the final length check and the truncate (section 8). |
| LR11 | The two pure-noise files, the console loop's and the mpm `MallocStackLogging` file, keep only their last `keep_tail_bytes`, with no archive. Every other launchd-held file keeps `held_archive_generations` gzip generations (section 5). |
| LR12 | The zero-byte `tcode-fake-mcp-*` test leftovers in `~/.trusty-agents/logs` are deleted, as closed empty files. The mtime check and the held check (section 9) still apply to each one. |
| LR13 | The first deleting run on the reference host waits for the owner's go on the dry-run report's total, in addition to the Architect's go (LR2). |
| LR14 | `tm logs sweep` is the owner process, run by the hourly launchd job `com.trusty.logs.sweep`. The job is macOS-only first. |
| LR15 | `tm doctor` carries a crash-loop growth row. It never pages. |

The only `launchctl` use in this feature is `tm doctor --fix` registering the sweeper's own job (`bootstrap` of `com.trusty.logs.sweep`). `tm logs sweep` itself spawns no `launchctl`.

## 4. Inventory {#SPEC-LOGSVC-04~draft}

**ID:** SPEC-LOGSVC-04~draft

Sizes come from a read-only survey on 2026-12-04 (`du -sk`, `ls`, `stat`). The host total is about 5.6 GB.

| Producer | Path | Writer | Size now | Cap today | Class |
|---|---|---|---|---|---|
| tm daemon (trusty-mpm) | `~/.trusty-mpm/logs/trusty-mpm.log.YYYY-MM-DD` | `tracing_appender::rolling::daily` (`tracing_setup.rs:297`) | 4.45 GB, 181 files; 165 files (4.23 GB) older than 14 days | none | Closed |
| tm supervisor | `~/.trusty-mpm/logs/supervisor.{err,out}.log` | launchd StandardErr/OutPath | 48 MB / 0 | none | Held |
| `com.trusty.mpm` | `~/Library/Logs/trusty-mpm/{stderr,stdout}.log` | launchd | 128 MB / 0 | none | Held |
| `com.trusty.console` | `~/Library/Logs/trusty-console/{stderr,stdout}.log` | launchd | 161 MB | none | Held |
| `com.trusty.browser` | `~/.trusty/browser/service.{stderr,stdout}.log` | launchd | 54 MB | none | Held |
| `com.trusty.memory` | `~/Library/Application Support/trusty-memory/logs/stderr.log`, `enriched-prompts.*.jsonl` | launchd; prompt-log writer | 54 MB; prompt logs about 1 MB | prompt log has a size cap and `retention_days`; `stderr.log` none | Held; Closed |
| `com.trusty.search` | `~/Library/Logs/trusty-search/stderr.log` | launchd plus a user newsyslog job (`log_rotation.rs`) | 3 MB (directory) | 1 MiB or daily; host config keeps 3650 | Managed by newsyslog |
| `com.trusty.events` | `~/.trusty-events/logs/*` | launchd | 3 KB | none | Held |
| trusty-events event log | `~/Library/Application Support/trusty-events/event_log/*.ndjson` | bus day-file writer (`log/config.rs`, `DEFAULT_RETAIN_DAYS=7`) | 373 MB; up to 84 MB per day | age only (7 days); no size cap | Closed |
| tcode (trusty-code) | `~/.trusty-code/logs/tcode.log.YYYY-MM-DD` | `tracing-appender` daily (`logging/mod.rs:162`) | 27 files, 12 MB | none | Closed |
| MCP plugin stderr (trusty-common `stdio_mcp_client`) | `~/.trusty-agents/logs/<slug>-stderr.log` | parent opens the file in append mode (`stdio_mcp_client/mod.rs:132-134`) | 212 MB: `trusty-analyze-stderr.log` 129 MB, `trusty-review-stderr.log` 66 MB; 1,187 zero-byte `tcode-fake-mcp-*` test leftovers | none | Held; leftovers Closed |
| trusty-analyze | `~/.trusty-analyze/logs/stderr.log` | plain file, no plist | 29 MB, last write 28 Aug | none | Closed |
| trusty-secrets | `~/.trusty-tools/trusty-secrets/trusty-secrets.stderr.log`; `audit/audit.jsonl` | plain file; audit writer | 0.15 MB | audit rotates to `.1` (`audit.rs:15`) | log: Held; audit: excluded |
| `ta` (trusty-assistants) | `~/Library/Logs/trusty-assistants/ta-console.log`, `ta-chat.log` | launchd (`com.bobmatnyc.ta-console`, `com.bobmatnyc.ta-chat`), stdout and stderr to one file | 3.6 MB, growing | **none** | Held |
| `ta` ChatLogger | its own per-chat files | `ChatLogger` (`logging/mod.rs:80-83`) | small | 10 MB then gzip; 30 days | not swept |
| Architect (not Rust) | `architect/inbox/*.log`, `dashboard-logs/`, `local/logs/sched/` | launchd; python or `trusty-architect-sched` | about 8 MB | none | Held; Closed |
| Other launchd jobs | `~/Library/Logs/trusty-agents/slack-stderr.log`, `~/.trusty/computer/service.*`, a tunnel job's log, office-away `listener.log` | launchd | under 1 MB each | none | Held |

Notes on the table:

- `ta-console.log` and `ta-chat.log` have no cap. The 10 MB / 30 day cap belongs to `ChatLogger`'s own files, a different set.
- `com.trusty.review` has no live plist, but its plugin stderr under `~/.trusty-agents/logs` is written live. The registry names paths, not labels.
- tm's tracing already avoids launchd stderr (`stderr_sink_decision`, #6569). The 128 MB mpm `stderr.log` is residue and was last written on 22 November.
- The console loop (`launchctl print`: 56,663 runs, last exit 1, `ThrottleInterval` 10) is the fastest-growing producer. It is out of scope except for the size of its two files.

Class meanings: **Closed** is a dated or rolled file no writer holds; the sweeper may delete it. **Held** is a live file a launchd job or process holds open; the sweeper may only copy and truncate it. **Managed** is a file another rotation job owns; the sweeper skips it.

Existing shared code does not do this job. `trusty_common::error_capture::rotation` rotates one file by rename. `log_drain` uploads and deletes nothing locally. Per-crate retention code (assistants `cleanup_old_logs`, events `log/retention.rs`, search newsyslog, memory prompt log, mpm `spool::prune_with`) duplicates the policy per crate. Search's `service::log_reopen` (dup2 onto fd 2 after a rename) is the one fd-aware rotation and works.

## 5. Retention parameters (pending the owner's approval) {#SPEC-LOGSVC-05~draft}

**ID:** SPEC-LOGSVC-05~draft

**This section is the only place the retention numbers live.** They are parameters. Their defaults await the owner's approval. Each row gives the recommended default. The size defaults are parameter defaults of the same kind. When the owner approves or changes a default, edit this section; no other section changes.

| Parameter | Recommended default | Alternatives |
|---|---|---|
| `max_age` | 14 d | 30 d, 7 d |
| `max_file_bytes` | 32 MiB | none named |
| `max_files` | 5 | none named |
| `max_total_bytes` | 512 MiB per target | none named |
| `tm-daily` `max_total_bytes` | 1 GiB | none named |
| `events-ndjson` | `max_age` 7 d, `max_total_bytes` 256 MiB | none named |
| `keep_tail_bytes` (noise files, LR11) | 1 MiB | none named |
| `held_archive_generations` (Held files other than noise files, LR11) | 1 | none named |
| `sweep_log_max_bytes` (the sweeper's own stderr log, section 7) | 1 MiB | none named |
| `history_max_bytes` (`history.jsonl`, section 7) | 256 KiB | none named |
| `copytruncate_delta_bytes` (largest unread tail that ends the copy loop, section 8) | 64 KiB | none named |
| `copytruncate_max_passes` (iteration cap of the copy loop, section 8) | 8 | none named |
| crash-loop growth threshold (LR15) | set in Phase 2 | none named |

Settings example, with the recommended defaults:

```yaml
logs:
  enabled: false            # LR4: stays false until the owner enables deletes
  defaults: {max_file_bytes: 32MiB, max_age: 14d, max_files: 5, max_total_bytes: 512MiB}
  targets:
    tm-daily: {max_age: 14d, max_total_bytes: 1GiB}
    events-ndjson: {max_age: 7d, max_total_bytes: 256MiB}
```

With `max_age` 14 d, the first deleting run on the reference host removes about 4.2 GB of tm daily files (165 files older than 14 days). The 1 GiB `tm-daily` total may remove more. That run waits for the owner's go on the dry-run report (LR13). A 30 d `max_age` removes less on the first run; a 7 d one removes more.

## 6. Architecture {#SPEC-LOGSVC-06~draft}

**ID:** SPEC-LOGSVC-06~draft

One owner, one module.

```
launchd (hourly)  ->  tm logs sweep  ->  log_retention::plan()  ->  SweepPlan
                                     ->  log_retention::apply(plan, dry_run)  ->  SweepReport
                                     ->  status.json, history.jsonl, doctor row
```

**Module.** `trusty_common::log_retention`, a feature-gated module beside `error_capture` and `log_drain`. It uses only `std` plus crates trusty-common already depends on, so any crate can use it.

- `plan(targets, now_utc, allowlist) -> SweepPlan` is pure. It reads metadata and an open-file report passed in by the caller, and returns a list of actions. It deletes nothing.
- `apply(plan, ApplyOpts { dry_run }) -> SweepReport` performs the actions, or with `dry_run` reports what it would do.
- `RetentionPolicy { max_file_bytes, max_total_bytes, max_age, max_files, mode, keep_tail_bytes }`, where `mode` is `Closed` (delete rolled and dated files), `CopyTruncate` (a held file, section 7) or `RenameReopen` (only for daemons that adopt a `log_reopen` hook).
- `LogTarget { id, root, glob, policy }`.
- A compiled-in default registry lists every producer in section 4, placed next to the producer's own path constant, so a producer and its sweep entry cannot drift apart.

**Owner process.** `tm logs sweep` in the trusty-mpm `tm` binary. The config file, the doctor rows and the status-file pattern already live there, and the largest producer is tm itself. `tm logs status` prints the last report.

**Why a periodic job.** The job runs while the tm daemon is down, holds no memory between runs, and follows the existing `com.trusty.search.logrotate` precedent. It adds one plist, written by `tm doctor --fix`.

**Rejected.**

- An in-process loop in the tm daemon: it stops when the daemon stops and ties every host's log hygiene to the biggest producer.
- A new resident daemon (`trusty-logd`): a third supervised process with its own port and state, for a task that runs once an hour.
- Per-crate retention in each `init_tracing`: it does not manage logs "in one place" and cannot reach launchd-held files. It stays available as a later per-producer option (section 11, Phase 5).
- `trusty-architect-sched` as owner: it is a per-checkout Architect tool, not a host-wide service.

## 7. Process, settings and state {#SPEC-LOGSVC-07~draft}

**ID:** SPEC-LOGSVC-07~draft

**Process.** Launchd label `com.trusty.logs.sweep`: `StartInterval` 3600, `RunAtLoad` false, `ProcessType` Background, `Nice` 10, `LowPriorityIO` true. One run at a time, through `trusty_common::file_lock`. Run bounds: 5 minutes wall clock, 512 MiB compressed or copied per run. A run that finds every file under its caps makes only `stat` calls.

**Settings.** A `logs:` section in `~/.trusty-tools/trusty-mpm/config.yaml`. An absent section means the built-in defaults, with `enabled: false`. A per-target entry overrides the defaults by target id. The values are the section 5 parameters; the example is in section 5. `tm logs sweep --apply` is the only way to delete; the job passes `--apply` only when `logs.enabled` is `true`.

**State.**

- `~/.trusty-tools/trusty-mpm/logs-sweep/status.json`: per target, the last sweep time, files removed, bytes freed and up to 20 errors. It also records `dry_run_completed_at` for LR1.
- `~/.trusty-tools/trusty-mpm/logs-sweep/history.jsonl`: capped at `history_max_bytes`, rotated by the module itself.
- The job's own stderr, `~/Library/Logs/trusty-logs/sweep.log`, is a registered target capped at `sweep_log_max_bytes`, so the service bounds its own output.

**Doctor.** `tm doctor` gets a `log_retention` row. It is red when `status.json` is older than 3 hours or when a target exceeds its budget. It never pages.

**Freed bytes.** The report measures freed space with `statfs` before and after, not by summing deleted sizes. An unlinked file that a process still holds keeps its blocks.

## 8. Files held open by launchd {#SPEC-LOGSVC-08~draft}

**ID:** SPEC-LOGSVC-08~draft

launchd holds fd 1 and fd 2 of a job for the job's whole life. `lsof +fg` shows it opens them with `O_APPEND` (probed on three files: the mpm stderr file, the browser file and a plugin file). Two consequences:

- A rename leaves the writer on the renamed inode. The live name stops growing and the renamed file keeps growing.
- An unlink frees no space until the process exits.

So a Held file is never renamed and never unlinked. The method is **copytruncate**, with no signal and no restart (LR3):

1. Confirm the file is a registered Held target, matches the log-name filter and is under `$HOME` (section 9). Run `lstat` and refuse a symlink. Open the file once, with `O_WRONLY | O_APPEND | O_NOFOLLOW`. Take the file's `dev` and `ino` from `fstat` on that descriptor. Every later step uses this one descriptor and this `dev`/`ino`; none reopens the path.
2. Find the holders by `dev`/`ino`: list the processes that have a vnode with that `dev` and `ino` open (libproc `proc_pidfdinfo`). Read each holder's open flags. If a holder's flags cannot be read, or lack `O_APPEND`, skip the file. Without `O_APPEND`, the writer's next write lands at its old offset and leaves a sparse hole.
3. Copy `[0, len)` to the archive target, then re-copy the bytes appended since. Stop when the unread tail is at most `copytruncate_delta_bytes`. If the copy has not stopped after `copytruncate_max_passes` passes, go to the `no_converge` row in section 10.
   - Archive target for a noise file: the `<file>.tail` sidecar, keeping the last `keep_tail_bytes` (LR11).
   - Archive target for other files: `<file>.1.gz`, written to a temporary name (LR11). Up to `held_archive_generations` generations; each rotation shifts them and drops the oldest.
4. Finalize the archive before the last delta read. Write the gzip trailer, `fsync` the file and rename it into place for the bytes copied so far. The last delta then goes in as one more gzip member (a plain append for the `.tail` sidecar), with a single write and no rename or `fsync` before step 5.
5. Re-read the holder flags (step 2). If any holder lacks `O_APPEND` now, skip the file. Read the unread tail once more and append it. Call `fstat` on the descriptor. If its length equals the copied length, call `ftruncate(0)` at once, with nothing between the check and the call. The writer's next write lands at offset 0, so no hole forms. If the length differs, the file grew: copy the new tail and repeat this step. Each repeat counts as a pass against `copytruncate_max_passes`.

Bytes written between the length check and the truncate are lost (LR10, a few milliseconds).

Search's `stderr.log` is `Managed`: the newsyslog job owns it and the sweeper skips it (LR7). Moving it onto the module is an open item (section 13).

Long term, daemons move to self-rotating appenders and their plists point at `/dev/null`. That needs a `bootout` and `bootstrap` per job, so each one follows a normal planned restart of that job, one producer at a time. The sweeper never does it.

## 9. Safety {#SPEC-LOGSVC-09~draft}

**ID:** SPEC-LOGSVC-09~draft

- **Allowlist.** Only paths from the default registry or `logs.targets`. Each path MUST sit under `$HOME` by lexical prefix (LR6). The sweeper does not call `canonicalize`. A path containing `..` is refused.
- **Symlinks and identity.** The sweeper runs `lstat` on each match and refuses a symlink. It opens the file with `O_NOFOLLOW`, opens it once, and takes `dev` and `ino` from `fstat` on that descriptor. Holder checks match on that `dev` and `ino`, not on the path (section 8).
- **Log-name filter.** A file is a log file only when its name matches one of `*.log`, `*.log.*`, `*.ndjson`, `*.err`, `*.out` or `enriched-prompts.*.jsonl`. The last pattern is the one `*.jsonl` carve-out: no other `*.jsonl` file matches, so `audit.jsonl` and `errors.jsonl` never do. Every target glob and every match MUST pass the filter (LR6, LR8).
- **Target roots.** A target root equal to `$HOME`, or an ancestor of `$HOME`, is rejected.
- **Denylist.** A target root or match with a path component `.ssh` or `.gnupg`, or with the consecutive components `Library/Keychains`, is refused. The denylist applies to registry entries and to `logs.targets`.
- **Delete rule for Closed files.** A file is deleted only when all of these hold:
  - its mtime is older than 10 minutes;
  - no process holds it open;
  - it is over its age, count or total budget;
  - it is not the newest file in its target's set (newest by the date in the name, else by mtime);
  - if its name carries a date, that date is before today on the target's date basis.
  A target's date basis is `utc` or `local`, set in its registry entry. tm's `rolling::daily` rolls on UTC dates (`trusty-mpm.log.2026-12-05` exists while local time is 4 December), so `tm-daily` uses `utc`. A target whose basis is not verified protects both days: its file must be dated before both UTC today and local today. A Closed file with no date in its name passes only the mtime and held checks, plus the budget and newest-file rules above (the analyze `stderr.log`, the architect logs and the prompt logs are such files). The `tcode-fake-mcp-*` leftovers (LR12) are zero-byte files with no writer. They are exempt from the newest-file rule and keep the mtime and held checks.
- **Held-open check.** libproc `proc_listpidspath`, with `lsof -t -- <file>` (bounded by a timeout) as the fallback. Both only list candidate holders; the match is by `dev`/`ino`. An unknown answer means skip.
- **Non-log siblings.** A file that fails the log-name filter is never touched (LR8). `*.json`, `audit.jsonl` and `errors.jsonl` fail it.
- **No signals.** LR3. A test scans the `log_retention` module and `tm logs` sources and fails if any of the forbidden calls appears.
- **Dry run first.** LR1, LR2 and LR4.
- **Free-space truth.** Section 7, "Freed bytes".

## 10. Failure handling {#SPEC-LOGSVC-10~draft}

**ID:** SPEC-LOGSVC-10~draft

Rule: when the sweeper cannot prove an action is safe, it skips that file, records the reason and continues with the next. It never retries a risky action in the same run, and never widens its own permissions.

| Condition | Behavior |
|---|---|
| Open-file check errors or times out | Skip the file; record `held_unknown`. |
| Holder's open flags unreadable or lack `O_APPEND` | Skip copytruncate; record `no_append`. |
| Path outside `$HOME`, a symlink (`lstat` or `O_NOFOLLOW` refuses it), contains `..`, fails the log-name filter, or hits the denylist | Refuse; record `path_refused`. |
| Target root is `$HOME` or an ancestor of `$HOME` | Reject the target; record `path_refused`. |
| Registry target missing or directory unreadable | Skip the target; record the error. |
| Copy or compress fails (disk full, I/O error) | Do not truncate. The live file is untouched; remove the partial archive. |
| Copy loop, including the repeats of the final length check, does not end within `copytruncate_max_passes` passes | Skip without truncating; remove the partial archive; record `no_converge`. |
| `ftruncate` fails after a good copy | Keep the archive; record the error; no retry this run. |
| Run bound reached (time or bytes) | Stop cleanly; the next run continues. |
| Lock held by another run | Exit 0 with a `locked` note. |
| `status.json` missing or unreadable | Treat as first run: dry run only (LR1). |
| Config unparsable | Use built-in defaults with `enabled: false`; report the parse error; doctor row red. |
| `tm doctor --fix` cannot write the plist | Report it; change nothing else. |

Errors are capped at 20 per target in `status.json`. A run that skips everything exits 0 and reports the skips; only a failure to write the status file exits non-zero.

## 11. Rollout {#SPEC-LOGSVC-11~draft}

**ID:** SPEC-LOGSVC-11~draft

Rungs are the Rust test ladder rungs in `CLAUDE.md`. Every phase honors LR1 to LR3: a phase that deletes needs the Architect's go before it runs on the reference host. The first deleting run also needs the owner's go (LR13).

| Phase | Content | Rung | PR |
|---|---|---|---|
| 0 | This spec. | 1 | PR0 |
| 1 | `trusty-common` `log_retention`: `plan()`, `apply()`, registry, tests. A macOS-gated test uses a real child holding an `O_APPEND` descriptor and proves no sparse hole. | 4 (new shared API: rung 3 on trusty-common, `check --workspace`, `test -p` for each consumer once any exists) | PR1 |
| 2 | `tm logs sweep` and `tm logs status`, dry-run only. The `logs:` config section, `status.json`, `history.jsonl`, the `tm doctor` row. | 5 (persistence, plans file deletes; failure-path tests, `code-critic` round) | PR2 |
| 3 | The job plist via `tm doctor --fix` (installed with `logs.enabled: false`, so the job reports only). `--apply` for Closed targets: tm daily, tcode, events, prompt logs, zero-byte plugin leftovers (LR12). The owner reviews the first dry-run report. **Reference-host apply: Architect's go required.** | 5 | PR3 |
| 4 | `CopyTruncate` for launchd stderr and stdout files and plugin stderr. A live check with `lsof` before and after. **Reference-host run: Architect's go required.** | 5, plus the live check | PR4 |
| 5 | Optional per-producer migration onto the module: search newsyslog, events, assistants, memory. The `stdio_mcp_client` path fix. | 3 or 4 each | one PR per crate |

Each PR with `src/**` changes carries a changelog fragment. The console restart loop is a separate bug and is not part of any phase.

## 12. Testing {#SPEC-LOGSVC-12~draft}

**ID:** SPEC-LOGSVC-12~draft

Each test below must be shown able to fail: remove the guard, see it go red, restore it.

**Pure `plan()` (table-driven, no I/O).**

- Age, count, total-size and per-file-size limits each pick the expected files, oldest first.
- UTC boundary: a file dated "today" in UTC is never planned for deletion, even when local time is a day behind.
- A file with mtime under 10 minutes is never planned for deletion.
- Allowlist: a path outside `$HOME`, a symlink and a `..` path produce no action.
- Log-name filter: `notes.txt`, `state.json`, `audit.jsonl`, `errors.jsonl` and a non-prompt `*.jsonl` inside a registered root produce no action; `enriched-prompts.<x>.jsonl` and each other filter pattern are accepted.
- Target root: a root equal to `$HOME` and a root that is an ancestor of `$HOME` are rejected; a root below `$HOME` is accepted.
- Denylist: a root or match under `.ssh`, `.gnupg` or `Library/Keychains` is refused, including a `logs.targets` entry such as `~/.ssh/*`.
- Undated Closed file: with mtime under 10 minutes, or held, no action; with an old mtime, not held and over budget, planned for deletion.
- Newest file: the newest file in a set is never planned for deletion, even when over its age budget. The `tcode-fake-mcp-*` zero-byte files are exempt.
- Date basis: with basis `utc`, a file dated the UTC day before today is deleted when over budget. With an unverified basis, a file dated either UTC today or local today is protected.
- Excluded targets (newsyslog-managed, non-log siblings) produce no action.

**`apply()` against a temporary directory.**

- `dry_run` changes nothing and reports the same actions as a real run.
- Real run deletes exactly the planned files and reports freed bytes.
- Copy failure leaves the live file untouched and removes the partial archive.
- The error list caps at 20; `history.jsonl` caps at `history_max_bytes`; the sweeper's own log caps at `sweep_log_max_bytes`.
- A second concurrent run exits on the lock.

**Held files (macOS-gated).**

- A real child holds an `O_APPEND` descriptor and keeps writing. After copytruncate the file has no sparse hole, the archive holds the earlier bytes, and the child was not signaled.
- A child holding a descriptor without `O_APPEND` leads to a skip.
- A held Closed-mode file is never deleted.
- An unreadable holder state leads to a skip.
- A child that writes faster than the copy loop converges leads to a skip with no truncate and the row `no_converge`; the live file keeps its length and the partial archive is removed.
- A test double for the final length check returns a length different from the copied length: no truncate happens, another pass runs, and the pass count stops at `copytruncate_max_passes`.
- A holder whose flags lose `O_APPEND` between the first read and the re-read before `ftruncate` leads to a skip with no truncate.
- A symlink to a log file is refused by `lstat`. A path swapped for a symlink after `lstat` fails to open under `O_NOFOLLOW`.
- A holder that opened the file through a different path (a hard link) is found by `dev`/`ino` and blocks a Closed delete.

**Requirements.**

- LR1: with no `dry_run_completed_at`, `--apply` runs as a dry run.
- LR3: a source scan fails on any forbidden call in `log_retention` and `tm logs`.
- LR4: `logs.enabled: false` blocks `--apply`; default config has `enabled: false`.
- LR7 to LR9: a search `stderr.log` fixture, a non-log sibling and a held file each produce no delete action.
- LR6, LR8: the filter, root, denylist and symlink tests under "Pure `plan()`" cover them.
- LR11: a noise target leaves a `<file>.tail` sidecar and no `.gz`; another held target leaves at most `held_archive_generations` `.gz` generations and drops the oldest on the next rotation.
- LR12: zero-byte `tcode-fake-mcp-*` files are deleted; a non-empty file with that name is not; one younger than 10 minutes or held is not.
- Doctor rows: `log_retention` is red on a stale status file and on an over-budget target; the crash-loop row is red above the growth threshold and never pages.
- Inventory: a test asserts every path constant a registry entry names still exists in its producer crate, so the two cannot drift.

**Live check (Phase 4, reference host, after the Architect's go).** `lsof` on a held file before and after, `statfs` before and after, and the holder's pid and start time unchanged.

## 13. Open items {#SPEC-LOGSVC-13~draft}

**ID:** SPEC-LOGSVC-13~draft

1. **Hosts without mpm.** The owner process is `tm logs sweep` (LR14). A `tctl logs` entry for hosts without mpm is a later follow-up.
2. **Search's newsyslog job.** Phases 1 to 4 leave it alone. A Phase 5 migration moves it onto the module and drops the 3650-day host override.
3. **Crash-loop threshold.** The `tm doctor` row (LR15) flags growth above a threshold in MB per hour. Phase 2 sets the number (section 5).
4. **Plugin stderr in `stdio_mcp_client`.** The shared library creates 1,187 zero-byte test leftovers and uncapped plugin logs. A separate ticket fixes the library; the sweeper covers it until then.
5. **Events overlap.** trusty-events already prunes its day files at 7 days. The sweeper adds the total-size cap. Both apply; Phase 5 decides whether to keep both.
6. **DOC-33 Design 4.** It proposes a 30-day in-daemon prune that nothing implements. A later edit to DOC-33 points it at this spec.
7. **Verification owed.** The UTC roll of `rolling::daily` is inferred from file names and is checked in the Phase 1 test. The `O_APPEND` flag is probed on three files; the Phase 4 live check reads the flag for every Held target.
8. **Linux and container hosts.** The module is portable. The job is macOS-only first (LR14).
9. **Console restart loop.** Out of scope; another session owns it.
