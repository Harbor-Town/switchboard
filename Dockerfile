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
# Inside it the runner is root and agents are another user, so /data is not theirs to read. It needs capabilities Docker
# gives by default: SETUID and SETGID to start agents as their user, CHOWN to take /data and give /work at start, KILL
# to stop them. Do not start it with `--cap-drop ALL`, nor with `--privileged`, the Docker socket mounted, or the
# host's network or process ids: those make root in here root on the machine. Where root is refused (Kubernetes'
# "restricted" pods, OpenShift), start it as 10001 (`--user`): it runs, and says agents can then read its token.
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
# Each kind's linker and C compiler (aws-lc-sys, under rustls, is C), named as Debian names them, native or cross.
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY migrations migrations

FROM source AS build
RUN cargo build --release --locked --target "$(cat /triple)" -p switchboard --bin switchboard -p harbor --bin harbor \
    && mkdir /out && cp "target/$(cat /triple)/release/switchboard" "target/$(cat /triple)/release/harbor" /out/

FROM source AS build-runner
RUN cargo build --release --locked --target "$(cat /triple)" -p runner -p harbor \
    && mkdir /out && cp "target/$(cat /triple)/release/runner" "target/$(cat /triple)/release/harbor" \
       "target/$(cat /triple)/release/mock-harness" /out/

# Node, because the harnesses are started with npx.
FROM node:22-bookworm-slim AS runner
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git openssh-client curl ripgrep && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --create-home harbor && mkdir -p /data /work && chown harbor:harbor /work && chmod 700 /data
# harbor is there for `harbor runner ...`, which is how every message of the runner names its commands.
COPY --from=build-runner /out/runner /out/harbor /out/mock-harness /usr/local/bin/
# The runner is root and starts each harness as `harbor`, so an agent can neither read nor change what is in /data:
# the runner's settings, and its token if it keeps one. /work and its own home are all `harbor` can write. Started
# as another user (`--user`), the runner and its agents are one user as they were, and it says so.
ENV HARBOR_SANDBOX=container HARBOR_HOME=/data HARBOR_AGENTS=/work HARBOR_AGENT_UID=10001 HARBOR_AGENT_HOME=/home/harbor
VOLUME ["/data", "/work"]
WORKDIR /work
ENTRYPOINT ["/usr/local/bin/runner"]
CMD ["run", "--config", "/data/runner.toml"]

FROM debian:bookworm-slim
# The certificates the switchboard trusts when it calls out (the issuer's keys): reqwest uses the system's.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home switchboard
# harbor is for the machine the container runs on: the installer copies it out (install/switchboard.sh).
COPY --from=build /out/switchboard /out/harbor /usr/local/bin/
USER 10001
ENV SB_LISTEN=0.0.0.0:4600
EXPOSE 4600
ENTRYPOINT ["/usr/local/bin/switchboard"]
