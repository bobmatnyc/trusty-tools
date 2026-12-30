#!/usr/bin/env bash
# #14140: build the trusty-cloud test image on the node, tagged trusty-cloud-test:<short>.
#
# <short> is the first 12 hex digits of the Dockerfile's git blob id, so the tag names
# the exact Dockerfile content, edited or not. Refuses while the base digest is the
# placeholder or not a sha256 digest. Prints the tag on the last line.
# Usage (on the node, from a trusty-tools checkout): scripts/trusty-cloud/test-image/build.sh
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
file="$dir/Dockerfile"
from=$(grep -m1 '^FROM ' "$file")
if [[ "$from" == *REPLACE_WITH_DIGEST* ]]; then
  echo "build.sh: refusing: the base digest in $file is still the placeholder; fill it first" >&2
  exit 2
fi
if ! [[ "$from" =~ ^FROM\ python:3\.12(\.[0-9]+)?-slim@sha256:[0-9a-f]{64}$ ]]; then
  echo "build.sh: refusing: '$from' is not python:3.12[.N]-slim pinned by a sha256 digest" >&2
  exit 2
fi
short=$(git hash-object "$file" | cut -c1-12)
tag="trusty-cloud-test:$short"
docker --context rootless build -t "$tag" -f "$file" "$dir"
echo "$tag"
