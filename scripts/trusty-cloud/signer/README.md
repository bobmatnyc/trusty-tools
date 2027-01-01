# trusty-cloud signer (#14140)

`tc_signer.py` (with `tc_wire.py`) runs on the Mac, so no AWS credential reaches the node. The coding
container on the node sends unsigned Bedrock calls to it through an ssh reverse tunnel. The signer signs them with the
credential of an AWS profile, `<profile>`, and forwards them to Bedrock. It needs no new role and no assume-role.
The profile may allow more than this one model, so the signer is the limit on what is signed. It needs Python 3.11
or later and uses the standard library only.

The path of a call: the coder sends to `127.0.0.1:8711` in its own network namespace. `uds_forward.py`, in a
sidecar container that shares that namespace, forwards it to
the unix socket `$HOME/tc-runs/<run-id>/signer.sock` on the node. That socket is the node end of `ssh -R`, which
`tc-run` opens from the Studio. The tunnel delivers it to `127.0.0.1:8711` on the Studio, where `tc_signer.py`
listens. sshd makes the socket `0600`, owned by the ssh user, in a `0700` directory, with no TCP listener. Only
root on the node, the ssh user and containers that mount the run's directory can reach it.

- **One model, one region, one service.** Only `POST /model/us.amazon.ergo-1.0/converse` and `/converse-stream`
  are forwarded. Any other path, method or model gets 403 `TC-SIGNER-MODEL-NOT-ALLOWED` and a `path_refused` log
  line. A caller signature scoped to another region gets 400 `TC-SIGNER-WRONG-REGION`, to another service 400
  `TC-SIGNER-WRONG-SERVICE`. `--region` other than us-east-1 is refused at start. The signer signs only as
  `bedrock` in us-east-1, to `bedrock-runtime.us-east-1.amazonaws.com`.
- **Budget** (`--budget`, default 3.00 USD, at most 3.00). The signer reserves each call's worst case before it
  sends the call. Worst case: body bytes + 2,000 tokens at the cache-write rate, plus `maxTokens` (or 128,000 when
  unset) at the output rate. A call that could pass the budget is refused, and nothing goes upstream. After the
  reply, the real cost replaces the reservation. When the usage cannot be read, the worst case stays.
- **Prices**, USD per 1M tokens: input 1.10, output 3.30, cache read 0.033, cache write (30 min) 1.375. Source:
  `crates/trusty-code/src/perf/pricing.rs:61-66`.
- **Deadline** (`--deadline-min`, default 30, at most 30), hard. A credential with no expiry is accepted; the
  deadline replaces the expiry. If a credential expires sooner, its expiry is the deadline. After the deadline every call gets 400 `TC-SIGNER-DEADLINE-PASSED`. The port then closes within
  5 s and the process exits with code 3.
- **Credentials.** The signer reads one JSON from stdin at start: the output of
  `aws configure export-credentials --profile <profile> --format process` (`AccessKeyId`, `SecretAccessKey`, and
  `SessionToken` and `Expiration` when the login has them), or `aws sts` output. It never reads them from env,
  argv or a file. They stay in memory and are never logged. The signer refuses an expired credential.
- **Fake upstream (rehearsal only).** `--upstream http://127.0.0.1:<port>` (or `[::1]`, `localhost`; http or
  https) forwards to `fake_bedrock.py` instead of Bedrock. Every other host is refused at start. The start line
  carries `upstream` and `upstream_fake`; `tc-run` refuses a fake upstream for `--model live`. Feed it the fake
  credential from `python3 -I fake_bedrock.py --print-credentials`.
- **Bind.** The signer listens on 127.0.0.1 only; there is no option to change that. The `Host` header must
  be `127.0.0.1` or `localhost`, with any port.
