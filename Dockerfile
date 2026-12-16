# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends cmake clang libclang-dev \
    && rm -rf /var/lib/apt/lists/*
# GCC 12 fails on ggml's aarch64 fp16 intrinsics (target option mismatch); clang builds them.
ENV CC=clang CXX=clang++
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=ytt-target,target=/src/target \
    cargo build --release --locked -p ytt && cp target/release/ytt /ytt

FROM debian:bookworm-slim
ARG TARGETARCH
# WITH_PDF=0 drops pandoc + XeLaTeX (~500 MB) if you never ask for PDFs.
ARG WITH_PDF=1
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg ca-certificates curl \
    && if [ "$WITH_PDF" = 1 ]; then apt-get install -y --no-install-recommends \
         pandoc texlive-xetex texlive-latex-recommended texlive-latex-extra texlive-fonts-recommended lmodern; fi \
    && rm -rf /var/lib/apt/lists/*
# Standalone yt-dlp bundles its YouTube JS challenge solver, which runs on deno.
RUN case "$TARGETARCH" in arm64) f=yt-dlp_linux_aarch64 ;; *) f=yt-dlp_linux ;; esac \
    && curl -fsSL -o /usr/local/bin/yt-dlp "https://github.com/yt-dlp/yt-dlp/releases/latest/download/$f" \
    && chmod +x /usr/local/bin/yt-dlp
COPY --from=denoland/deno:bin /deno /usr/local/bin/deno
COPY --from=build /ytt /usr/local/bin/ytt
RUN useradd -m -u 10001 ytt && mkdir /data && chown ytt /data
USER ytt
ENV DATA_DIR=/data WHISPER_MODEL=/models/ggml-large-v3-turbo-q5_0.bin BIND=0.0.0.0:8787
EXPOSE 8787
CMD ["ytt", "serve"]
