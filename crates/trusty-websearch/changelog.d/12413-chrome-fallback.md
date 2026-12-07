Fixed
- `fetch` and `read_page` try primp's Chrome 153 profile after the link-preview agents, so Cloudflare sites that refuse primp's Safari handshake but serve upstream's (idealista.it, mediaworld.it, manomano.it) are read again (#12413).
