Security

- MCP tool `document_read` serves only files the session's pinned index holds. A file under an index root that the index leaves out (gitignored or glob-excluded, such as an ignored env file or `.git/config`) is now refused before the reader starts, and a failed membership lookup refuses the read (#13630).
