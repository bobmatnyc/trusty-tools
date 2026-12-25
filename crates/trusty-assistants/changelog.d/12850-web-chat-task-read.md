Fixed
- A natural task question asked in web chat ("what is my first open task?") now starts the engine's `list_tasks` read, as it does through `ta ask` (#12850). The text the chat server adds to every question ("end your reply with …") no longer counts as the user's words, so it neither blocks nor starts a read; a user's own request to reply or write still starts none.
