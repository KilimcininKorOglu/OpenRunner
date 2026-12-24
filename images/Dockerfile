# The job images of OpenRunner. Each target is one image: go, rust, node, python,
# php, java, dotnet, swift and full. build.sh puts the latest package updates on
# top as a layer of their own, so a server downloads only that layer each week.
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

FROM common AS php
# A job runs as root, and Composer turns its plugins off for root without this.
ENV COMPOSER_VERSION=2.11.4 COMPOSER_ALLOW_SUPERUSER=1
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        php-bcmath php-cli php-curl php-gd php-intl php-mbstring php-mysql \
        php-pgsql php-sqlite3 php-xml php-zip \
    && rm -rf /var/lib/apt/lists/*
RUN set -eu; \
    sum=564e8ef1c09f08d3e3244b652e61379ee5153a8ea014debce0490ac9f81ec8de; \
    curl -fsSL -o /usr/local/bin/composer "https://getcomposer.org/download/${COMPOSER_VERSION}/composer.phar"; \
    echo "$sum  /usr/local/bin/composer" | sha256sum -c -; \
    chmod 0755 /usr/local/bin/composer

FROM common AS java
# Java takes the home directory from the user database and not from HOME, so
# Gradle and Maven are told to keep their files in the home directory of the job.
ENV GRADLE_VERSION=9.9.4 MAVEN_VERSION=3.10.3 JAVA_HOME=/usr/local/java GRADLE_USER_HOME=/github/home/.gradle
RUN apt-get update \
    && apt-get install -y --no-install-recommends openjdk-25-jdk-headless \
    && ln -s "/usr/lib/jvm/java-25-openjdk-$(dpkg --print-architecture)" /usr/local/java \
    && rm -rf /var/lib/apt/lists/*
RUN set -eu; \
    maven=7d3df2acfb4fd2a6e0e2bd19509e336484cc7c205e6c26bdba4cf5656a6513ee64d97e8de0350eb484b8e905c9b4b0058b9a14086293fed788599b593a3c16ff; \
    gradle=b2e9488498a2495d12f499d55c9a16fc48b1961ef051d384e13276e333de9f9b; \
    curl -fsSL -o /tmp/maven.tar.gz "https://repo.maven.apache.org/maven2/org/apache/maven/apache-maven/${MAVEN_VERSION}/apache-maven-${MAVEN_VERSION}-bin.tar.gz"; \
    echo "$maven  /tmp/maven.tar.gz" | sha512sum -c -; \
    curl -fsSL -o /tmp/gradle.zip "https://services.gradle.org/distributions/gradle-${GRADLE_VERSION}-bin.zip"; \
    echo "$gradle  /tmp/gradle.zip" | sha256sum -c -; \
    tar -C /usr/local --no-same-owner -xzf /tmp/maven.tar.gz; \
    unzip -q /tmp/gradle.zip -d /usr/local; \
    ln -s "/usr/local/apache-maven-${MAVEN_VERSION}/bin/mvn" /usr/local/bin/mvn; \
    ln -s "/usr/local/gradle-${GRADLE_VERSION}/bin/gradle" /usr/local/bin/gradle; \
    echo 'MAVEN_OPTS="-Duser.home=$HOME $MAVEN_OPTS"' > /etc/mavenrc; \
    rm /tmp/maven.tar.gz /tmp/gradle.zip

FROM common AS dotnet
ENV DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1
RUN apt-get update \
    && apt-get install -y --no-install-recommends dotnet-sdk-10.0 \
    && rm -rf /var/lib/apt/lists/*

FROM common AS swift
ENV SWIFT_VERSION=6.4.4
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        binutils libc6-dev libcurl4-openssl-dev libedit2 libgcc-13-dev libncurses-dev \
        libpython3-dev libsqlite3-0 libstdc++-13-dev libxml2-dev libz3-dev pkg-config zlib1g-dev \
    && rm -rf /var/lib/apt/lists/*
RUN set -eu; \
    case "$(dpkg --print-architecture)" in \
        amd64) suffix=; sum=d43c5cd756284117b617ffc7a2bfa262073c2777eb13c26ef5f2fc68b6e28ef6 ;; \
        arm64) suffix=-aarch64; sum=7c3c966b31d94e26f526cf47d930b2915f7c1019e1090a84051b02eae689c211 ;; \
        *) echo "unsupported architecture" >&2; exit 1 ;; \
    esac; \
    release="swift-${SWIFT_VERSION}-RELEASE"; \
    curl -fsSL -o /tmp/swift.tar.gz "https://download.swift.org/swift-${SWIFT_VERSION}-release/ubuntu2404${suffix}/${release}/${release}-ubuntu24.04${suffix}.tar.gz"; \
    echo "$sum  /tmp/swift.tar.gz" | sha256sum -c -; \
    mkdir /usr/local/swift; \
    tar -C /usr/local/swift --strip-components=1 --no-same-owner -xzf /tmp/swift.tar.gz; \
    rm /tmp/swift.tar.gz
ENV PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/swift/usr/bin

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
