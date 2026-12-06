Fixed

- A writing assistant finds a manuscript by its title and names its source file
  ([#12832](https://github.com/bobmatnyc/trusty-tools/issues/12832)). A
  document's title is its first `# ` heading, then its front matter `title`,
  so an ingested file is no longer titled by its file stem. A question that
  holds a title of two or more words gets the engine's own `okg_search` for it
  before the model runs, and the answer gets the source file and an editor
  link, `/docs?file=<path>`, when the model left them out.
- `okg_search` matches a query of several words when a file holds all of them,
  not only as one line substring, and retries with fewer terms before it
  answers "no matches"; "Aster catch-up sources" now returns all five
  `Aster catch-up |` records. A search with no full match names the closest
  document titles, and an answer that then names a path no tool returned is
  replaced with "no document matched" and those titles.
- An answer says "handed off" only when the approvals ledger holds a
  dispatched decision. After a proposal it says the request is proposed and
  awaiting approval and gives the real `ta approve <assistant> <key>` line. A
  `ta approve` command with an invented key, and a "proposed" or "awaiting
  approval" sentence with no proposal behind it, are replaced. The system prompt and
  the `propose_handoff` result no longer tell the model to say it handed off.
- The chat prototype's document view opens `/docs?file=<absolute path>`
  through the new `GET /api/docs/locate` route, which applies the same root
  guard, and a reply's `/docs?file=` link is clickable.
