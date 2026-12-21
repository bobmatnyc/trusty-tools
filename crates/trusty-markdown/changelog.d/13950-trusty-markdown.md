Added

- `trusty-markdown`: a library, a CLI (`trusty-markdown [PATH|-]`) whose `trusty-markdown mcp` subcommand is the MCP stdio server; they convert local PDF, DOCX, PPTX and HTML through the converter worker with Markdown output, CSV to a Markdown table (UTF-8, UTF-16 with a BOM, or Shift_JIS), and text, Markdown and JSON as UTF-8 passthrough. XLSX follows the worker build and is refused in the default build. The MCP server reads only inside its allowed roots and has no fetch tool (#13950)
