Fixed
- A digest (summarizer) turn no longer holds `memory_remember` or `memory_forget`, from any origin, so a past "remember" line in the replayed thread cannot write a drawer. The digest keeps `memory_list`; an owner `ask` or `brief` turn still writes (#13539).
