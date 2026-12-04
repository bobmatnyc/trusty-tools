Security
- The chat prototype refuses every GET whose `Host` does not name the server (`127.0.0.1:<port>`, `localhost:<port>`, or an `--allow-origin` host) with a 403, before routing. A DNS-rebinding page could otherwise read the page, chat history, clips, the stream and briefs.
