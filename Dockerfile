# Two images from one file, built in this folder.
#
#   docker build -t switchboard .                  the switchboard server
#   docker build -t runner --target runner .       a runner, for hosting agents on a server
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

FROM rust:1-bookworm AS source
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY migrations migrations

FROM source AS build
RUN cargo build --release --locked -p switchboard --bin switchboard

FROM source AS build-runner
RUN cargo build --release --locked -p runner

# Node, because the harnesses are started with npx.
FROM node:22-bookworm-slim AS runner
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git openssh-client curl ripgrep && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --create-home harbor && mkdir -p /data /work && chown harbor:harbor /data /work
COPY --from=build-runner /src/target/release/runner /src/target/release/mock-harness /usr/local/bin/
USER 10001
ENV HARBOR_SANDBOX=container HARBOR_HOME=/data HARBOR_AGENTS=/work
VOLUME ["/data", "/work"]
WORKDIR /work
ENTRYPOINT ["/usr/local/bin/runner"]
CMD ["run", "--config", "/data/runner.json"]

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --no-create-home switchboard
COPY --from=build /src/target/release/switchboard /usr/local/bin/switchboard
USER 10001
ENV SB_LISTEN=0.0.0.0:4600
EXPOSE 4600
ENTRYPOINT ["/usr/local/bin/switchboard"]
