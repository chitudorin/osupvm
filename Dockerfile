FROM rust:1-slim-bookworm AS builder
RUN apt-get update && apt-get install -y --no-install-recommends git ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release -p osupvm-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/osupvm-server /usr/local/bin/osupvm-server
COPY web ./web
RUN mkdir -p /app/data/charts

ENV HOST=0.0.0.0
ENV PORT=8080
ENV DB_PATH=/app/data/osupvm.db
ENV CHARTS_DIR=/app/data/charts
ENV WEB_DIR=/app/web
ENV DEV_MODE=false

EXPOSE 8080
CMD ["osupvm-server"]
