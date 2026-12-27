# Rule gate: `tm rules check`

The gate refuses to promote a change of a business rule that has no signed approval. It runs the rule code of a signed baseline commit and of a candidate commit on the same inputs, and compares the results.

The project needs a pin, and every changed rule file needs a signed approval that names it exactly. See "Exact approvals". The one exception is a return to the exact version before the present one. See "Exact rollback". Without a pin the command is an error (exit 2). With `--results-only` a project without a pin is judged by results alone, so a change that no example shows passes.

It uses no model, no daemon and no network.

## What it does not do

- **It is not a sandbox.** The adapter runs candidate code with your user rights. That code can read the policy folder, the examples and your files, and it can print false results. It can also write and delete files, the policy folder and the record included, use the network, and find your real home folder.
- **Candidate code can keep running.** The gate ends the adapter's process group, also when SIGINT (Ctrl-C), SIGTERM or SIGHUP stops the check. A child that starts its own process group escapes, and it can write a record later. When `tm` itself is killed by SIGKILL or another signal such as SIGQUIT, or crashes, the adapter keeps running without a time limit, can write a record later, and its temporary folder stays. After a crash of the host the folder stays. Code that keeps running can also affect a later check: it can change the signer list, the object store and the programs the gate uses.
- **A record alone proves nothing.** Decide on the exit code of the command, never on `admission.json` alone.
- **It protects nothing against an agent of the same user.** Such an agent can edit the signer list, set `HOME`, run a different binary, or skip the command.
- With `--results-only` it judges only the inputs in the examples and scenarios.
- It does not show that the artifact was built from the candidate. The record is not signed.
- With `--results-only`, an older signed ruleset that has not expired can be put back. With a pin only the rulesets whose digests the pin names are valid: the present one, and that of the previous version for an exact rollback.
- It trusts the repository's object store. Git does not compare a stored object with its id when it reads it, and the gate does not either. With a forged object store, a pass can name a commit whose real content was never judged. Run `git fsck` first when you do not trust the store. Its result holds only until candidate code runs again.

## Command

Run it inside the candidate's repository:

```bash
tm rules check --project <slug> --policy <dir> --candidate <commit> [--artifact <file>] [--results-only]
```

| Exit | Meaning | Output |
|---|---|---|
| 0 | Pass | `PASS signer=SHA256:... candidate=<commit> artifact=<sha256 or none> mode=...` on stdout, and `<policy>/admission.json` |
| 1 | Refused | One `REFUSE check <n>: ...` line per finding on stderr |
| 2 | The check could not run | `ERROR: ...` on stderr |

Any other exit code is not a pass. The command removes an old `admission.json` before it does anything else and again after a refusal or an error. A pass that cannot be printed is an error. Control characters in file names and messages are printed as escapes such as `\n`. A command line that does not parse also exits 2, but it names no policy folder, so nothing is removed.

The line ends with one of these. The record has the same `mode`.

```
mode=exact approval=<sha256 or none> approval_signer=<SHA256:... or none>
mode=rollback previous=<commit>
mode=results-only
```

`signer=` is the key that signed the ruleset, `approval_signer=` the key that signed the approval. A rollback also prints one `NOTE: ...` line on stderr.

SIGINT, SIGTERM or SIGHUP stops the check: the running program and its process group are killed, the temporary folder and `admission.json` are removed, and the exit code is 2, or 1 when a refusal was already found. `PASS` can already be on stdout then; the exit code decides. If the clean-up does not end within 30 seconds, `tm` exits 2 without a message and the folder can stay. A signal that the caller had set to be ignored, for example with `nohup`, stays ignored.

**A caller must compare the printed fingerprint with the fingerprint of the approver's key, which it keeps itself.** With `--results-only` that is the signer's key. `mode=exact` or `approval=` alone is not enough: whoever can write the host folder can name another key.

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

Give each key one plain name and `namespaces="trusty-rules"`. Do not use `cert-authority`: it accepts every key that authority signs. The gate reads no revocation list; to revoke a key, delete its line.

`rules.toml`, the signature, the signer list, the policy files and the artifact must be regular files.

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

The gate stops at the first check that fails and lists its findings, with one exception: an unchanged symlink or submodule is looked for only after check 4 has passed, and only the first one is listed, as check 3.

