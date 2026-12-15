# Static server of the web app: web/build behind deploy/web/Caddyfile (strict CSP, /config.json
# from the environment). Build from the repository root:
#
#   docker build -f deploy/image/web.Dockerfile -t rustdrive-web:dev .
#
# Its build context is web.Dockerfile.dockerignore. The settings are read when the container
# starts, so one image serves any install (deploy/web/README.md).

FROM docker.io/library/node:22.23.3-alpine@sha256:0a7108bf6c7bf5de370ffb1a3ed6be93d405b43ff159f681a8d18c0e2bc2e402 AS build
WORKDIR /src
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM docker.io/library/caddy:2.11.9-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0
LABEL org.opencontainers.image.title="rustdrive-web" \
      org.opencontainers.image.description="Rustdrive web app" \
      org.opencontainers.image.source="https://github.com/CyberdyneCorp/rustdrive"
COPY deploy/web/Caddyfile /etc/caddy/Caddyfile
COPY --from=build /src/build /srv
