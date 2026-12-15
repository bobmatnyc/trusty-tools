Security

- An ask now saves to memory only when the current message asks for it
  ([#13543](https://github.com/bobmatnyc/trusty-tools/issues/13543)). A past
  "remember X" replayed from the window or the thread no longer writes a
  memory again. A `memory_remember` call in a turn whose own text asks for no
  save, correction or forget is refused, and the reply tells the owner to say
  "remember ..." in the message. A turn kind that carries no current text is
  refused too. `memory_forget`, `memory_list` and the tool set a turn is
  offered are unchanged.
