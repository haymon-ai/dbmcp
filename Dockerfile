# CI and the release job replace this stage with prebuilt binaries via
# `--build-context build=<dir>`, laid out as `out/<amd64|arm64>/dbmcp`.
FROM rust:1.100.1-trixie@sha256:81a87d0b3d296888fc77f27fa8cd09a17b211a77f029254cbd6e67d148ec4539 AS build

ARG TARGETARCH

WORKDIR /src

COPY . .

# Cache mounts are shared across platforms, so `target/` is keyed by arch.
# `/root/.cache` holds the ONNX Runtime archive that ort downloads.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/root/.cache \
    --mount=type=cache,id=target-${TARGETARCH},target=/src/target \
    cargo build --release --locked && \
    mkdir -p "/out/${TARGETARCH}" && \
    cp target/release/dbmcp "/out/${TARGETARCH}/dbmcp"

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:29ee70762214fe8190cea04ef1c0a84a8365879e047ce8f911ae5a5ab2355fa2

ARG TARGETARCH

LABEL org.opencontainers.image.title="dbmcp" \
      org.opencontainers.image.description="The privacy first MCP server for SQL databases." \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.source="https://github.com/haymon-ai/dbmcp" \
      io.modelcontextprotocol.server.name="ai.haymon/dbmcp"

COPY --from=build /out/${TARGETARCH}/dbmcp /dbmcp

ENV DBMCP_INSTALL_CHANNEL=docker

ENTRYPOINT ["/dbmcp"]
