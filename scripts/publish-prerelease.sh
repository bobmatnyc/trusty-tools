#!/usr/bin/env bash
#
# publish-prerelease.sh — publish one pre-release with all its files, or leave a
# draft and fail (#13797).
#
# Why: releases in this repository are immutable once published.
#   softprops/action-gh-release publishes a pre-release BEFORE it uploads, so
#   trusty-mpm-v2.0.0-rc.2 became a published release with 0 files that nobody
#   can repair. Stable releases still use that action, which drafts them first.
# What: `check` reads the release state of $TAG and writes nothing. `publish`
#   runs the same check, then: create the draft (or take over the one an earlier
#   attempt left) -> upload -> compare the uploaded files with the build matrix
#   -> publish with prerelease=true, make_latest=false -> read the result back.
#   Every unreadable answer is a failure. Nothing here deletes a release.
#   EVERY matrix leg is expected, best-effort ones too: a missing file can never
#   be added after the publish.
# Env: GH_TOKEN (read by gh, never printed), GH_REPO (owner/repo), TAG. For
#   `publish` also TITLE, NOTES_FILE, ASSETS_DIR, and MATRIX (the setup job's
#   build-matrix JSON).
# Exit: 0 done; 1 refused or failed (the error says what state is left); 2 usage.
# Test: scripts/publish-prerelease-selftest.sh (stub gh, no network).

set -euo pipefail

die() { echo "::error::$*" >&2; exit 1; }

MODE="${1:-}"
case "${MODE}" in
  check) ;;
  publish) : "${TITLE:?}" "${NOTES_FILE:?}" "${ASSETS_DIR:?}" "${MATRIX:?}" ;;
  *) echo "usage: publish-prerelease.sh check|publish" >&2; exit 2 ;;
esac
: "${GH_REPO:?}" "${TAG:?}"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/publish-prerelease.XXXXXX")"
trap 'rm -rf "${WORK}"' EXIT
API="repos/${GH_REPO}"
DRAFT_ID=""

# Print the HTTP status of one GET and leave its body in ${WORK}/body.json. On an
# HTTP error gh exits 1 but still writes the error body to stdout, so the status
# line decides and the body is never mistaken for an answer.
http_get() {
  local raw="${WORK}/raw"
  gh api --include "${API}/$1" > "${raw}" 2> "${WORK}/err" || true
  tr -d '\r' < "${raw}" | sed '1,/^$/d' > "${WORK}/body.json"
  awk 'NR == 1 { print $2; exit }' "${raw}"
}

# Find the state of ${TAG}; sets DRAFT_ID when one draft exists.
check_state() {
  local status count
  status="$(http_get "git/ref/tags/${TAG}")"
  # Publishing a draft whose tag is absent would create the tag.
  [ "${status}" = 200 ] \
    || die "Tag '${TAG}' cannot be read (HTTP '${status:-none}'). Nothing was created or uploaded."

  status="$(http_get "releases/tags/${TAG}")"
  case "${status}" in
    404) echo "No published release for '${TAG}' (HTTP 404), as expected." ;;
    200)
      count="$(jq -r '.assets | length' "${WORK}/body.json" 2> /dev/null || true)"
      [[ "${count}" =~ ^[0-9]+$ ]] \
        || die "Release '${TAG}' is published, but its file count is not a number. Nothing was uploaded."
      die "Release '${TAG}' is already published with ${count} file(s). Published releases are immutable: files cannot be added, and deleting the release burns the tag name. Nothing was uploaded. If it is incomplete, cut a new version." ;;
    *) die "Cannot read the release for '${TAG}' (HTTP '${status:-none}'); only 404 means 'no release yet'. Nothing was created or uploaded." ;;
  esac

  # The by-tag endpoint never returns a draft, so drafts come from the list. Its
  # success also proves the 404 above was not a permission answer.
  gh api --paginate --slurp "${API}/releases?per_page=100" > "${WORK}/releases.json" 2> "${WORK}/err" \
    || die "Cannot list releases, so a draft for '${TAG}' cannot be ruled out: $(head -n1 "${WORK}/err"). Nothing was created or uploaded."
  jq -r --arg tag "${TAG}" '[.[][] | select(.tag_name == $tag)]
      | (map(select(.draft | not)) | length), (map(select(.draft)) | length), (map(select(.draft))[0].id // "")' \
    "${WORK}/releases.json" > "${WORK}/state" 2> /dev/null \
    || die "The release list is unreadable. Nothing was created or uploaded."
  local published drafts
  { read -r published; read -r drafts; read -r DRAFT_ID; } < "${WORK}/state" \
    || die "The release list is unreadable. Nothing was created or uploaded."
  [ "${published}" = 0 ] || die "Release '${TAG}' is already published (release list). Nothing was uploaded."
  case "${drafts}" in
    0) echo "No draft for '${TAG}'." ;;
    1) echo "Draft ${DRAFT_ID} for '${TAG}' exists from an earlier attempt." ;;
    *) die "${drafts} drafts exist for '${TAG}'. Delete the wrong ones by hand, then rerun this job. Nothing was uploaded." ;;
  esac
}

