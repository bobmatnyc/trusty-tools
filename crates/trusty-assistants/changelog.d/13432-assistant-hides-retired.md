Fixed

- An assistant no longer sees a fact it has since corrected. Every `memory_list` an assistant makes (its own list tool, the forget question's labels, and the wrapped trusty-memory read) asks trusty-memory to hide retired drawers, whatever the model sends, and a recall on the wrapped read can no longer ask for superseded facts. A list reply that does not confirm the hide is treated as a failed memory read, and the log names the trusty-memory version needed (1.2.0 or newer) (Refs #13432).
