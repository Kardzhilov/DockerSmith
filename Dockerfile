FROM rust:1-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --locked --release

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates openssh-client \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/dockersmith /usr/local/bin/dockersmith
ENV DOCKERSMITH_CONFIG=/config/config.toml \
    DOCKERSMITH_STATE=/config/state.json
VOLUME ["/config"]
ENTRYPOINT ["dockersmith"]
CMD ["watch"]