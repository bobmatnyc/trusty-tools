# #14140: trusty-cloud node image — tcode from a pinned trusty-tools SHA,
# started only when Landlock ABI >= 3 is available inside the container.
#
# Build context (made by gate.sh, never the live checkout):
#   src/   a depth-1 clone of TRUSTY_SHA with its own .git, so tcode's build.rs
#          embeds the real short SHA in `tcode --version`
#   node/  start.sh and landlock-check.c from this directory
#
# Stages: toolchain -> build (tcode, content bundle, landlock-check) ->
# rootfs (dnf --installroot of the runtime packages only) -> final FROM
# scratch. No compiler, cargo, make or sudo reaches the final image; gate.sh
# step (e) asserts it.

ARG BASE_IMAGE=amazonlinux:2023@sha256:420626b3a88df1e5f87b9edb925aabe5ba35d1637b7ada340221f84895b61586

FROM ${BASE_IMAGE} AS toolchain
# CI's pinned clippy toolchain (.github/workflows/ci.yml); MSRV is 1.94.
ARG RUST_TOOLCHAIN=1.98.1
RUN dnf install -y --setopt=install_weak_deps=False \
        gcc gcc-c++ make cmake perl openssl-devel pkgconf-pkg-config \
        git-core tar gzip findutils python3 time \
    && dnf clean all
# The rustup installer, pinned by version and SHA-256. Source: the rustup release archive. The version is the one
# https://static.rust-lang.org/rustup/release-stable.toml names; each checksum is the published
# https://static.rust-lang.org/rustup/archive/<version>/<target>/rustup-init.sha256 (read 2026-12-26).
# A checksum that does not match, or another architecture, fails the build.
ARG RUSTUP_VERSION=1.29.4
ARG RUSTUP_SHA256_X86_64=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13
ARG RUSTUP_SHA256_AARCH64=62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125
RUN set -eu; \
    arch=$(uname -m); \
    case "$arch" in \
      x86_64) sha="${RUSTUP_SHA256_X86_64}" ;; \
      aarch64) sha="${RUSTUP_SHA256_AARCH64}" ;; \
      *) echo "no pinned rustup-init checksum for $arch" >&2; exit 1 ;; \
    esac; \
    curl --proto '=https' --tlsv1.2 -sSf -o /tmp/rustup-init \
        "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/$arch-unknown-linux-gnu/rustup-init"; \
    echo "$sha  /tmp/rustup-init" | sha256sum -c -; \
    chmod 0755 /tmp/rustup-init; \
    /tmp/rustup-init -y --profile minimal --default-toolchain "${RUST_TOOLCHAIN}"; \
    rm /tmp/rustup-init
ENV PATH=/root/.cargo/bin:${PATH}

FROM toolchain AS build
ARG TRUSTY_SHA
ARG CARGO_JOBS=4
COPY src /src
COPY node /node
WORKDIR /src
# The context must be exactly TRUSTY_SHA, clean.
RUN set -eu; \
    case "${TRUSTY_SHA:-}" in \
      *[!0-9a-f]*|'') echo "TRUSTY_SHA must be a 40-hex commit" >&2; exit 1 ;; \
    esac; \
    [ "${#TRUSTY_SHA}" -eq 40 ]; \
    [ "$(git rev-parse HEAD)" = "${TRUSTY_SHA}" ]; \
    [ -z "$(git status --porcelain)" ]
# Cache mounts keep the registry and target between gate runs; the binary is
# copied out inside the same RUN because a cache mount is not in the layer.
# #14140: `tc-build-stat` lines measure this step from inside it. Rootless
# BuildKit runs RUN containers in their own systemd scopes, outside the
# daemon's cgroup, so gate.sh reads these lines from the build log.
RUN --mount=type=cache,id=trusty-cloud-cargo-registry,target=/root/.cargo/registry \
    --mount=type=cache,id=trusty-cloud-target,target=/src/target \
    set -eu; \
    echo "tc-build-stat sha: $(git rev-parse HEAD)"; \
    SKIP_UI_BUILD=1 /usr/bin/time -v -o /tmp/cargo.time \
        cargo build --release --locked -p trusty-code --bin tcode -j "${CARGO_JOBS}"; \
    sed -n 's/^[[:space:]]*\(Elapsed\|User time\|System time\|Percent of CPU\|Maximum resident\)/tc-build-stat time: \1/p' /tmp/cargo.time; \
    for f in memory.peak cpu.stat; do \
      echo "tc-build-stat $f: $(tr '\n' ' ' 2>/dev/null < "/sys/fs/cgroup/$f" || echo n/a)"; \
    done; \
    install -D -m 0755 target/release/tcode /out/usr/local/bin/tcode
