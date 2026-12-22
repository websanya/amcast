# User-side local build Dockerfile.
# Note: Google Chrome and Widevine CDM are installed directly from Google's
# official apt repository at local build time and are NEVER redistributed
# in public container images.
FROM rust:1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY build.rs ./
COPY src ./src
COPY js ./js
COPY lexicon ./lexicon
RUN cargo build --release --locked

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl gnupg ffmpeg pulseaudio pulseaudio-utils tini \
    && install -m 0755 -d /etc/apt/keyrings \
    && curl -fsSL https://dl.google.com/linux/linux_signing_key.pub \
       | gpg --dearmor -o /etc/apt/keyrings/google-chrome.gpg \
    && echo "deb [arch=amd64 signed-by=/etc/apt/keyrings/google-chrome.gpg] http://dl.google.com/linux/chrome/deb/ stable main" \
       > /etc/apt/sources.list.d/google-chrome.list \
    && apt-get update && apt-get install -y --no-install-recommends google-chrome-stable \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -u 10001 -m -s /usr/sbin/nologin tonearm \
    && install -d -m 0700 -o tonearm -g tonearm /var/lib/tonearm/chrome-profile

COPY --from=builder /src/target/release/tonearm /usr/local/bin/tonearm

USER 10001:10001
ENV TONEARM_BIND=0.0.0.0:18102 \
    TONEARM_CHROME_PROFILE=/var/lib/tonearm/chrome-profile \
    TONEARM_PULSE_SINK=apple_music \
    RUST_LOG=info

EXPOSE 18102
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
  CMD curl -fsS http://127.0.0.1:18102/healthz || exit 1

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/tonearm"]