- **Driver** (#14692). `GET /tc-run/driver` is answered with 200 and then kept open. `tc-run` holds it for its whole life. When it
  closes, for whatever cause, the signer logs `ending` with the reason `driver_gone`, admits no call on any connection, and exits 0 within
  about 5 s. One holder: a second one gets 409 `TC-SIGNER-DRIVER-HELD`, and its end ends nothing. No byte is expected on the
  connection, so a slow or stopped driver ends nothing. Without a holder only the deadline and a signal end the signer.
- **Log** (`--log PATH`, default stdout). One JSON line per event: `start` (port, budget, deadline,
  `credential_expires` or `none`, `upstream`, `upstream_fake`, and the signer's `pid`, which `tc-run` watches), `call` (time, model, input/output/cache-read/cache-write tokens, latency_ms, cost_usd,
  cost_is_worst_case, budget_left_usd, refused, request_id), `refused`, `path_refused`, `ending`, `stop`. The log holds no
  credential and no prompt or reply text. AWS error bodies sent to the container have ARNs, 12-digit ids and
  keys masked.

On the Studio:

```bash
aws configure export-credentials --profile <profile> --format process \
  | python3 -I scripts/trusty-cloud/signer/tc_signer.py --port 0 --budget 3.00 --deadline-min 30 \
      --log "$SIG/signer.jsonl"
```

`tc-run start --signer-log "$RUN_DIR/signer.jsonl" …` then starts the tunnel itself
(`ssh -T -o ExitOnForwardFailure=yes -o ServerAliveInterval=5 -o ServerAliveCountMax=3 -o ControlMaster=no -o ControlPath=none <pinned host-key options> -R <run dir>/signer.sock:127.0.0.1:<signer port> -- $TC_NODE_HOST '<rundir.tunnel_text>'`)
and the forwarder sidecar.

The coder sets `AWS_ENDPOINT_URL_BEDROCK_RUNTIME=http://127.0.0.1:8711` and holds placeholder AWS keys. The AWS
SDK needs some key to sign, and the signer drops that signature.

## When the signer stops

**What tcode sees on a refusal or a lost connection.** tcode builds its Bedrock client with
`aws_config::defaults(BehaviorVersion::latest())` (`crates/trusty-common/src/inference/bedrock/mod.rs:233-239`),
so the SDK's default standard retry mode applies: 3 attempts, retrying throttling codes, 5xx and transport
errors. Every failure that comes out of the SDK is `InferenceError::Bedrock`. `is_retryable()` is false for that
variant (`crates/trusty-common/src/inference/error.rs:130-137`, `:197-203`), so the agent loop does not retry
it (`crates/trusty-code/src/agent_loop/streaming.rs:135-147`, `:155-170`). The rejected-field retry fires only
for a 400 whose code is `ValidationException` (`crates/trusty-code/src/llm/bedrock.rs:241-256`). The signer
sends `TcSignerRefusal` instead, so that retry never fires. A failed turn returns `AgentLoopError::Llm`. A
failed coder turn goes back to the PM as a tool error with a re-delegation hint
(`crates/trusty-code/src/tools/delegate.rs:88-110`). The PM's own next call fails the same way, and its loop
ends with `AgentLoopError::Llm`. Every caller maps that error to a failed run
(`crates/trusty-code/src/agent_loop/output_cap.rs:14`). So in every case below the run fails. It does
not block.

**(a) The signer process dies mid-run.**

- A new call fails at once. A direct client gets connection refused in under 1.0 s
  (`test_should_fail_fast_with_connection_refused_after_signer_is_killed`). Through the tunnel, the coder's
  connect to `uds_forward.py` succeeds, but ssh finds nothing on the Studio port and closes the channel, so the
  coder sees the connection close with no reply. In both cases the SDK has a dispatch failure, which it treats
  as transient: it retries twice with exponential backoff and jitter, about 3 s in total at the defaults. Then
  `BedrockError::Transport` (`crates/trusty-common/src/inference/bedrock/send_error.rs:116`) goes up to the
  agent loop. The tcode-side time was not measured here.
- A call in flight loses its connection. A stream ends without its terminating chunk. AWS may still bill that
  call, and the dead signer has no record of it. The unrecorded spend is at most the worst case of the calls in
  flight, about 0.05 to 1.4 USD each, depending on body size.
- How you learn of it: on the Studio, terminal A ends and the signer log has no `stop` line. The tcode run
  events show a Bedrock transport error.

**(c) The tunnel drops.** `uds_forward.py` cannot reach the socket, so it resets that connection and exits with
code 4. Every later call gets connection refused, and the run fails as in (a). The test shows the reset, the
exit and the refusal, each under 1.0 s (`test_should_fail_fast_then_refuse_when_tunnel_drops`). It exits with the same code within
0.2 s when the socket file is gone, also with an open connection, which would keep the tunnel's ssh alive (#14692).

**(d) A silent partition.** The node's sshd still holds the socket, but nothing answers. `uds_forward.py
--idle-timeout` (default 300 s, `tc-run --fwd-idle-s`) is the client timeout of a non-streaming call: a
connection that carries no byte in either direction for that long is reset, and the forwarder exits with code
5. A slow reply that keeps sending bytes is not cut. tcode needs no change. Tests:
`test_should_cut_a_silent_call_after_the_idle_timeout_and_exit_5`,
`test_should_keep_a_slow_reply_that_is_never_idle`.

**How the driver learns of each.** `tc-run` tails `--signer-log` and ends the run on a `stop` line, a
`budget_exhausted` or `deadline_passed` refusal, or when the signer's pid is gone. It waits on the tunnel ssh
and the forwarder by pid and ends the run when either exits. The offline proof: `../tests/test_stops.py`.

**Who ends the signer.** `tc-run` does, as the last step of its run (#14626, `../README.md`, "The end of the signer"). It
sends SIGTERM to the recorded pid with the recorded start time. The signer then closes its port, waits up to 5 s for
calls in flight, logs `stop` with the reason `signal`, and exits 0. The log cannot name the sender; `run.json`
`signer_end` does. When the driver was killed, the signer ends itself (reason `driver_gone`, exit 0): see "Driver" above. A signer that no run uses is ended by hand: `kill <pid>`, the pid of its `start` line.

**(b) The signer reaches the budget.**

- Each later call whose worst case could pass the budget gets HTTP 400 with `x-amzn-errortype: TcSignerRefusal`
  and message `TC-SIGNER-BUDGET-EXHAUSTED: … could pass the 3.00 USD budget (spent …, worst case …)`. Nothing
  goes upstream (`test_should_refuse_with_clear_error_and_no_upstream_call_when_call_could_pass_budget`). The
  SDK does not retry an unmodeled 400. The run stops before the spend reaches 3.00, by at most one worst case.
- When other calls in flight hold the rest of the budget, a call gets 429 `ThrottlingException`
  (`wait_for_other_calls`). The SDK retries that up to 3 attempts, and then the turn fails as above.
- The signer itself keeps running, so every later call gets the same clear refusal and never a connection error.
  `tc-run` ends the run on the first such refusal during a task, and the signer with it.
- How you learn of it: `refused` log lines with `"refused": "budget_exhausted"`, and the
  `TC-SIGNER-BUDGET-EXHAUSTED` text in the tcode error.

## Tests

```bash
python3 -I -m unittest discover -s scripts/trusty-cloud/signer/tests -v
```

A fake upstream (a local HTTP server) stands in for Bedrock, and `tests/fake_tunnel.py` (a unix-socket to TCP
forwarder) stands in for `ssh -R`. The tests make no AWS call and no ssh call.
