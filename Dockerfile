# syntax=docker/dockerfile:1

FROM rust:1-trixie AS build
WORKDIR /src
COPY . .
# The cache mounts keep finished dependencies between builds.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p server && \
    cp target/release/server /server

FROM debian:trixie-slim
# The certificates are needed to download symbol files.
RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates && \
    rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /server /usr/local/bin/server
EXPOSE 5000
ENTRYPOINT ["server"]