| Check | Refuses |
|---|---|
| 1 | A missing or wrong signature, an expired or malformed ruleset, another project, an adapter or scenario file that does not match or is not listed |
| 2 | Two results for one input, a repeated rule id, a replaced rule that is still present |
| 3 | A candidate that does not descend from the baseline, a changed path in no surface, a symlink or a submodule in either tree, a path that is a locked path, or would be in a locked surface, in another spelling (upper and lower case, Unicode form, invisible characters), a tree that names one path twice, a changed `.gitattributes` without a surface for exactly that path |
| 4 | A changed locked path, with `--results-only` |
| 5 | A signed example whose result is not the expected one |
| 6 | A result that differs from the baseline and has no signed example, a `head` that is not the candidate, or a result that an exempt path changes, in the baseline or in the candidate |
| 7, 8 | See "Exact approvals" |

Renames are not followed: the old path and the new path are both judged.

A `.gitattributes` file can change what a checkout or an archive contains, and the gate does not see that. To accept such a change, add a surface whose glob is that path, for example `src/.gitattributes`.

A symlink or submodule in an exempt path is refused in both trees, because the gate cannot run with it. This also holds when it is unchanged.

The gate runs no program that the repository's git config names. A repository, or a linked worktree's main repository, that belongs to another user is a tool error (exit 2).

## Exact approvals

The comparison of results sees only the inputs somebody wrote down. In a project with a pin the gate does not judge whether a change matters: every byte, mode, version and scope that differs in a locked path needs the approver's signature under a text that names it. A pure clean-up of a rule file needs one too.

### The pin

`~/.trusty-mpm/rules/<project>/pin.toml`, beside `allowed_signers`. Both must be outside the repository and the policy folder.

```toml
format = "trusty-rules-pin/1"
project = "parcels"
repository = { name = "parcels-engine", first_commit = "<full commit id>" }
baseline = "<full commit id>"
ruleset = "<sha256 of rules.toml>"
approver = "rules-signer"
approver_fingerprint = "SHA256:<43 characters>"
previous = { commit = "<full commit id>", ruleset = "<sha256 of its rules.toml>" }
register = "rules/register.toml"
surfaces = [
  { glob = "src/**", mode = "locked" },
  { glob = "rules/**", mode = "locked" },
  { glob = "tests/**", mode = "exempt" },
]
```

- Without a pin the check exits 2. With a pin, `--results-only` and a `trusty-rules/1` ruleset are refused. A `trusty-rules-exact/1` ruleset is refused with `--results-only`.
- `ruleset` is the output of `shasum -a 256 rules.toml`. Any other ruleset is refused, also an older one that the approver signed for the same baseline.
- The location check covers only the work tree the command runs in, so do not keep the pin or the list in another work tree of the repository.
- `first_commit` is the output of `git rev-list --first-parent --max-parents=0 <baseline>`. A shallow clone shows another one and is refused.
- `approver` is one name in `allowed_signers`. A key with another name is refused although its signature is valid.
- `approver_fingerprint` is required. It is the second word that `ssh-keygen -lf <key>.pub` prints. This one key must sign the ruleset and the approval. Another key is refused, also when the signer list gives it the same name. A missing field or a text of another form is an error (exit 2). The gate reads no private key.
- `previous` is optional and names one version. See "Exact rollback". A commit that the repository does not have, that is the baseline itself, or that is not an ancestor of the baseline is an error (exit 2) for every check.
- `surfaces` allows `locked` and `exempt`. `driven` is an error, because examples alone would judge it. The register must be locked.
- An exempt surface is a statement that the path holds no rule. Give every rule, default and setting a locked path.
- An exempt surface around a locked folder, such as `src/**` around `src/rules/**`, does not open another spelling of that folder: `src/Rules/new.sh` is refused (check 3), also when the locked folder is still empty.
- A locked glob has plain names, `*`, `**` and `{a,b}`. A `?`, a class such as `[A-Z]` or an escape is an error, because it cannot be compared with other spellings.
- A rename of a locked file that changes only upper and lower case needs two promotions: first to a different name, then to the new one.

**What moves the pin:** a person who can write the pin file changes `baseline` to the promoted commit and `ruleset` to the digest of the new signed ruleset, after the promotion. For a change of a signed result the same person changes `ruleset` before the check, because that ruleset has the new example. The same person sets `previous` to the commit and the ruleset that were pinned until then, or leaves it out. Nothing else moves the pin. No `tm` command writes this file. Until then an approval holds for its one candidate and can be checked again; afterwards it names an old baseline and is refused.

### The ruleset

`rules.toml` has the same fields with `format = "trusty-rules-exact/1"`. Its `baseline` and `surfaces` must equal the pin's and the approver must sign it, so sign a new one after each promotion. Keep the policy folder of the version before: a rollback needs it.

