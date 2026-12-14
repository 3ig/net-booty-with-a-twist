# NetBooty server: the responder, the web page and the API in one program.
# Build from the repo root:
#   docker build -f server/Dockerfile -t netbooty-server .
FROM rust:1.99-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
# Use the image's toolchain (the repo's toolchain file also lists UEFI targets this build doesn't need).
ENV RUSTUP_TOOLCHAIN=1.99.0
RUN cargo build --release --locked -p netbooty-server

FROM alpine:3
# uid 10001 matches the former responder user, so existing volumes keep working.
RUN addgroup -g 10000 netbooty \
 && adduser -D -H -u 10001 -G netbooty netbooty \
 && mkdir -p /data/key /data/state
COPY --from=build /src/target/release/netbooty-server /usr/local/bin/netbooty-server
# Started as root, the server opens its ping socket, takes ownership of /data
# and continues as this user. `docker compose exec netbooty netbooty-server …`
# switches to it too, so the files it writes stay the server's.
ENV NETBOOTY_DATA=/data NETBOOTY_USER=10001:10000
EXPOSE 8470 47000/udp
CMD ["netbooty-server", "serve"]
