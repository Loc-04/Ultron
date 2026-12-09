# Ultron Web client — dependency layer.
#
# Node runs *only* here. The Windows host has no node/npm, and installing one
# would mean an unsigned toolchain on a machine whose Smart App Control policy
# blocks exactly that. Docker builds the bundle; the runtime image copies the
# three files it produces.
#
# `npm ci` (not `npm install`) so the lockfile is authoritative: the bundle
# that ships is byte-for-byte reproducible from `package-lock.json`.
FROM node:22-alpine AS web-deps

WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund

FROM web-deps AS web

WORKDIR /web
COPY web/tsconfig.json web/vite.config.ts web/index.html ./
COPY web/src ./src
# `npm run build` runs `tsc --noEmit` first, so a type error fails the image
# build rather than shipping a broken bundle.
RUN npm run build && test -f dist/index.html
