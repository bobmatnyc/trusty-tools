Fixed

- `review_pr` resolves a parked index whose id differs from the repository name, such as `trusty-tools-4e2cf878` for `bobmatnyc/trusty-tools`, instead of returning a DEGRADED diff-only review. Only parked indexes the daemon files under the repository's identity count; with several, the session's pinned index wins, then the one named after the repository, then the smallest id. A miss now names the repository identity and the registered and parked index ids it compared, and an unreadable parked listing is still a miss (Refs #13736).
