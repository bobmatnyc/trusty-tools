# #14140: trusty-cloud test image — the separate test step outside the coding container.
#
# python:3.12-slim pinned by digest, git, and uv 0.12.23 checked against its SHA-256.
# tc-run runs it with `--test-image trusty-cloud-test:<short>`: the pinned SHA plus the patch
# arrive on stdin as a tar, and `--test` runs in a scratch checkout (TEST_SCRIPT in
# tc_run/nodes.py; it needs sh, tar, mktemp and git). No secret, key or credential is in
# the image or its build context (this directory holds only this file and build.sh).
#
# The base is the build host's existing pinned python:3.12.15-slim, so the host keeps one
# python base; build.sh refuses a FROM line without a digest. The forwarder sidecar
# (--fwd-image) uses the same pinned reference.
FROM python:3.12.15-slim@sha256:a0f57064cbdcd6285fa45f51237ab0b35ea8ebaed06a1f5973e89e19dfb86704

# uv: the release crates/trusty-embedderd-py/src/uv_fetch.rs pins, with its SHA-256 for
# x86_64-unknown-linux-gnu (checked there against Astral's .sha256 sidecar).
ARG UV_VERSION=0.12.23
ARG UV_SHA256=9167d72b3319674b6303c4cbe071854bba13ebdf3d76b1a7cbdc175471fb66d6

RUN set -eux; \
    test "$(uname -m)" = x86_64; \
    apt-get update; \
    apt-get install -y --no-install-recommends git ca-certificates; \
    rm -rf /var/lib/apt/lists/*; \
    python3 -I -c "import hashlib, sys, urllib.request; \
url = 'https://github.com/astral-sh/uv/releases/download/${UV_VERSION}/uv-x86_64-unknown-linux-gnu.tar.gz'; \
data = urllib.request.urlopen(url, timeout=120).read(); \
got = hashlib.sha256(data).hexdigest(); \
open('/tmp/uv.tgz', 'wb').write(data) if got == '${UV_SHA256}' else sys.exit('uv archive sha256 ' + got + ' is not the pinned one')"; \
    tar -xzf /tmp/uv.tgz -C /usr/local/bin --strip-components=1 uv-x86_64-unknown-linux-gnu/uv uv-x86_64-unknown-linux-gnu/uvx; \
    rm /tmp/uv.tgz; \
    uv --version | grep -qx "uv ${UV_VERSION}.*"; \
    useradd --uid 1000 --create-home --home-dir /home/agent --shell /bin/sh tc

# The test user is not root; uv keeps its cache in the user's home. A Python the project
# needs beyond 3.12 is fetched by uv at test time (UV_PYTHON_PREFERENCE=system prefers 3.12).
USER 1000:1000
ENV HOME=/home/agent UV_CACHE_DIR=/home/agent/.cache/uv UV_PYTHON_PREFERENCE=system UV_LINK_MODE=copy
WORKDIR /home/agent