# Content: the same bundle `tm content install` pins (ADR-0064), built from
# this SHA's content/ tree and installed where the resolver looks with no
# checkout: $HOME/.trusty-mpm/content/{content-lock.toml,<tag>.tar.gz}
# (crates/trusty-common/src/content/mod.rs default_cache_dir).
RUN set -eu; \
    v=$(sed -n '/^\[bundle\]/,/^\[\[/s/^version = "\(.*\)"$/\1/p' content/manifest.toml | head -n 1); \
    [ -n "$v" ]; \
    bash scripts/package_content.sh --version "$v" --out-dir /bundle; \
    tag="content-v$v"; \
    (cd /bundle && sha256sum -c "$tag.tar.gz.sha256"); \
    sha=$(cut -d ' ' -f 1 "/bundle/$tag.tar.gz.sha256"); \
    d=/out/home/agent/.trusty-mpm/content; \
    install -D -m 0644 "/bundle/$tag.tar.gz" "$d/$tag.tar.gz"; \
    printf 'tag = "%s"\nsha256 = "%s"\n' "$tag" "$sha" > "$d/content-lock.toml"
RUN set -eu; \
    mkdir -p /out/opt/trusty-cloud; \
    gcc -O2 -Wall -Wextra -Werror -o /out/opt/trusty-cloud/landlock-check \
        /node/landlock-check.c; \
    install -m 0755 /node/start.sh /out/opt/trusty-cloud/start.sh; \
    printf '%s\n' "${TRUSTY_SHA}" > /out/opt/trusty-cloud/BUILD_SHA

FROM ${BASE_IMAGE} AS rootfs
# Runtime packages only: a POSIX sh (bash as /bin/sh), coreutils, git and the
# libraries tcode links. dnf itself, rpm tooling and python stay behind.
# #14140: no ssh client. git-core hard-requires openssh-clients (installed even
# with weak deps off), so it and openssh are removed after the install; the
# node clones over https. libcurl-minimal serves git's https helper without
# libssh, which full libcurl links.
RUN set -eu; \
    rel=$(rpm -q system-release --qf '%{VERSION}'); \
    dnf --releasever="$rel" --installroot=/sysroot -y \
        --setopt=install_weak_deps=False --nodocs install \
        bash coreutils git-core ca-certificates glibc-minimal-langpack \
        libcurl-minimal libgcc openssl-libs zlib; \
    rpm --root=/sysroot -e --nodeps openssh-clients openssh; \
    for p in openssh-clients openssh libssh libcurl; do \
      if rpm --root=/sysroot -q "$p" >/dev/null; then echo "$p is still installed" >&2; exit 1; fi; \
    done; \
    dnf --installroot=/sysroot clean all; \
    rm -rf /sysroot/var/cache/dnf /sysroot/var/log/dnf* /sysroot/var/log/hawkey.log; \
    grep -q '^root:' /sysroot/etc/passwd; \
    echo 'tc:x:1000:1000:trusty-cloud node:/home/agent:/bin/sh' >> /sysroot/etc/passwd; \
    echo 'tc:x:1000:' >> /sysroot/etc/group; \
    mkdir -p /sysroot/work /sysroot/home/agent
COPY --from=build /out/ /sysroot/
# Fails the build when tcode or git's https helper needs a library the rootfs
# lacks.
RUN chroot /sysroot /bin/sh -c 'tcode --version && git --version \
      && ldd /usr/local/bin/tcode /usr/libexec/git-core/git-remote-https > /tmp/ldd.out \
      && ! grep "not found" /tmp/ldd.out && rm -f /tmp/ldd.out'

FROM scratch
ARG TRUSTY_SHA
COPY --from=rootfs /sysroot/ /
RUN chown -R 1000:1000 /work /home/agent && chmod 0700 /home/agent
LABEL org.opencontainers.image.title="trusty-cloud-node" \
      org.opencontainers.image.revision="${TRUSTY_SHA}" \
      org.opencontainers.image.source="https://github.com/bobmatnyc/trusty-tools"
# No AWS_* credential is ever set here. AWS_ENDPOINT_URL_BEDROCK_RUNTIME (the
# signer) and dummy keys are run-time variables. IMDS stays off so the SDK
# chain can never reach an EC2 instance role from inside the container.
ENV HOME=/home/agent \
    PATH=/usr/local/bin:/usr/bin:/bin \
    AWS_EC2_METADATA_DISABLED=true
USER 1000:1000
WORKDIR /work
ENTRYPOINT ["/opt/trusty-cloud/start.sh"]
