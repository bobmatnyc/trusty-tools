Changed
- `get_gmail_message_content` answers decoded text (plain, else HTML) with the headers, labels, IDs and a list of attachments, and names every part it could not show. `raw: true` returns Gmail's own JSON, as before (#14446).
