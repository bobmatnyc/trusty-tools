# Rule gate: `tm rules check`

The gate refuses to promote a change of a business rule that has no signed approval. It runs the rule code of a signed baseline commit and of a candidate commit on the same inputs, and compares the results.

It uses no model, no daemon and no network.

## What it does not do

- **It is not a sandbox.** The adapter runs candidate code with your user rights. That code can read the policy folder, the examples and your files, and it can print false results.
- **It protects nothing against an agent of the same user.** Such an agent can edit the signer list, set `HOME`, run a different binary, or skip the command.
- It judges only the inputs in the examples and scenarios.
- It does not show that the artifact was built from the candidate. The record is not signed.
- An older signed ruleset that has not expired can be put back.

## Command

Run it inside the candidate's repository:

```bash
tm rules check --project <slug> --policy <dir> --candidate <commit> [--artifact <file>]
```

| Exit | Meaning | Output |
|---|---|---|
| 0 | Pass | `PASS signer=SHA256:... candidate=<commit> artifact=<sha256 or none>` on stdout, and `<policy>/admission.json` |
| 1 | Refused | One `REFUSE check <n>: ...` line per finding on stderr |
| 2 | The check could not run | `ERROR: ...` on stderr |

Any other exit code is not a pass. The command removes an old `admission.json` before it does anything else, so a refusal or an error leaves no record. A command line that does not parse also exits 2, but it names no policy folder, so nothing is removed.

Compare the printed fingerprint with the fingerprint of the signer's key.

## Policy folder

```
<policy>/rules.toml        the signed bytes
<policy>/rules.toml.sig    the OpenSSH signature
<policy>/adapter/          the adapter; every file is listed in rules.toml
<policy>/scenarios/        more inputs; every file is listed in rules.toml
<policy>/admission.json    written on a pass
```

The signer list is `~/.trusty-mpm/rules/<project>/allowed_signers`. The gate reads no other list. A list inside the repository or the policy folder is an error.

```
rules-signer namespaces="trusty-rules" ssh-ed25519 AAAA...
```

## rules.toml

```toml
format = "trusty-rules/1"
project = "parcels"
version = 1
signer = "rules-signer"
expires = "2027-01-31T00:00:00Z"
baseline = "<full commit id>"
head = "<full commit id>"
adapter_command = ["/bin/sh", "adapter/run.sh"]
adapter = { "adapter/run.sh" = "<sha256>" }
scenarios = { "scenarios/more.json" = "<sha256>" }
surfaces = [
  { glob = "src/**", mode = "driven" },
  { glob = "tables/**", mode = "locked" },
  { glob = "docs/**", mode = "exempt" },
]

[[rules]]
id = "R-1"
statement = "A heavy parcel has a surcharge."
scope = "standard parcels"
examples = [
  { input = { weight_kg = 5, kind = "standard" }, expected = 0, source = "price list" },
  { input = { weight_kg = 6, kind = "standard" }, expected = 700, source = "price list" },
]
```

- An unknown field is refused.
- `signer` is the name the signer list gives the key. `expires` has a time zone.
- `head` is the one commit whose results may differ from the baseline. Leave it out when no result may change. A candidate with unchanged results passes without it.
- `adapter_command` starts with an absolute path and names a file listed in `adapter`.
- An input is a flat table of text, whole numbers and true/false. A result is a whole number.
- `scope` is text for the signer. The gate does not evaluate it.
- `replaces = "<id>"` in a rule is optional. The replaced rule must not be in the file.
- In a glob, `*` does not cross a `/`; `**` does. When several surfaces name a path, `locked` wins over `driven`, and `driven` over `exempt`.
- A scenario file is a JSON list of inputs: `[{"weight_kg": 6, "kind": "gift"}]`.

## Checks

The gate stops at the first check that fails and lists every finding of that check.

| Check | Refuses |
|---|---|
| 1 | A missing or wrong signature, an expired or malformed ruleset, another project, an adapter or scenario file that does not match or is not listed |
| 2 | Two results for one input, a repeated rule id, a replaced rule that is still present |
| 3 | A candidate that does not descend from the baseline, a changed path in no surface, a symlink or a submodule |
| 4 | A changed locked path |
| 5 | A signed example whose result is not the expected one |
| 6 | A result that differs from the baseline and has no signed example, or a `head` that is not the candidate |

Renames are not followed: the old path and the new path are both judged.

## Adapter

The gate starts `adapter_command` twice, for the baseline and then for the candidate. Each run has its own temporary folder.

- The working directory holds a copy of `adapter/`.
- The last argument is the absolute path of the commit's files, without the exempt paths.
- Stdin has one line per input: `{"id":0,"input":{"kind":"standard","weight_kg":6}}`.
- Stdout has one line per input, in any order: `{"id":0,"result":700}`. Write messages to stderr.
- The environment has only `PATH`, `HOME`, `TMPDIR`, `LC_ALL` and `TZ`.
- After 120 seconds the adapter and its process group are killed. A child that starts its own process group is not.

A non-zero exit, a missing, repeated or extra line, or a result that is not a whole number is a tool error (exit 2).

## Additions to the first design

- `--project` picks the signer list and must equal the signed `project`. Otherwise a ruleset could choose a list that holds another key.
- Exempt paths are removed before the adapter runs. Rule code that is moved into an exempt path cannot run, so the check does not pass.

## Sign a ruleset

Make the key once, on a device that runs no agents, and give only the `.pub` line to the signer list:

```bash
ssh-keygen -t ed25519-sk -O verify-required -f <key path> -C rules-signer
```

A key of type `ed25519` with a passphrase also works. For each signature:

1. Read the changed rules, the examples, `baseline` and `head`.
2. Compare `shasum -a 256 rules.toml` with the digest you were given.
3. Sign. This writes `rules.toml.sig`:

```bash
ssh-keygen -Y sign -f <key path> -n trusty-rules rules.toml
```

After an approved change is promoted, sign a ruleset with that commit as `baseline`.
