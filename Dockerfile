# Rust services: API, source ingestion, combined liveness/exit, IP attributes.
# The only non-Rust runtime left is the pinned Sub-Store converter, which runs
# on demand (never resident) and is kept behind the same `converter.mjs` contract.

FROM --platform=$BUILDPLATFORM node:22-alpine AS frontend
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci
COPY index.html tsconfig.json vite.config.ts ./
COPY public ./public
COPY src ./src
RUN npm run build

FROM node:22.14.0-alpine3.21 AS source-converter
WORKDIR /converter
COPY services/node-source-converter/package*.json ./
RUN npm ci --omit=dev --ignore-scripts
COPY services/node-source-converter/converter.mjs ./
COPY services/node-source-converter/vendor ./vendor

FROM rust:1-alpine AS backend
RUN apk add --no-cache musl-dev build-base perl
WORKDIR /build/backend-rust
COPY backend-rust/Cargo.toml backend-rust/Cargo.lock ./
COPY backend-rust/src ./src
COPY backend-rust/db ./db
RUN cargo build --locked --release --bins

FROM ghcr.io/xtls/xray-core:26.10.21 AS xray
FROM metacubex/mihomo:v1.19.27 AS mihomo

FROM alpine:3.21
RUN apk add --no-cache ca-certificates tzdata libstdc++ \
 && adduser -D -u 1000 -h /home/node node
WORKDIR /app
COPY --from=backend /build/backend-rust/target/release/api /usr/local/bin/api
COPY --from=backend /build/backend-rust/target/release/node-source /usr/local/bin/node-source
COPY --from=backend /build/backend-rust/target/release/node-liveness /usr/local/bin/node-liveness
COPY --from=backend /build/backend-rust/target/release/node-attributes /usr/local/bin/node-attributes
COPY --from=source-converter /usr/local/bin/node /usr/local/bin/node
COPY --from=source-converter /converter /app/services/node-source-converter
COPY --from=xray /usr/local/bin/xray /usr/local/bin/xray
COPY --from=mihomo /mihomo /usr/local/bin/mihomo
COPY --from=frontend /app/dist /app/public
COPY backend-rust/db /app/db
RUN chown -R node:node /app
ENV PUBLIC_DIR=/app/public \
    SOURCE_CONVERTER=/app/services/node-source-converter/converter.mjs \
    API_HOST=0.0.0.0 \
    API_PORT=3001 \
    TZ=Asia/Shanghai \
    SUBS_CHECK_DIR=/data/sub \
    KERNEL_MEMLIMIT=64MiB \
    SOURCE_CONVERT_CHUNK_SIZE=5000 \
    SOURCE_NODE_HEAP_MB=128
USER node
EXPOSE 3001
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD wget -q -O /dev/null http://127.0.0.1:3001/api/health || exit 1
CMD ["api"]
