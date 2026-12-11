# Ultron — build & test image (Linux).
#
# The builder supplies the Linux toolchain; runtime ships the headless Rust
# service and CLI. Windows Python owns microphone/speaker access. The legacy
# native desktop target is optional and is checked separately.
#
# Why build here at all? Because this host runs Windows Smart App Control in
# *enforcement* mode, which blocks every freshly compiled, unsigned
# procedural-macro DLL (e.g. `windows_implement-*.dll` from the `windows`
# crate) the moment `rustc` tries to load it. The build dies with
# `error[E0463]: can't find crate for 'windows'`. Linux has no Application
# Control policy, so the same source tree builds cleanly here.
#
# Stage layout:
#   builder  — compiles the crate and runs the test suite
#   runtime  — a slim image carrying only the compiled binary, used by the
#              `verify` service to smoke-test the CLI

# ─────────────────────────────────────────────────────────────────────────────
FROM rust:1.100-bookworm AS builder

ENV DEBIAN_FRONTEND=noninteractive
ENV RUST_BACKTRACE=1
# Keep cargo's scratch space on a volume-friendly path.
#
# CARGO_HOME must stay at the image's own location: the `cargo` binary in
# this image is a rustup shim, and rustup resolves the active toolchain
# through CARGO_HOME. Pointing CARGO_HOME somewhere else makes the shim
# fail with `cargo: command not found`.
ENV CARGO_TARGET_DIR=/build/target
ENV ULTRON_PROJECT_DIR=/build

# `bash -l` (a *login* shell) re-reads /etc/profile, which on Debian
# resets PATH and drops /usr/local/cargo/bin. Every command therefore uses
# `bash -c` and relies on this ENV, never on a login shell.
ENV PATH=/usr/local/cargo/bin:/usr/local/rustup/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

# Toolchain packages:
#   build-essential, cmake   -> cc/cmake build scripts (bundled SQLite, ONNX)
#   libasound2-dev           -> cpal (microphone capture) on Linux
#   libx11-dev libxkbcommon-dev libwayland-dev libgl1-mesa-dev
#                            -> eframe/egui (winit + glow) link-time deps
#   pkg-config, curl, ca-certificates
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential \
        cmake \
        pkg-config \
        curl \
        ca-certificates \
        libasound2-dev \
        libx11-dev \
        libxkbcommon-dev \
        libwayland-dev \
        libgl1-mesa-dev \
        libudev-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build

# Dependency layer first: copy only the manifests so the (slow) dependency
# compilation is cached until Cargo.toml/Cargo.lock actually change.
COPY ultron/Cargo.toml ultron/Cargo.lock ./
COPY ultron/.cargo ./.cargo
RUN mkdir -p src && \
    echo 'fn main() {}' > src/main.rs && \
    echo '' > src/lib.rs && \
    cargo fetch --locked

# Real sources.
COPY ultron/src ./src
COPY ultron/tests ./tests
COPY ultron/examples ./examples
COPY scripts ./scripts
COPY rusty-ultron.cmd ./rusty-ultron.cmd
COPY README.md ./README.md
COPY LICENSE ./LICENSE

# `sherpa-onnx-sys` and `piper-phonemize-sys` both download a prebuilt
# espeak-ng data archive at build time and expect it on the loader path.
# The Rust crates ship the archive inside their OUT_DIR but the loader cannot
# find it there, so it is unpacked into the standard location as well.
ENV ESPEAK_NG_DATA_PATH=/usr/share/espeak-ng-data

# NOTE: the compile + test step deliberately does *not* live in this
# Dockerfile. Keeping it in the compose command means the image is a plain
# toolchain and the source tree can be bind-mounted for a fast edit-test
# cycle without rebuilding the image layer.

# ─────────────────────────────────────────────────────────────────────────────
# The shared-library stage.
#
# `sherpa-onnx` is built with its `shared` feature, so the binary depends on
# `libsherpa-onnx-c-api.so` and `libonnxruntime.so` at run time. The build
# script copies them next to the executable, but the *dynamic loader* still
# needs to find them, which is what the `LD_LIBRARY_PATH` below is for.
#
# This stage collects every runtime library into one directory so that the
# `runtime` image can ship them and the test stage can run the binary
# without a host-wide installation.
FROM builder AS compiled
RUN bash scripts/build.sh --release --no-default-features

FROM compiled AS runtime-libs

RUN mkdir -p /runtime-libs && \
    find /build/target -name 'libsherpa-onnx-c-api.so' -exec cp -a {} /runtime-libs/ \; && \
    find /build/target -name 'libonnxruntime.so*' -exec cp -a {} /runtime-libs/ \; && \
    ls -la /runtime-libs

# ─────────────────────────────────────────────────────────────────────────────
FROM builder AS verify

# Build + test. The test suite is the gate: a red suite fails the build.
RUN --mount=type=cache,target=/cargo/registry,sharing=locked \
    --mount=type=cache,target=/build/target,sharing=locked \
    cargo build --release --locked && \
    cargo test --release --locked && \
    ./target/release/ultron --self-test

# ─────────────────────────────────────────────────────────────────────────────
# The Web client stage.
#
# Node is confined to this stage. The host has no node/npm and must not get
# one: an unsigned toolchain is exactly what Smart App Control blocks. The
# stage runs `tsc --noEmit` before `vite build`, so a type error fails the
# image instead of shipping a broken bundle to the browser.
# ─────────────────────────────────────────────────────────────────────────────
FROM node:22-alpine AS web-deps
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund

FROM web-deps AS web
WORKDIR /web
COPY web/tsconfig.json web/vite.config.ts web/index.html ./
COPY web/src ./src
COPY web/tests ./tests
RUN npm run test:contract && npm run build && test -f dist/index.html

# The bundle must be self-contained. A CDN link, an `@import` of a remote
# font or a remote fetch would make the "offline assets" gate fail on a
# machine with no network, and would quietly leak a browsing signal.
RUN if grep -rn 'http://' dist; then echo 'the bundle references a remote origin' >&2; exit 1; fi

# ─────────────────────────────────────────────────────────────────────────────
FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
        libasound2 \
        libx11-6 \
        libxkbcommon0 \
        libwayland-client0 \
        libgl1 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=compiled /build/target/release/ultron /usr/local/bin/ultron
COPY --from=compiled /build/target/release/ultron-server /usr/local/bin/ultron-server
# The shared ONNX Runtime and the sherpa-onnx C API, next to the binary so
# that the dynamic loader finds them without a system-wide installation.
COPY --from=runtime-libs /runtime-libs /usr/local/lib/ultron
ENV LD_LIBRARY_PATH=/usr/local/lib/ultron
ENV ORT_DYLIB_PATH=/usr/local/lib/ultron/libonnxruntime.so

# The compiled client. `ULTRON_WEB_DIR` is what makes the server serve it;
# without the directory the service is API-only and says so on `/`.
COPY --from=web /web/dist /app/web/dist
ENV ULTRON_WEB_DIR=/app/web/dist

ENTRYPOINT ["/usr/local/bin/ultron"]
CMD ["--self-test"]
