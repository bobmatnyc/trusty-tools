Fixed

- A secondary user's prompt (`[SECONDARY USER <name> via ...]`) now gets that user's technical level in the hook line, from the users registry, then the profile's `Technical level:` line, else `pm`, with the `; secondary user <name>, not the owner's level` note, as the bundled Python hook prints it. Before, the Rust hook printed the owner's level. Owner prompts are unchanged (#13855).