# Write "<name>\t<size>\t<sha256>" per expected file to ${WORK}/want. The names
# come from the matrix; the directory must hold exactly those.
expected_files() {
  jq -er '.include[] | [.crate, .version, .asset_suffix]
      | if all(type == "string" and length > 0) then join("-") else error("bad matrix leg") end
      | "\(.).tar.gz", "\(.).tar.gz.sha256"' <<< "${MATRIX}" 2> /dev/null | LC_ALL=C sort > "${WORK}/names" \
    || die "The build matrix is unreadable, so the expected files are unknown. Nothing was created."
  [ -s "${WORK}/names" ] || die "The build matrix names no file. Nothing was created."
  find "${ASSETS_DIR}" -type f -exec basename {} \; | LC_ALL=C sort > "${WORK}/built"
  diff -u "${WORK}/names" "${WORK}/built" > "${WORK}/diff" \
    || { cat "${WORK}/diff"; die "The built files differ from the build matrix (- expected, + built). Nothing was created."; }
  local name path sum
  while IFS= read -r name; do
    path="$(find "${ASSETS_DIR}" -type f -name "${name}")"
    if command -v sha256sum > /dev/null; then sum="$(sha256sum "${path}")"; else sum="$(shasum -a 256 "${path}")"; fi
    printf '%s\t%s\t%s\n' "${name}" "$(wc -c < "${path}" | tr -d ' ')" "${sum%% *}"
  done < "${WORK}/names" > "${WORK}/want"
}

# Write "<name>\t<size>\t<sha256>\t<state>\t<id>" per file of release $1 to
# ${WORK}/have. `-` marks a digest GitHub did not report.
list_assets() {
  gh api --paginate --slurp "${API}/releases/$1/assets?per_page=100" > "${WORK}/assets.json" 2> "${WORK}/err" \
    || return 1
  jq -r '.[][] | [.name, .size, ((.digest // "-") | ltrimstr("sha256:")), .state, .id] | @tsv' \
    "${WORK}/assets.json" 2> /dev/null | LC_ALL=C sort > "${WORK}/have"
}

# True when ${WORK}/have is exactly ${WORK}/want, every file fully uploaded.
assets_match() {
  awk -F'\t' '
    NR == FNR { size[$1] = $2; sum[$1] = $3; want++; next }
    { got++ }
    !($1 in size)            { print "unexpected file: " $1; bad = 1; next }
    $4 != "uploaded"         { print "not fully uploaded (" $4 "): " $1; bad = 1 }
    $2 != size[$1]           { print "size " $2 ", want " size[$1] ": " $1; bad = 1 }
    $3 != "-" && $3 != sum[$1] { print "sha256 differs: " $1; bad = 1 }
    { seen[$1]++ }
    END {
      for (n in size) if (seen[n] != 1) { print "present " seen[n] + 0 " times: " n; bad = 1 }
      print got + 0 " of " want + 0 " expected files are in the release"
      exit (bad || got != want)
    }' "${WORK}/want" "${WORK}/have"
}

check_state
[ "${MODE}" = publish ] || exit 0
expected_files

# One payload for the draft and for the publish, so a taken-over draft ends with
# the same title and notes as a new one.
jq -n --arg tag "${TAG}" --arg title "${TITLE}" --rawfile notes "${NOTES_FILE}" \
  '{tag_name: $tag, name: $title, body: $notes, draft: true, prerelease: true, make_latest: "false"}' \
  > "${WORK}/draft.json"

