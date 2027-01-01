#!/bin/sh
# A stand-in converter worker for the host's unit tests (src/worker/host.rs).
# It speaks protocol 2 and answers each document with its own process id and
# the document; `grow` also keeps at least 0.5 MB more each time, `limit` stops
# as a worker at its memory limit does, after part of an answer, `setting`
# answers with the memory limit it was started with, and `deep` is refused as
# the real worker refuses HTML past its nesting limit (#14378). Committed
# as an executable file, so no test writes it.
printf '%s\n' '{"hello":"trusty-summarizer-convert","converter":"xberg-1.3.10+w2","protocol":2,"outputs":["plain","markdown"]}'
while read -r line; do
  id=${line#*\"id\":}
  id=${id%%[,\}]*}
  len=${line#*\"len\":}
  len=${len%%[,\}]*}
  body=$(/usr/bin/head -c "$len")
  if [ "$body" = grow ]; then
    kept=$kept$(/usr/bin/head -c 500000 /dev/zero | /usr/bin/tr '\0' x)
  fi
  status=ok
  case $line in *'"output":"markdown"'*) status=markdown ;; esac
  if [ "$body" = limit ]; then
    printf '{"status":"%s","id":%s,"text":"part' "$status" "$id"
    exit 86
  fi
  if [ "$body" = deep ]; then
    printf '{"status":"error","id":%s,"kind":"depth_limit","message":"nested deeper than the 1024 levels"}\n' "$id"
    continue
  fi
  if [ "$body" = setting ]; then
    body=$TRUSTY_CONVERT_MEMORY_LIMIT_MB
  fi
  printf '{"status":"%s","id":%s,"text":"%s %s"}\n' "$status" "$id" "$$" "$body"
done
