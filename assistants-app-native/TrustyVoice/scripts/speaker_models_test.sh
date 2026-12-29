#!/usr/bin/env bash
# Why: speaker_models.sh changes files on the disk of the user and must never touch one that is not its own.
# What: runs a copy of it on a list of two tiny files, with a stand-in for curl and without a network. Exit 0 only
#   when every case holds.
# Test: run scripts/speaker_models_test.sh
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRATCH=/private/tmp/trusty-voice-speaker-models-test
mkdir "${SCRATCH}" || { echo "error: remove ${SCRATCH} first; another run made it" >&2; exit 2; }
trap 'rm -rf /private/tmp/trusty-voice-speaker-models-test' EXIT

APP="${SCRATCH}/app"
MODELS="${APP}/SpeakerModels"
FAILED=0
mkdir -p "${APP}/scripts" "${SCRATCH}/bin" "${SCRATCH}/good/part.mlmodelc"
cp "${HERE}/speaker_models.sh" "${APP}/scripts/"
echo "good weights" > "${SCRATCH}/good/part.mlmodelc/weight.bin"
echo "good parameters" > "${SCRATCH}/good/parameters.json"
(cd "${SCRATCH}/good" && shasum -a 256 parameters.json part.mlmodelc/weight.bin) > "${APP}/SpeakerModels.sha256"

cat > "${SCRATCH}/bin/curl" <<'END'
#!/usr/bin/env bash
# Gives the good file for the path at the end of the address, and notes the call.
while [ $# -gt 0 ]; do
  if [ "$1" = -o ]; then target="$2"; fi
  address="$1"
  shift
done
echo "${address}" >> /private/tmp/trusty-voice-speaker-models-test/downloads
mkdir -p "$(dirname "${target}")"
cp "/private/tmp/trusty-voice-speaker-models-test/good/${address#*/resolve/*/}" "${target}"
END
chmod 755 "${SCRATCH}/bin/curl"

# Runs the command $1; leaves its exit code in CODE and its text in OUTPUT.
run() {
  OUTPUT="$(PATH="${SCRATCH}/bin:/usr/bin:/bin" bash "${APP}/scripts/speaker_models.sh" "$1" 2>&1)"
  CODE=$?
}

# expect <what must be true> <command...>
expect() {
  local what="$1"
  shift
  if "$@"; then echo "ok:     ${what}"; else echo "FAILED: ${what}"; FAILED=1; fi
}
names() { grep -qxF -- "$1" <<< "${OUTPUT}"; }
contains() { [ "$(cat "$1")" = "$2" ]; }
downloads() { [ "$(cat "${SCRATCH}/downloads" 2>/dev/null | wc -l)" -eq "$1" ]; }

# A new start: nothing in the place for the models, no download noted.
reset() {
  rm -rf /private/tmp/trusty-voice-speaker-models-test/app/SpeakerModels
  rm -f /private/tmp/trusty-voice-speaker-models-test/downloads
}

echo "== an ordinary fetch"
reset
run fetch
expect "fetch gives 0" [ "${CODE}" -eq 0 ]
expect "it gets both files" downloads 2
run check
expect "check gives 0" [ "${CODE}" -eq 0 ]

echo "== a file of someone else, and a damaged model"
reset
cp -R "${SCRATCH}/good" "${MODELS}"
echo "damaged" > "${MODELS}/parameters.json"
echo "mine" > "${MODELS}/my-notes.txt"
for command in check fetch; do
  run "${command}"
  expect "${command} fails" [ "${CODE}" -ne 0 ]
  expect "${command} names my-notes.txt" names my-notes.txt
done
expect "my-notes.txt is there" contains "${MODELS}/my-notes.txt" mine
expect "nothing else changed" contains "${MODELS}/parameters.json" damaged
expect "nothing was downloaded" downloads 0

echo "== SpeakerModels is a link to a folder of someone else"
reset
mkdir "${SCRATCH}/foreign"
echo "mine" > "${SCRATCH}/foreign/parameters.json"
ln -s "${SCRATCH}/foreign" "${MODELS}"
for command in check fetch; do
  run "${command}"
  expect "${command} fails" [ "${CODE}" -ne 0 ]
  expect "${command} names the link" names "${MODELS}"
done
expect "the foreign parameters.json is unchanged" contains "${SCRATCH}/foreign/parameters.json" mine
expect "nothing was added there" [ "$(ls "${SCRATCH}/foreign")" = parameters.json ]
expect "the link is still there" [ -L "${MODELS}" ]
expect "nothing was downloaded" downloads 0

echo "== empty folders of someone else among correct models"
reset
cp -R "${SCRATCH}/good" "${MODELS}"
mkdir "${MODELS}/my folder" "${MODELS}/part.mlmodelc/inner"
for command in check fetch; do
  run "${command}"
  expect "${command} fails" [ "${CODE}" -ne 0 ]
  expect "${command} names 'my folder'" names "my folder"
  expect "${command} names part.mlmodelc/inner" names part.mlmodelc/inner
done
expect "both folders are there" [ -d "${MODELS}/my folder" -a -d "${MODELS}/part.mlmodelc/inner" ]

if [ "${FAILED}" -ne 0 ]; then echo "RESULT: FAILED"; exit 1; fi
echo "RESULT: all cases hold"
