# CI and the release job replace this stage with prebuilt binaries via
# `--build-context build=<dir>`, laid out as `out/<amd64|arm64>/dbmcp`.
FROM rust:1.100.1-trixie@sha256:d8efef4176c256ac3b3a94cb964ce570e37906df5a818b4e8a0993a886b5932f AS build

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

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd

ARG TARGETARCH

LABEL org.opencontainers.image.title="dbmcp" \
      org.opencontainers.image.description="The privacy first MCP server for SQL databases." \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.source="https://github.com/haymon-ai/dbmcp" \
      io.modelcontextprotocol.server.name="ai.haymon/dbmcp"

COPY --from=build /out/${TARGETARCH}/dbmcp /dbmcp

ENV DBMCP_INSTALL_CHANNEL=docker

ENTRYPOINT ["/dbmcp"]
