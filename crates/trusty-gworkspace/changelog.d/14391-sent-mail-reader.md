Added
- `api::sent_mail::SentMailReader` reads the sent mail of one named account: the mailbox address, one page of the listing, one message. It waits out rate limits up to a bound, obeys `Retry-After`, and its errors carry no text from Google (#14391).
