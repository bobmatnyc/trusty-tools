"""tc-run: the trusty-cloud POC driver (#14140).

Why: one command on the Mac drives one trusty-cloud session on a node.
What: `cli` parses the verbs; `agent` is the per-run background process that
holds the node's JSON-RPC pipe; `nodes` knows how to reach a node; `ops`
holds finalize and teardown; `metrics` writes `metrics.json` schema 1.
Test: `scripts/trusty-cloud/tests/`.
"""
# #14140: trusty-cloud driver package.
