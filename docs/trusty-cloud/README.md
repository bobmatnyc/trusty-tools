# trusty-cloud: design

trusty-cloud is a harness that runs coding sessions on a remote node. The
engine is `tcode` (trusty-code) on Bedrock models, mainly `us.amazon.ergo-1.0`.
Claude Code as a second engine is under evaluation (see below). The goal is
coding tasks at 30% of the cost of Claude. No run has measured that ratio yet.
trusty-cloud is a name for the harness. No crate or repository carries it.

Issues: #14138 (micro coder under a PM), #14139 (model-call events and run
result file), #14140 (VM run and remote driver).

## Status

Two paid live runs have happened, on the Linux build machine, both on
2026-12-24. The first failed at a PM turn limit
([#14192](https://github.com/bobmatnyc/trusty-tools/issues/14192)). Its inference
cost was 0.4775 USD (signer log). The second completed: acceptance checks A1 to A4
accepted the returned patch, and 79 tests pass. Its inference cost was
0.2374 USD (signer log). Host cost is not known. The run tooling is on an
unmerged branch
([#14167](https://github.com/bobmatnyc/trusty-tools/pull/14167)).

Limits of the second run
([record](https://github.com/bobmatnyc/trusty-tools/issues/14140)):

- The PM turn limit was raised
  ([#14192](https://github.com/bobmatnyc/trusty-tools/issues/14192),
  not merged), but the PM finished on turn 8, so the real model did not go past
  the old limit. A free rehearsal with scripted replies reached 12.
- The PM's closing answer replies to the steer, not to the whole task.
- The coding image has no Python or uv, so the agents could not run the tests.
  The separate test container did.
- It is one small task. Long tasks are untested.

The text below is the current design. The first part of session templates is
built and tested without a real model. The Claude Code engine and the host cost
split are not built, tested or decided.
Decision records are in [`decisions/`](decisions/).

## Shape

- **One host.** Harness, delegation, messaging and builds run on one host. That
  host is a Linux build machine for the live proof. It is a cloud VM later. In
  the proof, the signer runs apart from that host, on the operator's Mac.
- **Node.** The node is always a container, from the start. This keeps EKS
  possible later.
- **Coding container.** It holds the agents and the edited files. It holds no
  build toolchain, test tools or search index.
- **Build and test.** A separate step on the same host builds and tests the
  pinned changes. It returns the results with the exact tree id.
- **Run directory.** Run records and Terraform state live in a per-run directory
  outside the node.

## Session templates

Requested by the owner: a cloud session starts from a session template, generic
or customised. Customisation is to happen locally, before commissioning.

Decided by the owner: a template is a folder on the user's Mac with one settings
file (`template.toml`) and an optional instructions file (`CLAUDE.md`).
`tc-run start --template <folder>` checks it, records it in the run directory
and sends the instructions to the node's home. They reach the PM only.
[Usage and limits](../../scripts/trusty-cloud/README.md#session-templates).
Agents in a template are proposed; a folder that has them is refused.
[Record](decisions/2026-12-24-session-templates.md).
Follow-up: [#14197](https://github.com/bobmatnyc/trusty-tools/issues/14197).

## Engines

Under evaluation at the owner's request, not decided: Claude Code sessions as
well as `tcode` sessions, if the user's existing authentication can be used.
Bedrock or an API key may go through the signer, billed to the key owner and
not resold or intermediated. A subscription sign-in may not be stored or
carried by it.

Proposed: Bedrock first. This needs new signer routes and prices. Anthropic's
self-hosted environments are an alternative to compare before building; we have
not evaluated them.
[Record](decisions/2026-12-24-claude-code-second-engine.md).
Follow-up: [#14199](https://github.com/bobmatnyc/trusty-tools/issues/14199).

## Agents and models

These apply to the `tcode` engine.

A normal PM delegates to a micro coder through `delegate_to_agent`, in the same
session and process. The coder has one sandboxed `bash`. Events, cancel and
accounting are shared. The PM and the coder are both pinned to
`us.amazon.ergo-1.0`.

The micro sandbox needs Linux Landlock ABI 3 (kernel 6.2 or later) on the host
and refuses otherwise. It limits writes only. The shell reads what its user
reads and has the network, so the coder's user must reach no secret.

Delegation to a micro coder is not on the main branch yet (#14138).

## Credentials and spend

- A signer runs on the operator's Mac, outside the container. It reads
  short-lived credentials once from stdin. The cloud credentials stay on the
  Mac. No credential goes to the build machine or the container.
- The coding container reaches the signer through an ssh reverse tunnel opened
  from the Mac. The build machine's end is bound so that only the coding
  container can reach it.
- If the tunnel drops, the run fails the same way as when the signer dies.
- The signer signs calls for one model only.
- The signer caps spend at 3.00 USD. It reserves each call's worst case before
  it sends the call.
- The run has a 30-minute deadline.

## Control

A driver script runs first. Its verbs are `start`, `watch`, `send`, `stop`,
`follow-up`, `finalize`, `status` and `teardown`. It drives
`tcode serve --stdio`. A steering message reaches the PM at the next turn
boundary. Daemon verbs come later.

`run.mode` is `directed`: one driver runs one task list on one node. `factory`
and `hive` are reserved values for a later design.

## Lifecycle

Terraform does all cloud control: plan, apply and destroy. State is kept per run
in the run directory. Teardown is destroy plus a check that nothing with the run
tag is left.

Work status (`queued`, `running`, `done`, `failed`, `cancelled`) is separate
from node status (`provisioning`, `active`, `decommissioning`,
`decommissioned`, `failed`, `unknown`). A session stays `active` until its work
stops. Then the node is decommissioned.

A read-only `terraform plan` is preparation and uses the existing dev sign-in.
Apply, assume-role and model calls each need a GO. Write actions (apply,
assume-role and destroy) use a separate short-lived MFA session that the owner
creates.

## Records and cost

Each run writes one result file (`metrics.json`, `schema_version` 1). It holds
times, turns, tokens, cache, model per role, per-call model and latency, test
outcome and cost. An unmeasured value is the string `unknown`, never 0.
`cost.known_usd` is a lower bound. `accepted` is `true`, `false` or `unknown`.
The format reference is `docs/reference/tc-run-result-format.md`, which lands
with #14139.

Requested by the owner: host cost and inference cost are always shown apart,
with an all-in total.
Proposed: each figure is marked `measured`, `estimated` or `unknown`, and a
total with an unknown part is shown as a lower bound.
[Record](decisions/2026-12-24-host-cost-apart-from-inference.md).
Follow-up: [#14198](https://github.com/bobmatnyc/trusty-tools/issues/14198).

Compute prices are public list prices, not measured run costs:

| Item | USD per hour |
|---|---|
| `m7i.large` | 0.1008 |
| `m7i.2xlarge`, the later cloud VM | 0.4032 |

The worst case for one proof run on EC2 was put at 3.06 USD on `m7i.large`
(estimate: 3.00 model cap plus 0.06 compute). The figure does not cover
`m7i.2xlarge`.

## Live proof

The first proof runs on a Linux build machine with real Ergo responses, before
any EC2 instance.
It covers one public repository. Free checks with a mock model run first.
Simulated responses do not count as acceptance. The proof passes when:

1. One command starts the run. A follow-up steers it, and it can be stopped.
2. Evidence shows the checkout, delegation to the coder, the steering taking
   effect, tests run, and a retained patch.
3. Tokens and cost are reported per role, with wall time for the start, model
   and test phases.
4. The container is gone, the session credentials have expired, and Terraform
   has destroyed the temporary resources.

## Open

- **Templates.** Whether they are to reach the micro coder too, and whether teams commit
  them. [Questions](decisions/2026-12-24-session-templates.md#open-questions).
- **Cost.** What counts as measured, the build machine's local cost, the scope
  of the cap, and EKS shared cost.
  [Questions](decisions/2026-12-24-host-cost-apart-from-inference.md#open-questions).
- **Claude Code terms.** Copying the user's own long-lived token is not settled
  and is treated as not allowed until Anthropic answers.
- **EKS on demand.** One Job per session, records outside the container, workers
  scale to zero, idle node time measured.
- **File-only workspaces.** A worker holds only the files it edits.
- **Container size.** To be measured on the live run. 0.5 vCPU / 1 GiB and
  0.25 vCPU / 512 MiB are to be tried by replay only.
- **Lambda offload.** An eventual to-do. No Lambda work now.
- **VM image and launch template.** Proposed for after a passing proof. Not
  decided.
- **Private repositories.** The proof uses a public repository. Repository
  credentials for private ones are not decided.
- **Signer on the later cloud VM.** The placement above covers the live proof
  on the build machine. Where the signer runs for a cloud VM is not decided.
- **Cloud-side shutdown.** How the later VM enforces its deadline if the driver
  is gone is not settled under the Terraform design.
