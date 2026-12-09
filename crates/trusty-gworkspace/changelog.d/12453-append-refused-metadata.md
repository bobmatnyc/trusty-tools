Fixed

- `append_to_document` returns an error when the document metadata read is
  refused (HTTP 403/404) or carries no end index, and sends no write. It used
  to insert the text at index 1, the top of the document (Refs #12453).
