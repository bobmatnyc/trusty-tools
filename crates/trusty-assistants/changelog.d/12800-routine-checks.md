Added
- A plan can look for new email before it runs: `ta plan add --check email --account <profile> [--select <label,…>]`, every 15 minutes unless another repeating rule is given. Mailing lists and promotions are left out and counted. Nothing new starts no model turn. New direct messages start one turn that has no tools and carries only the sender, subject and first words of those messages, marked as data. The check reads the one account named, which the assistant's `config.toml` must list, and changes nothing in the mailbox (#12800).
- `ta plan edit <plan_id>` changes a plan's rule, or a check's labels, and keeps its id (#12800).
- `ta plan list` and its JSON show a check's last time, result and error (#12800).
