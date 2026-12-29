# Runner Manager in server mode: web UI + Docker autoscaler (see README, "Server mode").
#   docker build -t runner-manager .
FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY icons ./icons
COPY profiles ./profiles
RUN cargo build --release --locked --no-default-features

FROM debian:trixie-slim
# gh: GitHub access; the sign-in in the web UI is gh's own, kept in the volume. The docker CLI talks to the host's Docker through the socket.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates gh \
    && rm -rf /var/lib/apt/lists/*
COPY --from=docker:cli /usr/local/bin/docker /usr/local/bin/docker
# BuildKit for the profile image builds (docker build without buildx falls back to the deprecated builder)
COPY --from=docker/buildx-bin /buildx /usr/libexec/docker/cli-plugins/docker-buildx
COPY --from=build /src/target/release/runner-manager /usr/local/bin/runner-manager
ENV RM_DATA=/data GH_CONFIG_DIR=/data/gh RM_BIND=0.0.0.0:8080
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=60s --timeout=5s CMD ["bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/8080"]
ENTRYPOINT ["runner-manager", "--serve"]
