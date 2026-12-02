# Two images from one file, built in this folder.
#
#   docker build -t switchboard .                  the switchboard server
#   docker build -t runner --target runner .       a runner, for hosting agents on a server
#
# It needs BuildKit, which Docker Desktop and Docker Engine use by default; a Docker without the buildx plugin (as
# Homebrew's) needs it installed: `brew install docker-buildx`, and `"cliPluginsExtraDirs":
# ["/opt/homebrew/lib/docker/cli-plugins"]` in ~/.docker/config.json.
#
# The server needs DATABASE_URL and SB_ADMIN_TOKEN, and SB_LISTEN is already 0.0.0.0:4600; see
# crates/switchboard/src/main.rs.
#
# The runner needs HARBOR_URL and HARBOR_RUNNER_TOKEN, and whatever key its harness signs in with (ANTHROPIC_API_KEY,
# OPENAI_API_KEY, GEMINI_API_KEY). Its settings are kept in /data and its agents work in /work: mount a volume on each
# to keep them. The container is the sandbox, so nothing of the machine it runs on is in reach unless it is mounted.
#
#   docker run -d -e HARBOR_URL=https://switchboard.example -e HARBOR_RUNNER_TOKEN -e ANTHROPIC_API_KEY \
#     -v harbor-runner:/data -v harbor-work:/work runner

# The programs are compiled on the building machine's own kind for the image's kind: an arm64 image built on an x86
# machine is cross-compiled, which is many times faster than compiling under emulation. Built for its own kind, as
# on the hosted server, nothing extra is installed.
FROM --platform=$BUILDPLATFORM rust:1-bookworm AS source
ARG TARGETARCH
RUN set -eu; \
    want=${TARGETARCH:-$(dpkg --print-architecture)}; \
    case "$want" in \
      amd64) triple=x86_64-unknown-linux-gnu; gcc=x86-64-linux-gnu ;; \
      arm64) triple=aarch64-unknown-linux-gnu; gcc=aarch64-linux-gnu ;; \
      *) echo "no build for $want"; exit 1 ;; \
    esac; \
    if [ "$want" != "$(dpkg --print-architecture)" ]; then \
      apt-get update && apt-get install -y --no-install-recommends "gcc-$gcc" "libc6-dev-$want-cross" && rm -rf /var/lib/apt/lists/*; \
    fi; \
    rustup target add "$triple"; \
    echo "$triple" > /triple
# Each kind's linker and C compiler (ring has some C), named as Debian names them, native or cross.
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY migrations migrations

FROM source AS build
RUN cargo build --release --locked --target "$(cat /triple)" -p switchboard --bin switchboard \
    && mkdir /out && cp "target/$(cat /triple)/release/switchboard" /out/

FROM source AS build-runner
RUN cargo build --release --locked --target "$(cat /triple)" -p runner \
    && mkdir /out && cp "target/$(cat /triple)/release/runner" "target/$(cat /triple)/release/mock-harness" /out/

# Node, because the harnesses are started with npx.
FROM node:22-bookworm-slim AS runner
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git openssh-client curl ripgrep && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --create-home harbor && mkdir -p /data /work && chown harbor:harbor /data /work
COPY --from=build-runner /out/runner /out/mock-harness /usr/local/bin/
USER 10001
ENV HARBOR_SANDBOX=container HARBOR_HOME=/data HARBOR_AGENTS=/work
VOLUME ["/data", "/work"]
WORKDIR /work
ENTRYPOINT ["/usr/local/bin/runner"]
CMD ["run", "--config", "/data/runner.json"]

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --no-create-home switchboard
COPY --from=build /out/switchboard /usr/local/bin/switchboard
USER 10001
ENV SB_LISTEN=0.0.0.0:4600
EXPOSE 4600
ENTRYPOINT ["/usr/local/bin/switchboard"]
