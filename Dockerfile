# Multi-stage build for Ferrix Beats

FROM rust:1.100-bookworm AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    clang \
    libclang-dev \
    cmake \
    pkg-config \
    python3 \
    git \
    curl \
    xz-utils \
    unzip \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY Cargo.toml Cargo.lock build.rs ./
COPY cpp ./cpp
COPY src ./src

# Cache Cargo registry + target across rebuilds, cap jobs at 6 to limit peak RAM,
# and copy the binary out of the cache mount so the runtime stage can COPY it.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/app/target \
    jobs="$(nproc)"; \
    if [ "$jobs" -gt 6 ]; then jobs=6; fi; \
    cargo build --release --locked --jobs "$jobs" \
    && install -m 0755 target/release/ferrix-beats /usr/local/bin/ferrix-beats

FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    xz-utils \
    libstdc++6 \
    zlib1g \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Optional: --build-arg FFMPEG_SHA256=<hash> makes install.sh accept only that exact ffmpeg archive.
ARG FFMPEG_SHA256=
COPY install.sh /tmp/install.sh
RUN chmod +x /tmp/install.sh \
    && /tmp/install.sh /usr/local/bin \
    && rm -f /tmp/install.sh

COPY --from=builder /usr/local/bin/ferrix-beats /usr/local/bin/ferrix-beats
COPY locales ./locales
COPY config.toml ./config.toml

RUN useradd --create-home --shell /bin/sh ferrix \
    && mkdir -p /app/downloads \
    && chown -R ferrix:ferrix /app

ENV YTDLP_PATH=/usr/local/bin/yt-dlp \
    FFMPEG_PATH=/usr/local/bin/ffmpeg \
    RUST_LOG=info

USER ferrix

CMD ["ferrix-beats"]
