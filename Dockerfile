FROM --platform=$BUILDPLATFORM rust:1.100-bookworm AS builder
ARG TARGETARCH
WORKDIR /src

# Cross-compile on the build runner so arm64 images do not compile Rust under QEMU.
RUN set -eux; \
    case "$TARGETARCH" in \
      amd64) \
        rust_target=x86_64-unknown-linux-gnu; \
        apt_pkgs="gcc libc6-dev"; \
        ;; \
      arm64) \
        rust_target=aarch64-unknown-linux-gnu; \
        apt_pkgs="gcc-aarch64-linux-gnu libc6-dev-arm64-cross"; \
        ;; \
      *) \
        echo "unsupported TARGETARCH=$TARGETARCH" >&2; \
        exit 1; \
        ;; \
    esac; \
    apt-get update; \
    apt-get install -y --no-install-recommends $apt_pkgs; \
    rm -rf /var/lib/apt/lists/*; \
    rustup target add "$rust_target"; \
    echo "$rust_target" > /rust-target

COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN rust_target="$(cat /rust-target)"; \
    case "$rust_target" in \
      aarch64-unknown-linux-gnu) \
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc; \
        export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc; \
        ;; \
      x86_64-unknown-linux-gnu) \
        export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc; \
        export CC_x86_64_unknown_linux_gnu=gcc; \
        ;; \
    esac; \
    cargo build --release --locked --target "$rust_target"; \
    cp "target/${rust_target}/release/agentgateway-db-migration" /agentgateway-db-migration

FROM ubuntu:26.04
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /agentgateway-db-migration /usr/local/bin/agentgateway-db-migration
ENTRYPOINT ["agentgateway-db-migration"]
