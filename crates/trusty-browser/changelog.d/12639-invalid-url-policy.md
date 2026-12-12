Fixed

- An `InvalidUrl` refusal from `browser_open_tab` or `page_navigate` now names the policy that refused the URL (`policy: "https_or_loopback_http"`) and how to allow the origin (`next`: serve it over https, or over http on 127.0.0.1 or localhost); the error code stays `InvalidUrl` ([#12639](https://github.com/bobmatnyc/trusty-tools/issues/12639))
