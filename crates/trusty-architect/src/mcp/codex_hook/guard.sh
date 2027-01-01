#!/bin/bash
# Codex hook UserPromptSubmit (#14516): an Architect event reaches a chat only while it is pinned.
# Exit 0 = the message passes, 2 = refused. Whatever is not an Architect event passes in the first
# part: only words of the shell itself, no other program, no file, no question, no time limit.
LC_ALL=C in= more=
while IFS= read -r -n 4096 more || [ -n "$more" ]; do
  in=$in$more
  # 80 characters of the text are enough to decide; the hook's input is one line.
  case $in in *'"prompt":'????????????????????????????????????????????????????????????????????????????????*) break ;; esac
  [ ${#more} -lt 4096 ] && break
done
text=${in#*'"prompt":'}
text=${text# }
h='[0-9a-f]' h=$h$h$h$h$h$h$h$h$h$h$h$h
case $in in *'"prompt":'*) ;; *) exit 0 ;; esac
case $text in
  '"[Architect event '$h-[0-9]*) ;;
  '"Architect event '$h-[0-9]*' is ready.'*) ;; # the line of codex_push.py
  *) exit 0 ;;
esac

# From here on it is an event: only the exact word ALLOW lets it pass. Codex lets a message pass on
# every exit but 2, so each other way out of this script, also one of bash itself, ends with 2.
exec 3>&2 2>/dev/null
trap 'exit 2' EXIT HUP INT TERM
said='no answer about the pin'
{
  IFS= read -r -t 8 pid
  IFS= read -r -t 8 answer
} < <({ printf '%s' "$in"; /bin/cat; } | /bin/sh -c 'echo $$; exec /usr/bin/python3 -I "$0"' "${0%/*}/pin_hook.py")
[ "$answer" = ALLOW ] && trap - EXIT && exit 0
case $pid in '' | *[!0-9]*) ;; *) kill -9 "$pid" ;; esac
case $answer in 'REFUSE '*) said=${answer#REFUSE } ;; esac
echo "Architect event refused: $said. Nothing for you to do." >&3
exit 2
