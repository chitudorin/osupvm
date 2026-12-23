FROM rust:1-alpine AS builder
RUN apk add --no-cache musl-dev ca-certificates
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates/osupvm-core ./crates/osupvm-core
COPY crates/osupvm-server ./crates/osupvm-server
COPY web ./web
RUN sed -i '/"crates\/osupvm-indexer",/d' Cargo.toml
RUN TARGET="$(rustc -vV | sed -n 's/^host: //p')" && \
    RUSTFLAGS="-C force-unwind-tables=no" cargo build --release --target "$TARGET" -p osupvm-server && \
    cp "target/$TARGET/release/osupvm-server" /osupvm-server && \
    mkdir -p /app/empty-data

FROM scratch
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=builder /osupvm-server /osupvm-server
COPY --from=builder /app/empty-data /app/data

ENV HOST=0.0.0.0
ENV PORT=8080
ENV DB_PATH=/app/data/osupvm.db
ENV DEV_MODE=false

EXPOSE 8080
ENTRYPOINT ["/osupvm-server"]
