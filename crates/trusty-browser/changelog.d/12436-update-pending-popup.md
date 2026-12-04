Fixed
- When Chrome has an update waiting on disk, Connect is still refused, and the extension popup now says what to do: "Chrome has an update waiting. Relaunch Chrome, then Connect (host_chrome_update_pending)". Before, the popup showed only `host_codesign`. Every other code-signature failure keeps `host_codesign` ([#12436](https://github.com/bobmatnyc/trusty-tools/issues/12436)).
