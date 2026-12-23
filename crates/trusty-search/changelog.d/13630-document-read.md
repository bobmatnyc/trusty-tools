Added

- MCP tool `document_read`: one read of one document in the session's pinned index, served by `trusty-summarizer open` in a child process. Refused with no pin, with an `index_id` other than the pin, and for a real path outside the index's roots (symlinks included). A summarizer that cannot be started, times out or answers no JSON gives `form: reader_unavailable`; Search keeps serving (#13630).
