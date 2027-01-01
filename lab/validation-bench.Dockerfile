# Match the Debian release in the Validation Bench v0.1 task images.
FROM rust:1-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY examples examples
RUN cargo build --locked --release

FROM scratch
COPY --from=build /build/target/release/kansa /kansa
