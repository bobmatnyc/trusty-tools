Fixed

- An ask that requests a lookup in Drive, a document, mail, the calendar or Slack ("Open the newest file in my Google Drive. Answer yes or no.") and gets a reply that claims success ("yes", "done", "I opened it") while no call to that source ran in the turn now ends with "No Drive lookup ran in this turn.", with the name of the source. The stored turn holds the line, so a later ask never replays a bare "yes". Every other reply stays as it is ([#13309](https://github.com/bobmatnyc/trusty-tools/issues/13309)).
