Added
- Web chat prototype: `POST <prefix>/threads/<id>/delete` retires a thread; its file becomes `.json.deleted` and is not loaded again, and a turn still open refuses it with 409 (#12453).
