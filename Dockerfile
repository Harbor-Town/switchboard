# The switchboard server as an image: `docker build -t switchboard .` in this folder.
# It needs DATABASE_URL and SB_ADMIN_TOKEN, and SB_LISTEN is already 0.0.0.0:4600; see crates/switchboard/src/main.rs.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY migrations migrations
RUN cargo build --release --locked -p switchboard --bin switchboard

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --no-create-home switchboard
COPY --from=build /src/target/release/switchboard /usr/local/bin/switchboard
USER 10001
ENV SB_LISTEN=0.0.0.0:4600
EXPOSE 4600
ENTRYPOINT ["/usr/local/bin/switchboard"]