if [ -z "${DRAFT_ID}" ]; then
  gh api --method POST "${API}/releases" --input "${WORK}/draft.json" > "${WORK}/release.json" 2> "${WORK}/err" \
    || die "Creating the draft for '${TAG}' failed: $(head -n1 "${WORK}/err"). Nothing was published."
else
  gh api "${API}/releases/${DRAFT_ID}" > "${WORK}/release.json" 2> "${WORK}/err" \
    || die "Draft ${DRAFT_ID} cannot be read: $(head -n1 "${WORK}/err"). Nothing was published."
fi
jq -r '(.id | tostring), (.draft | tostring), (.upload_url | sub("\\{.*$"; ""))' \
  "${WORK}/release.json" > "${WORK}/state" 2> /dev/null || die "The draft for '${TAG}' is unreadable. Nothing was published."
{ read -r DRAFT_ID; read -r is_draft; read -r upload_url; } < "${WORK}/state"
[[ "${DRAFT_ID}" =~ ^[0-9]+$ ]] || die "The draft for '${TAG}' has no numeric id. Nothing was published."
[ "${is_draft}" = true ] || die "Release ${DRAFT_ID} for '${TAG}' is not a draft. Nothing was uploaded."
LEFT="Draft ${DRAFT_ID} stays unpublished; rerun this job to continue from it."

list_assets "${DRAFT_ID}" || die "The files of draft ${DRAFT_ID} cannot be read. ${LEFT}"
cp "${WORK}/have" "${WORK}/before"
while IFS=$'\t' read -r name size sum; do
  old="$(awk -F'\t' -v n="${name}" '$1 == n' "${WORK}/before")"
  if [ -n "${old}" ]; then
    IFS=$'\t' read -r _ old_size old_sum old_state old_id <<< "${old}"
    # A missing digest is not proof of equal content, so replace that file.
    if [ "${old_state}/${old_size}/${old_sum}" = "uploaded/${size}/${sum}" ]; then
      echo "Already uploaded: ${name}"
      continue
    fi
    gh api --method DELETE "${API}/releases/assets/${old_id}" > /dev/null 2> "${WORK}/err" \
      || die "Removing the outdated ${name} from the draft failed: $(head -n1 "${WORK}/err"). ${LEFT}"
  fi
  path="$(find "${ASSETS_DIR}" -type f -name "${name}")"
  gh api --method POST "${upload_url}?name=$(jq -rn --arg n "${name}" '$n | @uri')" \
    --header "Content-Type: application/octet-stream" --input "${path}" > /dev/null 2> "${WORK}/err" \
    || die "Uploading ${name} failed: $(head -n1 "${WORK}/err"). ${LEFT}"
  echo "Uploaded: ${name}"
done < "${WORK}/want"

list_assets "${DRAFT_ID}" || die "The uploaded files cannot be read back. ${LEFT}"
assets_match || die "The uploaded files differ from the build matrix. ${LEFT}"

# The read-back decides, not this exit status: a PATCH can time out and still
# have published.
jq '.draft = false' "${WORK}/draft.json" > "${WORK}/publish.json"
gh api --method PATCH "${API}/releases/${DRAFT_ID}" --input "${WORK}/publish.json" > /dev/null 2> "${WORK}/err" \
  || echo "::warning::The publish call failed: $(head -n1 "${WORK}/err")"
status="$(http_get "releases/${DRAFT_ID}")"
[ "${status}" = 200 ] \
  || die "The release state after the publish call is unknown (HTTP '${status:-none}'). All files are in release ${DRAFT_ID}; look at it before a rerun."
result="$(jq -r '"\(.draft)/\(.prerelease)"' "${WORK}/body.json" 2> /dev/null || true)"
case "${result}" in
  false/true) ;;
  true/*) die "Publishing '${TAG}' failed. ${LEFT}" ;;
  *) die "Release ${DRAFT_ID} reads draft/prerelease = '${result}' after the publish call, want 'false/true'." ;;
esac
list_assets "${DRAFT_ID}" || die "Release ${DRAFT_ID} is published, but its files cannot be read back."
assets_match || die "Release ${DRAFT_ID} is published and its files differ from the build matrix."
echo "Published pre-release '${TAG}' (release ${DRAFT_ID})."
