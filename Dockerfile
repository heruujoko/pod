# The production image, which contains only the service binary.
# It also runs the mock upstream (`--mode mock-upstream`) for local verification. pod:example:line

FROM rust:1.90-bookworm AS chef
# The newest version that supports Rust 1.90.
RUN cargo install cargo-chef --version 0.1.78 --locked
WORKDIR /build

# Reduces the workspace to its dependencies, so that source edits do not invalidate their build.
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
# The [[bin]] name in crates/service/Cargo.toml.
ARG BIN=pod-service
COPY --from=planner /build/recipe.json .
RUN cargo chef cook --release --locked --package service --recipe-path recipe.json
COPY . .
RUN cargo build --release --locked --package service --bin "$BIN" \
    && cp "target/release/$BIN" /service

# Provides glibc and CA certificates, but no shell.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=builder /service /usr/local/bin/service
# Numeric, so that Kubernetes can enforce runAsNonRoot.
USER 65532:65532
EXPOSE 8080 50051
ENTRYPOINT ["/usr/local/bin/service"]