### The register

A file in the repository, itself locked:

```toml
format = "trusty-rules-register/1"
repository = "parcels-engine"

[[rules]]
id = "R-1"
version = 2
scope = "standard parcels"
files = ["src/surcharge.sh"]
```

- Every locked file except the register belongs to at least one rule. Defaults and settings are entries too. `files` has exact paths, no patterns.
- When a file, the file list or the scope of a rule changes, its `version` must go up. When rules share a file, all of them change with it: no tool can show which one was meant.
- The gate compares `scope` as text. It does not judge whether the code has that scope; the approver does.

### The approval

`<policy>/approval.toml` and `approval.toml.sig`. Print it inside the repository:

```bash
tm rules approval-text --project <slug> --candidate <commit> > approval.toml
```

The command prints one `CHANGE` line per rule and path on stderr, with old and new. It signs nothing, reads no key and runs no candidate code. When no rule changed it exits 2, because there is nothing to sign. The same three signals stop it as they stop the check. Text can already be on stdout then: sign it only after exit code 0.

```toml
format = "trusty-rules-approval/1"
project = "parcels"
approver = "rules-signer"
baseline = "<full commit id>"
candidate = "<full commit id>"

[repository]
name = "parcels-engine"
first_commit = "<full commit id>"

[[changes]]
rule = "(register)"
path = "rules/register.toml"

[changes.old]
mode = "100644"
sha256 = "<sha256>"

[changes.new]
mode = "100644"
sha256 = "<sha256>"

[[changes]]
rule = "R-1"
path = "src/surcharge.sh"

[changes.old]
version = 1
scope = "standard parcels"
mode = "100644"
sha256 = "<sha256>"

[changes.new]
version = 2
scope = "standard parcels"
mode = "100644"
sha256 = "<sha256>"
```

The signed file must be byte for byte what the command prints. An added comment, blank line or other layout is refused. Characters that a person cannot see are printed as escapes; in a scope or a locked path they are refused.

A missing `old` means the rule did not own the file before; a missing `new` means it does not own it now. A renamed file has one entry for each path.

A digest shows that content differs, not what it means. The approver also reads the change itself, with a command that follows no replace ref, external program, text conversion or rename:

```bash
git --no-replace-objects diff --no-ext-diff --no-textconv --no-renames --text <baseline> <candidate>
```

Then sign as below, with `approval.toml` in place of `rules.toml`. The approval holds for that commit id only: a squash, a rebase or a merge commit has another id and needs its own approval.

### Exact rollback

A return to the exact version that was pinned directly before the present one needs no new approval. That holds only for the commit that `previous` names in the pin. Without `previous` there is no rollback.

1. Make a commit on top of the present baseline that puts every protected file back, for example with `git revert`. The register goes back too, with its versions.
2. Run `tm rules check` with the policy folder of the previous version. Its `rules.toml` must have the digest that `previous` names. That digest is what asks for a rollback; there is no flag.
3. Tell the approver. The command contacts nobody.

The check passes when all of this is true:

- The approver's key signed that ruleset, it has not expired, and its `baseline` is the previous commit.
- The candidate descends from the pinned baseline.
- The protected files of the candidate are those of the previous commit: the same paths, bytes and modes, the register included. The surfaces are those of the present pin. A path of the previous commit in no surface is refused.
- Every example of that ruleset has its signed result, and no result differs from the previous commit. The adapter runs use the previous commit in place of the baseline. `head` does not count.
- The policy folder has no `approval.toml`. One that is there is refused, because the check would not judge it.

Exempt paths can change as in any other check.

```
PASS signer=SHA256:... candidate=<commit> artifact=none mode=rollback previous=<commit>
NOTE: rollback to <commit> without a new approval. Tell the approver rules-signer: this command tells nobody.
```

The record has `mode` `rollback`, the pinned `baseline`, and `rollback` with `previous`, `tell_approver` and the `changes` from the baseline to the candidate. The baseline side of `results` is the previous commit.

A partial rollback, one other byte or mode, a missing or extra file, a second change, or an older version is refused with one line that says `not an exact rollback to the previous version`. Such a change needs the present ruleset, higher versions in the register and an approval. With the present ruleset, an exact rollback is refused too, and the last line names the ruleset to use.

**After a rollback is promoted,** the pin moves as after any promotion: `baseline` is the rollback commit, and `ruleset` is a new signed ruleset with that baseline and the examples of the version that is back. `previous` can name the version that was rolled back, which then can return without a new approval. Leave `previous` out when it must not. The approval that once brought that version stays refused, because it names an older baseline.

