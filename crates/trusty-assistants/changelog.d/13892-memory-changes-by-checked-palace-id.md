Fixed

- An assistant's memory saves, lists and forgets, also those that run after the owner's yes, are sent to the palace id that the sharing check accepted, not to its name (#13892). When that palace has no store of its own, a list finds nothing saved and a forget is refused.
- A first save creates the assistant's palace under that id before it stores anything. When trusty-memory does not confirm the palace, or answers that the id is an alias, the save is refused and nothing is stored.
- The sharing check, and `ta settings memory`, resolve palace names in the folder that the running trusty-memory reports (`memory.config`). When trusty-memory does not answer or names no folder, the assistant's memory is reported as unavailable.
