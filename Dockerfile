FROM rust:1-slim AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock* ./
COPY src ./src
RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /app/target/release/qq-music-api-rs /usr/local/bin/qq-music-api-rs
ENV HOST=0.0.0.0 PORT=3000
EXPOSE 3000
CMD ["qq-music-api-rs"]
