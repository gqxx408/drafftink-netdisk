ARG RUST_IMAGE=rust:1-bookworm
ARG DEBIAN_IMAGE=debian:bookworm-slim

# 公共运行底座：只放用户、目录与元数据，不放任何二进制。
FROM ${DEBIAN_IMAGE} AS runtime-base
RUN groupadd -g 10001 netdisk \
    && useradd -u 10001 -g netdisk -m netdisk \
    && mkdir -p /data/id-keys /data/drive-keys /data/capability \
    && chown -R netdisk:netdisk /data
EXPOSE 8080
ENTRYPOINT ["netdisk-api"]

# 方式一：在 Docker 里用 Rust 官方/镜像基础镜像编译（默认）。
FROM ${RUST_IMAGE} AS builder
# 基础镜像自带 cc；rusqlite bundled 不需要系统 SQLite，也不依赖 pkg-config。
WORKDIR /src

# 两个仓库外路径依赖由 compose 的 additional_contexts 注入。
# Cargo.toml 使用 ../drafftink-contracts / ../drafftink-id，因此必须放到 /src 的父目录。
COPY --from=contracts . /drafftink-contracts
COPY --from=id . /drafftink-id
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p netdisk-api

FROM runtime-base AS runtime
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=builder /src/target/release/netdisk-api /usr/local/bin/netdisk-api
USER netdisk

# 方式二：宿主机已 release 编译好，Docker 只负责打包，不需要在镜像里获取 Rust。
# 适合本机无法拉取 Rust 基础镜像或 crates.io 索引的场景；本地 compose 的 http Silo 不依赖 CA。
FROM runtime-base AS runtime-host
ARG HOST_BINARY=target/release/netdisk-api
COPY ${HOST_BINARY} /usr/local/bin/netdisk-api
USER netdisk