Take the ruleset that was pinned after the previous version was promoted, not the one that was pinned for the change away from it. That one also has the previous commit as `baseline`, but its examples have the new results, so check 5 refuses.

### Checks with a pin

| Check | Refuses |
|---|---|
| 1 | Also: a ruleset with another format, signer, key, baseline or surface than the pin, a repository with another first commit |
| 3 | Also: any path of either commit in no surface |
| 7 | A missing or malformed register, a register for another repository, a repeated id, a locked file without a rule, a listed file that is not locked, a changed rule whose version did not go up |
| 8 | A rule change without an approval; an approval that is unsigned, edited, signed by another key than the approver's, of another format, or for another project, repository, baseline or candidate; a change it does not name, names twice, names differently, or names although it is not there; a text that is not byte for byte the printed one. With the ruleset of the previous version: a candidate that is not an exact rollback, or an `approval.toml` |

The order is 1, 2, 3, 7, 8, 5, 6. No candidate code runs before check 8 has passed. Checks 5 and 6 can still refuse an approved change, so a change of a signed result also needs a ruleset with the new example and `head`.

A change of exempt paths needs no approval. An `approval.toml` that is in the policy folder must fit all the same, so remove a used one.

A pass prints `mode=exact approval=<sha256> approval_signer=<fingerprint>` at the end of the `PASS` line, with `none` for both when no rule changed. The record has format `trusty-rules-record/2` and lists the changes; `approval.signer_fingerprint` is the key that signed the approval.

### What a pin does not protect against

- **Someone who can write the host folder can still do everything:** put their own key in the signer list, name it and its fingerprint as approver, and pin any baseline, ruleset, previous version and surfaces. The check then passes with `mode=exact`. Only a caller that knows the approver's fingerprint from elsewhere sees it.
- An agent of the same user can write that folder. It can also skip the command or change the `tm` binary. Nothing runs this check by itself. It needs a place that agents cannot change, for example a required check before the merge and again before the deployment, with the pin and the list held by an administrator.
- When the pin file is deleted and an old signed `trusty-rules/1` ruleset is put back, a caller that passes `--results-only` gets a pass with `mode=results-only`. A caller that needs exact approvals never passes that flag.
- Rule code in an exempt path is found only when an example shows it.
- The approver can sign a change without reading it.
- The gate cannot know which version was pinned or approved before. It believes `previous`, and checks only that the commit is an ancestor of the baseline.
- Nobody is told of a rollback unless a person or the caller does it.
- A rule that lives outside the repository, for example in a database or an environment variable, is not seen.
- A rule id that was removed can be used again later for another rule.

## Adapter

The gate starts `adapter_command` for the baseline, then for the candidate, both without the exempt paths. Then it runs the baseline again with its exempt paths, and the candidate again with its own. Every result must stay the same. A commit without exempt paths gets no second run, so there are two to four runs. A check can take four times the limit below, about eight minutes, plus the time for git. Each run has its own temporary folder with mode 0700.

- The working directory holds a copy of `adapter/`.
- The last argument is the absolute path of the commit's files.
- Stdin has one line per input: `{"id":0,"input":{"kind":"standard","weight_kg":6}}`.
- Stdout has one line per input, in any order: `{"id":0,"result":700}`. Write messages to stderr.
- The environment has only `PATH`, `HOME`, `TMPDIR`, `LC_ALL` and `TZ`.
- Its process group is killed when the adapter ends, after 120 seconds, and when SIGINT, SIGTERM or SIGHUP stops the check. A child that starts its own process group is not. Nothing is killed when `tm` itself is killed by another signal or crashes, and the limit does not work while `tm` is suspended (Ctrl-Z).
- It may print at most 16 MiB on stdout and on stderr.

A non-zero exit, a missing, repeated or extra line, or a result that is not a whole number is a tool error (exit 2).

## Additions to the first design

- `--project` picks the signer list and must equal the signed `project`. Otherwise a ruleset could choose a list that holds another key.
- Exempt paths are removed before the adapter runs. Rule code that is moved into an exempt path cannot run, so the check does not pass.
- Both commits also run with their exempt paths. Rule code that loads an exempt file only when it exists would otherwise pass here and act differently in the real checkout. If the baseline is the cause, the refusal says so: sign a ruleset with a baseline that gives the same results without its exempt paths. `changed_exempt` in the record lists the exempt paths that changed.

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
