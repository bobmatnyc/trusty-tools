# trusty-cloud temporary model role (#14140)

**Unused by the live path.** The live run signs with an existing AWS profile, `<profile>`, through
`../signer/tc_signer.py`. This module is a least-privilege role for a later run. Nothing in the live run plans,
applies, assumes or destroys it.

This module creates one IAM role for one live trusty-cloud run. The role can call one model,
Bedrock `us.amazon.ergo-1.0`, until `expires_at`. The `.tf` files name no account, profile or
region-specific ARN. The caller's sign-in supplies the account. The variables supply the principal, region and
expiry.

## What a plan shows

Data sources (read only):

- `data.aws_caller_identity.current`: the account id (`sts:GetCallerIdentity`).
- `data.aws_partition.current`: no AWS call.
- `data.aws_bedrock_inference_profile.ergo[0]`: the regions the profile routes to
  (`bedrock:GetInferenceProfile`). It is skipped when `model_regions` is set.
- `data.aws_iam_policy_document.trust` and `.invoke`: rendered locally, no AWS call.

Resources: `Plan: 2 to add, 0 to change, 0 to destroy.`

| Resource | What it is |
|---|---|
| `aws_iam_role.model` | `tc-live-<run_id>`. Trust: `sts:AssumeRole` for `trusted_principal_arn` only, and only while `aws:CurrentTime` < `expires_at`. `max_session_duration = 3600`, the minimum AWS allows. Tags: `Project=trusty-cloud`, `Task=<task>` (default `trusty-cloud-live`), `Run=<run_id>`, `ExpiresAt=<expires_at>`. |
| `aws_iam_role_policy.invoke` | Inline policy. Allow `bedrock:InvokeModel` and `bedrock:InvokeModelWithResponseStream` on `inference-profile/us.amazon.ergo-1.0` in the source region and in each routed region, and on `foundation-model/amazon.ergo-1.0` in each routed region. Deny `*` on `*` when `aws:CurrentTime` is after `expires_at`. |

The module creates nothing else: no EC2, VPC, bucket or log group. A precondition refuses a plan when
`expires_at` is in the past or more than 40 minutes after the plan time.

## Commands

The state is per run. It lives in the run dir, never in this directory. `RUN_DIR` must be an absolute path.
Profiles: `<profile>` for the read-only plan only. `tc-live` (an MFA session from `aws sts get-session-token` on
the same IAM user) for everything after the run is approved (GO): the plan made at GO, apply, assume-role, destroy and the
leftover check. No other profile is used. `trusted_principal_arn` is that IAM user's ARN: a
`get-session-token` session acts as the user, so `get-caller-identity` with `tc-live` prints it.
Environment keys take precedence over a profile, so they are unset first.

```bash
unset AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_SESSION_TOKEN AWS_PROFILE
export RUN_ID=tc-$(date -u +%Y%m%d%H%M) RUN_DIR="$HOME/tc-runs/$RUN_ID" TF=scripts/trusty-cloud/terraform
mkdir -p -m 700 "$RUN_DIR"
export TF_DATA_DIR="$RUN_DIR/tf-data"

# Init. No AWS call. It downloads the hashicorp/aws provider from the Terraform registry.
terraform -chdir=$TF init -input=false -backend-config="path=$RUN_DIR/terraform.tfstate"

# Variables. AWS call, read-only (sts:GetCallerIdentity) with tc-live, whose identity assumes the role.
# Before GO, a stand-in ARN is enough: the preparation plan only previews the resources. macOS date syntax.
cat > "$RUN_DIR/run.tfvars.json" <<EOF
{"run_id": "$RUN_ID",
 "trusted_principal_arn": "$(aws sts get-caller-identity --profile tc-live --query Arn --output text)",
 "expires_at": "$(date -u -v+35M +%Y-%m-%dT%H:%M:%SZ)",
 "aws_region": "us-east-1"}
EOF

# Plan. AWS calls, read-only. Allowed before GO, with <profile> only. At GO, plan again with AWS_PROFILE=tc-live.
AWS_PROFILE="<profile>" terraform -chdir=$TF plan -lock=false -input=false -var-file="$RUN_DIR/run.tfvars.json" -out="$RUN_DIR/tc.plan"

# Apply. AWS write: creates the role and policy. Needs GO.
AWS_PROFILE=tc-live terraform -chdir=$TF apply -input=false "$RUN_DIR/tc.plan"

# Destroy. AWS write. The expiry check is off here, so destroy still works after expires_at.
AWS_PROFILE=tc-live terraform -chdir=$TF destroy -input=false -auto-approve -var-file="$RUN_DIR/run.tfvars.json" \
  -var check_expiry_window=false
```

## Leftover check (after destroy)

```bash
terraform -chdir=$TF state list                       # no AWS call; prints nothing
aws iam get-role --profile tc-live --role-name "tc-live-$RUN_ID"        # AWS read; expect: An error occurred (NoSuchEntity)
aws resourcegroupstaggingapi get-resources --profile tc-live --region us-east-1 \
  --tag-filters Key=Run,Values="$RUN_ID" --query ResourceTagMappingList   # AWS read; expect: []
```

`get-role` is the check that decides. The tagging API may not list IAM roles, so an empty tag search alone
does not prove the role is gone.

## Open points

- `tc-live` must be a `get-session-token` session, so the trust principal is the IAM user's ARN. An
  assumed-role session would give an `assumed-role/<role>/<session>` ARN, which trusts only that one session
  name.
- `bedrock:GetInferenceProfile` must be allowed for the dev identity at plan time. If it is not, set
  `"model_regions": [...]` in the tfvars, after checking the routed regions in the Bedrock console.
- `terraform validate` was not run: `init` would download the provider, and no cached copy exists here.
  `terraform fmt -check` passes.
