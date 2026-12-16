FROM ubuntu:24.04

ARG RUST_VERSION=1.99.1
LABEL org.opencontainers.image.source="https://github.com/franchet-ovh/NewCode" \
      org.opencontainers.image.description="Native Ubuntu 24.04 Rust and Zig build environment for NewCode CI" \
      org.opencontainers.image.licenses="Apache-2.0"

ENV DEBIAN_FRONTEND=noninteractive \
    CARGO_HOME=/opt/cargo \
    RUSTUP_HOME=/opt/rustup \
    FOCUS_CI_IMAGE=1 \
    FOCUS_CI_RUST_VERSION=${RUST_VERSION}
ENV PATH=/opt/cargo/bin:/opt/zig:${PATH}

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl git python3 sudo file gh xz-utils unzip \
    build-essential pkg-config musl-tools zsh fonts-dejavu-core \
    libx11-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
    libegl1-mesa-dev libgl1-mesa-dev libxcursor-dev libxi-dev libxrandr-dev gh \
    && rm -rf /var/lib/apt/lists/*

COPY install-zig.py /tmp/install-zig.py
COPY smoke.sh /usr/local/bin/focus-ci-smoke
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/rustup-init.sh \
    && sh /tmp/rustup-init.sh -y --profile minimal --default-toolchain "$RUST_VERSION" --component rustfmt --component clippy \
    && case "$(uname -m)" in \
         x86_64) target=x86_64-unknown-linux-musl ;; \
         aarch64) target=aarch64-unknown-linux-musl ;; \
         *) exit 1 ;; \
       esac \
    && rustup target add "$target" \
    && python3 /tmp/install-zig.py /opt/zig \
    && chmod +x /usr/local/bin/focus-ci-smoke \
    && focus-ci-smoke \
    && rm /tmp/rustup-init.sh /tmp/install-zig.py
