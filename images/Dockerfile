# The job images of OpenRunner. Each published tag is one target of this file:
# go, rust, node, python and full.
#
# A job runs with HOME=/github/home, a directory of the server. So every tool
# lives outside of the home directory of the build.

FROM ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09 AS common
LABEL org.opencontainers.image.source="https://github.com/KilimcininKorOglu/OpenRunner"
LABEL org.opencontainers.image.licenses="MIT OR Apache-2.0"
ENV DEBIAN_FRONTEND=noninteractive LANG=C.UTF-8 ImageOS=ubuntu24
RUN apt-get update \
    && apt-get upgrade -y \
    && apt-get install -y --no-install-recommends \
        bash ca-certificates curl file gh git gnupg jq libatomic1 make \
        openssh-client patch rsync sudo tar tzdata unzip upx-ucl xz-utils zip zstd \
    && rm -rf /var/lib/apt/lists/*

FROM common AS go
ENV GO_VERSION=1.27.5
RUN set -eu; \
    arch="$(dpkg --print-architecture)"; \
    case "$arch" in \
        amd64) sum=174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91 ;; \
        arm64) sum=6646f0fca41f88090aef3ebbfc2b93a80b33c329f16f8a140302809eea0ebbdb ;; \
        *) echo "unsupported architecture: $arch" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/go.tar.gz "https://go.dev/dl/go${GO_VERSION}.linux-${arch}.tar.gz"; \
    echo "$sum  /tmp/go.tar.gz" | sha256sum -c -; \
    tar -C /usr/local -xzf /tmp/go.tar.gz; \
    rm /tmp/go.tar.gz
ENV PATH=/usr/local/go/bin:/github/home/go/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

FROM common AS rust
ENV RUSTUP_VERSION=1.29.4 RUST_VERSION=1.100.1 RUSTUP_HOME=/usr/local/rustup
RUN apt-get update \
    && apt-get install -y --no-install-recommends g++ gcc libc6-dev libssl-dev musl-tools pkg-config \
    && rm -rf /var/lib/apt/lists/*
# CARGO_HOME is set for the installation only: in a job, the registry and the
# installed programs go to ~/.cargo, the path that workflows cache.
RUN set -eu; \
    case "$(dpkg --print-architecture)" in \
        amd64) host=x86_64-unknown-linux-gnu; sum=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13 ;; \
        arm64) host=aarch64-unknown-linux-gnu; sum=62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125 ;; \
        *) echo "unsupported architecture" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/${host}/rustup-init"; \
    echo "$sum  /tmp/rustup-init" | sha256sum -c -; \
    chmod 0755 /tmp/rustup-init; \
    CARGO_HOME=/usr/local/cargo /tmp/rustup-init -y --no-modify-path --profile minimal \
        --component clippy --component rustfmt --default-toolchain "$RUST_VERSION" --default-host "$host"; \
    rm /tmp/rustup-init
ENV PATH=/usr/local/cargo/bin:/github/home/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

FROM common AS node
ENV NODE_VERSION=26.15.1 YARN_VERSION=1.22.22 PNPM_VERSION=12.30.1
RUN set -eu; \
    case "$(dpkg --print-architecture)" in \
        amd64) arch=x64; sum=382e7f8a496c242fcfa2063d23d7904cb5b0629a6cb059e26548f047511e41ae ;; \
        arm64) arch=arm64; sum=47740c479c839dec174bfffccda8207540211c4d33031759fa168472f2fa6420 ;; \
        *) echo "unsupported architecture" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/node.tar.xz "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-${arch}.tar.xz"; \
    echo "$sum  /tmp/node.tar.xz" | sha256sum -c -; \
    tar -C /usr/local --strip-components=1 --no-same-owner -xJf /tmp/node.tar.xz; \
    rm /tmp/node.tar.xz; \
    npm install --global "yarn@${YARN_VERSION}" "pnpm@${PNPM_VERSION}"; \
    npm cache clean --force

FROM common AS python
# pip installs into the system Python: the container ends with its job.
ENV UV_VERSION=0.14.0 PIP_BREAK_SYSTEM_PACKAGES=1
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        g++ gcc libc6-dev pipx python-is-python3 python3 python3-dev python3-pip python3-venv \
    && rm -rf /var/lib/apt/lists/*
RUN set -eu; \
    case "$(dpkg --print-architecture)" in \
        amd64) host=x86_64-unknown-linux-gnu; sum=5ef099434875a9c9178db4c6d058b829f9b0619aaf9258ee38dec848acc216b9 ;; \
        arm64) host=aarch64-unknown-linux-gnu; sum=8c02faed8eca1fba99194a9ee56c4795ff78d894bb28559cc2898257d7a88fef ;; \
        *) echo "unsupported architecture" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/uv.tar.gz "https://github.com/astral-sh/uv/releases/download/${UV_VERSION}/uv-${host}.tar.gz"; \
    echo "$sum  /tmp/uv.tar.gz" | sha256sum -c -; \
    tar -C /usr/local/bin --strip-components=1 --no-same-owner -xzf /tmp/uv.tar.gz; \
    rm /tmp/uv.tar.gz

FROM ghcr.io/catthehacker/ubuntu:act-24.04@sha256:b16070ea8c32ec0059f729a9951fbfe0377db4666ffcb6958eafb6b9741c5d39 AS full
LABEL org.opencontainers.image.source="https://github.com/KilimcininKorOglu/OpenRunner"
# The base leads some setup actions to a directory that ends with the container.
# Without the variable they use the tool cache of the server.
ENV DEBIAN_FRONTEND=noninteractive YARN_VERSION=1.22.22 AGENT_TOOLSDIRECTORY=
RUN apt-get update \
    && apt-get upgrade -y \
    && apt-get install -y --no-install-recommends \
        cmake default-mysql-client gh libatomic1 minisign ninja-build \
        postgresql-client rsync shellcheck sqlite3 upx-ucl \
    && rm -rf /var/lib/apt/lists/*
RUN npm install --global "yarn@${YARN_VERSION}" && npm cache clean --force
