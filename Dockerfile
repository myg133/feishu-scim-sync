# syntax=docker/dockerfile:1.7

FROM rust:1.96-bookworm AS builder

# 可选：crates.io 镜像（内网/国内构建必需，否则拉依赖极慢）
# docker build --build-arg CARGO_MIRROR="sparse+https://rsproxy.cn/index/" .
ARG CARGO_MIRROR=""

WORKDIR /src
COPY . .

RUN set -eux; \
    if [ -n "$CARGO_MIRROR" ]; then \
        printf '[source.crates-io]\nreplace-with = "mirror"\n[source.mirror]\nregistry = "%s"\n' "$CARGO_MIRROR" \
            > "${CARGO_HOME:-/usr/local/cargo}/config.toml"; \
        echo "using cargo mirror: $CARGO_MIRROR"; \
    fi
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release \
    && cp /src/target/release/feishu-scim-sync /out

FROM debian:bookworm-slim

# 可选：替换 Debian 源（内网构建时用）
# docker build --build-arg APT_MIRROR=mirrors.aliyun.com .
ARG APT_MIRROR=""
RUN set -eux; \
    if [ -n "$APT_MIRROR" ]; then \
        for f in /etc/apt/sources.list /etc/apt/sources.list.d/debian.sources; do \
            [ -f "$f" ] && sed -i "s|deb.debian.org|$APT_MIRROR|g" "$f" || true; \
        done; \
    fi; \
    apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates; \
    rm -rf /var/lib/apt/lists/*; \
    useradd --system --uid 10001 --create-home app

COPY --from=builder /out /usr/local/bin/feishu-scim-sync

USER app
ENV RUST_LOG=info
EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/feishu-scim-sync"]
