Fixed

- A reused converter worker no longer grows without end. After each document the host reads the memory the worker holds (physical footprint on macOS, `RssAnon` + `VmSwap` on Linux) and replaces a worker above 64 MB before the next document. Answers, records and the wire protocol are unchanged. When the figure cannot be read, conversion goes on with the same worker and one warning is printed on stderr (#14377)
