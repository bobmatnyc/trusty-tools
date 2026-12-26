Fixed
- One tool result can no longer fill the prompt and end the turn: over 72 KiB it is cut, the model is told so inside the result's fence, and the log gets one warning with the tool's name and both sizes (#14446).
- A tool with no range or page argument, such as `get_drive_file_content`, cannot give the rest of a cut result (#14446).
