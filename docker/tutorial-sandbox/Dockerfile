# Derived Linux image for scripts/tutorial_sandbox.py (--platform linux).
#
# Why: stock ubuntu:24.04 has neither python3 nor curl, and the runner may not
# run apt or any root step at run time. This image adds them once, at build.
# What: pinned Ubuntu base + python3, curl, ca-certificates, git, tmux, and a
# non-root user `reader`. No secrets, no network config, no ENTRYPOINT.
#
# Build (on the Linux build host, never on the Mac), then pin by digest:
#   docker build -t tm-dogfood-tut:<tag> -f docker/tutorial-sandbox/Dockerfile docker/tutorial-sandbox
#   docker image inspect --format '{{index .RepoDigests 0}}' tm-dogfood-tut:<tag>
#     (a local-only image has no RepoDigest; use `{{.Id}}` = sha256:<digest>)
# The exact run line is in the docstring of scripts/tutorial_sandbox.py.

# TODO(df-T91): PLACEHOLDER digest. Replace <digest> with the output of
# `docker pull ubuntu:24.04` / `docker buildx imagetools inspect ubuntu:24.04`
# before the first build. The build fails until then, on purpose.
FROM ubuntu:24.04@sha256:<digest>

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        python3 \
        curl \
        ca-certificates \
        git \
        tmux \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --shell /bin/bash reader

USER reader
WORKDIR /home/reader
