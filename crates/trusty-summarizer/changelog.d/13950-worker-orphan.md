Fixed

- A converter worker stuck in a document no longer outlives a killed host. The worker now watches its stdout and exits within about half a second of the host dying by any means, SIGKILL included, on macOS, Linux and other Unix targets; on other targets nothing changes. A live host is unaffected, and the wire protocol is unchanged. The watch is in the worker binary, so it needs the matching `trusty-summarizer-convert` (#13950)
