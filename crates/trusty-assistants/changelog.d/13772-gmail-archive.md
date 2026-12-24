Added

- `gmail_archive` proposes archiving Gmail messages in the assistant's bound account; it removes only `INBOX`, never deletes, and runs only after the owner's Touch ID approval with a fresh re-read of each message ([#13772](https://github.com/bobmatnyc/trusty-tools/issues/13772)).
- The proposal, the `ta approve` review and the Touch ID text name each message by its sender and subject, read by code from the message; a stored sender or subject unlike the mailbox runs nothing.
- Mail whose action or importance is unknown is proposed one message at a time, as a manual review; cut-off, important and action mail is refused, both when proposed and before the approved run.
- Mail about a transaction that is not finished, such as an unconfirmed refund, is never proposed for archive, not even as a manual review, and is checked again before the approved run. Code reads the state from every text part of the message. Any transaction word (a payment, order, delivery, refund, credit, renewal or price) counts as unfinished unless the text clearly states that each part it names is finished; message text over 256 KiB counts as unfinished too. The answer says the message was kept back and why.
- A label call that adds `TRASH` or `SPAM`, or that removes `INBOX` together with any other label change, is refused whatever the message, with or without an approval.
- When Gmail accepts the archive but a message does not read back as archived, the answer and the recorded outcome name the verified and the unverified message ids.
