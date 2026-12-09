Added
- Web chat prototype: `POST <prefix>/threads/<id>/delete` retires a thread; its file becomes `.json.deleted` and is not loaded again, and a turn still open refuses it with 409 (#12453).
- Web chat prototype: the header title opens an inline editor that saves through `POST <prefix>/threads/<id>/name`; an owner-set title (`manual`) is never replaced by a model name (#12453).
- Web chat prototype: a reload draws the last open thread from a bounded `sessionStorage` snapshot before the server answers, then replaces it with the server's copy (#12453).
