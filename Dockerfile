FROM docker.io/library/rust:1-slim-bookworm AS build
WORKDIR /src
# Build dependencies first so code changes reuse the cached layer.
COPY server/Cargo.toml server/Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked && rm -rf src
COPY server/ ./
RUN touch src/main.rs && cargo build --release --locked

FROM docker.io/library/debian:bookworm-slim
RUN useradd --system --uid 10001 klepsydra
COPY --from=build /src/target/release/klepsydra /usr/local/bin/klepsydra
USER klepsydra
EXPOSE 3000
CMD ["klepsydra"]
