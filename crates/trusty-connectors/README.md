# trusty-connectors

Connector adapter programs for `trusty-okf` import: Gmail and Google Docs over the SPEC-OKF-01 Appendix B acquire protocol.

Set it up and configure it through the Architect: run the installer, then `tm architect`.

## What it contains

Two binaries, `okf-adapter-gmail` and `okf-adapter-gdocs`. `trusty-okf` starts
one per source kind. Each adapter holds its own grant and token store, answers
`list` and `fetch` requests, and exits on `shutdown` or when stdin closes. The
credentials stay in the adapter; `trusty-okf` links no connector code.

## Status

Version 0.1.0, not published to crates.io (`publish = false`).
