#!/bin/sh
# A stand-in converter worker for the host's unit tests (src/worker/host.rs).
# It speaks protocol 1 and answers each document with its own process id and
# the document; `grow` also keeps at least 0.5 MB more each time. Committed
# as an executable file, so no test writes it.
printf '%s\n' '{"hello":"trusty-summarizer-convert","converter":"xberg-1.3.10+w1","protocol":1}'
while read -r line; do
  id=${line#*\"id\":}
  id=${id%%[,\}]*}
  len=${line#*\"len\":}
  len=${len%%[,\}]*}
  body=$(/usr/bin/head -c "$len")
  if [ "$body" = grow ]; then
    kept=$kept$(/usr/bin/head -c 500000 /dev/zero | /usr/bin/tr '\0' x)
  fi
  printf '{"status":"ok","id":%s,"text":"%s %s"}\n' "$id" "$$" "$body"
done
