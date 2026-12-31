Changed
- `get_gmail_message_content` answers decoded text with the headers, labels, IDs and a list of attachments, and names every part it could not show. Of the versions in one `multipart/alternative` it shows the plain text, else the HTML; all other text parts are joined in order. `raw: true` returns Gmail's own JSON, as before (#14446).
