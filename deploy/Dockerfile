# Two images from one file:
#   docker build -f deploy/Dockerfile --target ingest -t challenger-ingest .
#   docker build -f deploy/Dockerfile --target light  -t challenger-light .

FROM node:22-slim AS web
# The pnpm that wrote pnpm-lock.yaml (lockfileVersion 9.0).
RUN corepack enable && corepack prepare pnpm@10.29.3 --activate
WORKDIR /src/crates/ingest-dash/web
COPY crates/ingest-dash/web/ ./
RUN pnpm install --frozen-lockfile && pnpm build

# Same Debian as the runtime image, so glibc and OpenSSL match.
FROM rust:1.89-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
COPY --from=web /src/crates/ingest-dash/web/dist crates/ingest-dash/web/dist
RUN cargo build --release -p challenger-ingest

FROM rust:1.89-slim-bookworm AS light-build
RUN apt-get update && apt-get install -y --no-install-recommends git make perl pkg-config libssl-dev clang cmake \
    && rm -rf /var/lib/apt/lists/*
RUN cargo install --locked --git https://github.com/LJ-XRPL/challenger --rev 8087981f1622d3bbf16c6fb14968bf61883aeb6a xrpl-light-client --root /out

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --home-dir /home/xrpl xrpl \
    && mkdir /data /home/xrpl/.challenger-light \
    && chown xrpl:xrpl /data /home/xrpl/.challenger-light
USER xrpl
WORKDIR /data
VOLUME /data

FROM runtime AS ingest
COPY --from=build /src/target/release/challenger-ingest /usr/local/bin/challenger-ingest
EXPOSE 8080
ENTRYPOINT ["challenger-ingest"]
CMD ["run", "--listen", "0.0.0.0:8080"]

FROM runtime AS light
COPY --from=light-build /out/bin/challenger-light /usr/local/bin/challenger-light
ENTRYPOINT ["challenger-light"]
CMD ["--no-tui", "--network", "mainnet", "--rpc", "127.0.0.1:5005"]
