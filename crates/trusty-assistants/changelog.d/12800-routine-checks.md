Added
- A plan can look for new email before it runs: `ta plan add --check email --account <profile> [--select <label,…>]`, every 15 minutes unless another repeating rule of at least 5 minutes is given. Mailing lists and promotions are left out and counted. Nothing new starts no model turn. New direct messages start one turn that has no tools and carries only the sender, subject and first words of those messages, marked as data. The check reads the one account named: the assistant's main account, or without one an account from its list that is no other assistant's main account. It changes nothing in the mailbox (#12800).
- `ta plan edit <plan_id>` changes a plan's rule, or a check's labels, and keeps its id (#12800).
- A check's result goes to the assistant that holds the check, also after its home was renamed (#12800).
- `ta plan list` and its JSON show a check's last time, result and error (#12800).
- An assistant whose settings name an email account can propose a routine check in its answer when the owner asks for one. The chat page shows a card with the account, labels, interval and instruction, and the check exists only after the owner clicks Create (#12800).
