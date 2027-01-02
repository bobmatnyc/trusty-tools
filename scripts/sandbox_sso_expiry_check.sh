#!/usr/bin/env bash
#
# sandbox_sso_expiry_check.sh — a lapsed AWS SSO sign-in through the real
# `ta ask` launcher (Db3).
#
# Why: the unit tests prove the sign-in keeper on fakes. This case proves the
#   built `ta`, run by scripts/sandbox_assistants_ask.sh exactly as a live
#   check is, answers a lapsed sign-in with "AWS sign-in needed", sends the
#   owner ONE notice for two assistants in two daemon processes, and makes no
#   model call and no AWS call.
# What: in a new sandbox (mktemp -d under /tmp) it writes an isolated AWS
#   config with one sso-session profile (placeholder start URL and a zero
#   account id), an empty 0600 credentials file, an expired token with no
#   refresh token (so no refresh is possible and nothing is sent to AWS), and
#   [aws_signin] with self_start = "notify" in <dir>/home/.trusty-agents/config.toml.
#   It seeds izzie and cto-assistant: a Bedrock `[ask] model`, a temp
#   project_dir each, and an agent config declaring the profile. It then runs
#   the launcher twice on that one sandbox, `izzie` then `cto-assistant`, each
#   with --aws-config, --aws-credentials, --aws-sso and (first run only)
#   --aws-sso-cache, so each ask is served by its own on-demand daemon. It
#   passes when:
#     - both launcher outputs hold "AWS sign-in needed";
#     - <dir>/home/.trusty-agents/aws-signin/notices.jsonl has exactly one
#       line, of kind sign_in_needed;
#     - neither instance log has a `bedrock call` line (no model call);
#     - `ta aws-sign-in status`, with the same isolated env, prints
#       `state: sign-in needed`;
#     - the token cache path is under <dir>/home and the token file is 0600.
#   No real ~/.aws file, key or token is read; the sandbox is kept and printed.
# Usage: scripts/sandbox_sso_expiry_check.sh --bin PATH
# Exit: 0 pass; 1 a check failed; 2 usage.
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail
set +x

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LAUNCHER="$SCRIPT_DIR/sandbox_assistants_ask.sh"
BIN=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --bin) [ "$#" -ge 2 ] || { echo "usage: $0 --bin PATH" >&2; exit 2; }; BIN="$2"; shift 2 ;;
    *) echo "usage: $0 --bin PATH" >&2; exit 2 ;;
  esac
done
[ -n "$BIN" ] && [ -x "$BIN" ] || { echo "usage: $0 --bin PATH (an executable ta)" >&2; exit 2; }

PROFILE=assistants
SESSION=assistants
MODEL=us.anthropic.claude-sonnet-4-6
FAILS=0
fail() { echo "sandbox_sso_expiry_check: FAIL: $*"; FAILS=$((FAILS + 1)); }

d="$(mktemp -d /tmp/ta-sso-XXXXXX)"
echo "sandbox_sso_expiry_check: sandbox $d"
mkdir -p "$d/aws" "$d/home/.trusty-agents/agents" "$d/projects/personal" "$d/projects/cto"
chmod 700 "$d/aws" "$d/home"

cat > "$d/aws/config" <<CONFIG
[profile $PROFILE]
sso_session = $SESSION
sso_account_id = 000000000000
sso_role_name = BedrockInvokeOnly
region = us-east-1

[sso-session $SESSION]
sso_start_url = https://portal.example.invalid/start
sso_region = us-east-1
sso_registration_scopes = sso:account:access
CONFIG
: > "$d/aws/credentials"
chmod 600 "$d/aws/config" "$d/aws/credentials"

# The SDK's cache file name: the SHA-1 of the session name.
if command -v shasum >/dev/null 2>&1; then
  hash="$(printf %s "$SESSION" | shasum -a 1 | cut -c1-40)"
else
  hash="$(printf %s "$SESSION" | sha1sum | cut -c1-40)"
fi
token="$d/$hash.json"
printf '{"accessToken":"expired-placeholder","expiresAt":"2000-01-01T00:00:00Z"}\n' > "$token"
chmod 600 "$token"

cat > "$d/home/.trusty-agents/config.toml" <<TOML
[aws_signin]
config_file = "$d/aws/config"
credentials_file = "$d/aws/credentials"
profile = "$PROFILE"
self_start = "notify"
TOML

seed() {
  local who="$1" project="$2" sbx_home="$d/home"
  local inst="$sbx_home/trusty-agents/$1"
  mkdir -p "$inst"
  printf 'project_dir = "%s"\n\n[ask]\nmodel = "bedrock/%s"\n' "$project" "$MODEL" > "$inst/config.toml"
  cat > "$d/home/.trusty-agents/agents/$who.toml" <<TOML
[agent]
name = "$who"
role = "agent"
model = "bedrock/$MODEL"
description = "SSO expiry case"

[llm]
temperature = 0.7
max_tokens = 1024
aws_profile = "$PROFILE"
aws_region = "us-east-1"

[system_prompt]
content = "SSO expiry case assistant."
TOML
}
seed izzie "$d/projects/personal"
seed cto-assistant "$d/projects/cto"

common=(--bin "$BIN" --dir "$d" --aws-config "$d/aws/config"
  --aws-credentials "$d/aws/credentials" --aws-sso "$PROFILE")
"$LAUNCHER" "${common[@]}" --aws-sso-cache "$token" --role personal izzie \
  "Reply with READY." > "$d/izzie.out" 2>&1 || true
"$LAUNCHER" "${common[@]}" --role cto cto-assistant \
  "Reply with READY." > "$d/cto.out" 2>&1 || true

for who in izzie cto; do
  grep -q 'AWS sign-in needed' "$d/$who.out" || fail "$who: no 'AWS sign-in needed' (see $d/$who.out)"
done
notices="$d/home/.trusty-agents/aws-signin/notices.jsonl"
if [ -f "$notices" ]; then
  n="$(grep -c . "$notices" || true)"
  [ "$n" = 1 ] || fail "want exactly one notice, got $n"
  grep -q '"kind":"sign_in_needed"' "$notices" || fail "the notice is not sign_in_needed"
else
  fail "no notice file at $notices"
fi
for who in izzie cto-assistant; do
  log="$d/data/trusty-agents/trusty-agents-$who.log"
  if [ -f "$log" ] && grep -q 'bedrock call' "$log"; then
    fail "$who: a bedrock call line in $log (a model call was made)"
  fi
done
status="$(env -i HOME="$d/home" PATH=/usr/bin:/bin TRUSTY_SANDBOX=1 \
  TRUSTY_DATA_DIR_OVERRIDE="$d/data" AWS_CONFIG_FILE="$d/aws/config" \
  AWS_SHARED_CREDENTIALS_FILE="$d/aws/credentials" "$BIN" aws-sign-in status 2>&1 || true)"
printf '%s\n' "$status" | grep -qx 'state: sign-in needed' || fail "status: $status"
cache="$d/home/.aws/sso/cache/$hash.json"
[ -f "$cache" ] || fail "no token file under the isolated home"
mode="$(stat -f %Lp "$cache" 2>/dev/null || stat -c %a "$cache" 2>/dev/null || echo unknown)"
[ "$mode" = 600 ] || fail "the token file is mode $mode, not 600"

if [ "$FAILS" -eq 0 ]; then
  echo "sandbox_sso_expiry_check: PASS (sandbox kept: $d)"
  exit 0
fi
echo "sandbox_sso_expiry_check: $FAILS check(s) failed (sandbox kept: $d)"
exit 1
