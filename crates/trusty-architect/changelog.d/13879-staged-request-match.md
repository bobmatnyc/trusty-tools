Fixed
- The dream brief (`trusty-architect-dream-catchup`) no longer lists a secondary user's message among the owner's prompts, whether the marker is in the message or in the guard's hook context (#13879).
- A request staged by `secondary-guard begin` is taken only by the prompt that carries its text (or the secondary user's marker). An owner prompt or a poll wake that arrives first keeps its own handling and leaves the request staged; a malformed record still takes the next prompt. `begin` exits 1 while another request is staged (#13879).
