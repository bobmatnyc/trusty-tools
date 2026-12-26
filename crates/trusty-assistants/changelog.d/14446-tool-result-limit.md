Fixed
- One tool result can no longer fill the prompt and end the turn: over 72 KiB it is cut, the model is told so inside the result's fence, and the log gets one warning with the tool's name and both sizes (#14446).
