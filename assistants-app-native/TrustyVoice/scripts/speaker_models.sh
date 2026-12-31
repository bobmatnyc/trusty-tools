#!/usr/bin/env bash
# Why: the speaker models are too large for git, and the app must hold exactly the files that were reviewed.
# What: `fetch` puts the files of SpeakerModels.sha256 into SpeakerModels/, from one fixed revision. It uses no
#   network when they are there and correct. `check` only compares; the app build runs it and fails with it.
#   A wrong, missing or additional file is an error. `fetch` replaces only files that the list names: with any
#   other file or folder there, or a link instead of SpeakerModels/, it stops before it changes anything.
# Test: scripts/speaker_models_test.sh; `theBundledModelsAreTheReviewedOnes` for the files in the app.
set -euo pipefail

REPOSITORY="https://huggingface.co/FluidInference/speaker-diarization-coreml"
REVISION="df2625ac79a7ac6b65ad868fee6d80f320da4232" # pragma: allowlist secret (public)

APP="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MANIFEST="${APP}/SpeakerModels.sha256"
MODELS="${APP}/SpeakerModels"

paths() { cut -c 67- "${MANIFEST}"; }

# Prints the folders that the files of the list are in, relative to SpeakerModels/.
folders() {
  local path
  while read -r path; do
    while [[ "${path}" == */* ]]; do
      path="${path%/*}"
      echo "${path}"
    done
  done < <(paths)
}

# Prints the lines of $1 that are not in $2. Each line of $1 starts with "./".
without() {
  [ -n "$1" ] || return 0
  echo "$1" | cut -c 3- | LC_ALL=C sort | LC_ALL=C comm -13 <(echo "$2" | LC_ALL=C sort -u) -
}

# Prints what is in SpeakerModels/ and not in the list: files, links, and folders that hold no file of the list.
additional() {
  local files directories
  files="$(cd "${MODELS}" && find . ! -type d)" || return 1
  directories="$(cd "${MODELS}" && find . -mindepth 1 -type d)" || return 1
  without "${files}" "$(paths)" || return 1
  without "${directories}" "$(folders)" || return 1
}

# Ends the script when something is there that is not ours.
refuse_additional() {
  local files
  if [ -L "${MODELS}" ]; then
    # Behind a link the files belong to another folder.
    files="${MODELS}"
  elif [ -d "${MODELS}" ]; then
    files="$(additional)" || { echo "error: ${MODELS} cannot be read" >&2; exit 1; }
    [ -n "${files}" ] || return 0
  elif [ -e "${MODELS}" ]; then
    files="${MODELS}"
  else
    return 0
  fi
  echo "error: these are not speaker models, but they are in the place for them, ${MODELS}:" >&2
  echo "${files}" >&2
  echo "error: move them to another place, then run scripts/speaker_models.sh fetch in ${APP}. It never deletes them." >&2
  exit 1
}

# Compares the listed files in the directory $1. A missing one is an error too.
compare() {
  (cd "$1" && shasum -a 256 --check --strict --quiet "${MANIFEST}") >&2 || {
    echo "error: files in $1 are missing or differ from ${MANIFEST}" >&2
    return 1
  }
}

fetch() {
  refuse_additional
  if [ -d "${MODELS}" ] && compare "${MODELS}"; then
    echo "The speaker models are there and correct. Nothing was downloaded."
    return
  fi
  # Beside the target, so that a rename puts each file in its place. After an interruption there, each listed file
  # is missing, old or new, and the next fetch repairs that.
  WORK="$(mktemp -d "${APP}/SpeakerModels.partial.XXXXXX")"
  trap 'rm -rf "${WORK}"' EXIT
  local path
  while read -r path; do
    echo "Downloading ${path}"
    curl -fsSL --retry 3 --create-dirs -o "${WORK}/${path}" "${REPOSITORY}/resolve/${REVISION}/${path}"
  done < <(paths)
  compare "${WORK}" || exit 1
  # Again: the download takes a while.
  refuse_additional
  while read -r path; do
    mkdir -p "$(dirname "${MODELS}/${path}")"
    mv -f "${WORK}/${path}" "${MODELS}/${path}"
  done < <(paths)
  compare "${MODELS}" || exit 1
  echo "The speaker models are in ${MODELS} and correct."
}

check() {
  refuse_additional
  if [ -d "${MODELS}" ]; then
    if compare "${MODELS}"; then return; fi
  else
    echo "error: ${MODELS} is missing" >&2
  fi
  echo "error: run scripts/speaker_models.sh fetch in ${APP}. The build does not download." >&2
  exit 1
}

case "${1:-}" in
  fetch) fetch ;;
  check) check ;;
  *) echo "usage: speaker_models.sh fetch|check" >&2; exit 2 ;;
esac
