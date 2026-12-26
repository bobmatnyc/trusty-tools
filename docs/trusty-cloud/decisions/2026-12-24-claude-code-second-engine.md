# Evaluate Claude Code as a second engine

- **Date:** 2026-12-24
- **State:** under evaluation at the owner's request, not decided; the mechanism is proposed
- **Follow-up:** [#14199](https://github.com/bobmatnyc/trusty-tools/issues/14199)

## Decision

Under evaluation at the owner's request, not decided: whether a cloud session can run Claude Code as well as `tcode`, if the user's existing authentication can be used.

Credentials:

- Amazon Bedrock or an Anthropic API key may go through the signer, billed to the key owner and not resold or intermediated.
- A subscription sign-in may not be stored or carried by the signer. Anthropic's terms say: "developers may not collect, store, or intermediate Claude.ai credentials or session tokens" ([legal and compliance](https://code.claude.com/docs/en/legal-and-compliance), read 2026-12-24).
- Whether a private tool may copy the user's own long-lived token into the user's own container is **not settled**. It is treated as not allowed until Anthropic answers.

Proposed, not decided:

- Bedrock first, an API key second. The container holds no credential. Claude Code points at the signer (`ANTHROPIC_BEDROCK_BASE_URL` or `ANTHROPIC_BASE_URL`), and the signer signs or injects the key.
- A subscription mode, where the user signs in inside the container, is deferred. The signer could neither cap nor price it.
- The driver runs `claude -p` with `stream-json` input and output. SIGINT ends a turn and `--resume` continues a session. The signer stays the cap on spend, and the driver and signer deadline limit time.

Whether a container whose only network route is the signer restricts an authentication method, if trusty-cloud becomes a product, is also not settled.

## Reason

With Bedrock or an API key, the current placement holds: credentials stay with the signer, and the signer caps and measures spend.

| New part | Why nothing simpler works |
|---|---|
| Engine choice in the driver | The driver drives `tcode serve`. Claude Code has a different command and event stream. |
| Signer routes for Claude Code | The signer forwards only Ergo `converse` calls. Claude Code calls the `invoke` routes. |
| Claude prices and usage reading | Without them the signer cannot reserve or cap a call. |
| A wider model list | The signer signs for one model only. The 3.00 USD cap may also need to differ. |

## Alternatives

- **Anthropic's [self-hosted environments](https://code.claude.com/docs/en/self-hosted-environments).** Anthropic's documentation describes sessions that run on the customer's hosts, in public beta on Team and Enterprise plans. This is the nearest existing match. Compare it before building. We have not evaluated it.
- [Claude Code on the web](https://code.claude.com/docs/en/claude-code-on-the-web). Anthropic runs the VM. It uses subscription plan limits, so there is no dollar cap of ours, and it does not run `tcode`.
- Keep `tcode` as the only engine. It does not meet the request.

## Next check

An offline test with no network and no real credential, against a fake Bedrock. It passes if every request reaches the fake with a model and token limit the signer can price, a tool call runs, a second message steers, SIGINT stops the turn and `--resume` continues. It has not been run. It cannot confirm model access, real prices or the terms questions.

## Replaces

If adopted: the assumption that `tcode` is the only engine. The proposal would also widen the signer's one-model rule.

Nothing here is built or tested.
