# syntax=docker/dockerfile:1.12
#
# Tidegate's server: one image for every environment, configured by its environment (see
# docs/deploy.md). `docker build .` builds it; `docker compose up --build` runs it with Postgres.

# The web app (`dist/client`), built on Node.
FROM node:26-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5 AS web
WORKDIR /src
# Node 26 ships no corepack, so pnpm comes from npm, at the version package.json pins.
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml .npmrc ./
RUN npm install --global "$(node -p 'require("./package.json").packageManager')" \
  && pnpm install --frozen-lockfile
COPY index.html vite.config.ts tsconfig.json ./
COPY src src
COPY web web
RUN pnpm exec vite build

# The server's binary, built on Rust from the committed query data (`.sqlx`), so the build needs
# no database. Cargo's downloads and build directory are cache mounts, so a rebuild on the same
# machine compiles only what changed; the binary is copied out of the cache to be kept.
#
# The image's digest pins the compiler: Rust 1.100.1, as rust-toolchain.toml does (keep the two
# in step). The toolchain file isn't copied in, since rustup would then download the components
# it names, rustfmt and clippy, which the build doesn't use, on every build.
FROM rust:1.100-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS server
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY .sqlx .sqlx
COPY crates crates
ENV SQLX_OFFLINE=true
RUN --mount=type=cache,target=/usr/local/cargo/registry \
  --mount=type=cache,target=/src/target \
  cargo build --release --locked --bin tidegate \
  && cp target/release/tidegate /tidegate

# The image: the binary and the web app's build, as an unprivileged user, with no shell. Distroless
# `cc` carries glibc and the system's certificate authorities, which the server trusts when it
# calls Google's token endpoint.
FROM gcr.io/distroless/cc-debian13@sha256:d3060f1f46d2e4b2e11b5dfc1244df4402ec9f3e3cc2ecca5eae6bd1ee76890a

# The repository the image is built from. GitHub's registry links the package to it, which is what
# lets this repository's workflows publish it. A release's build adds its version and commit.
LABEL org.opencontainers.image.source=https://github.com/attunehq/tidegate \
  org.opencontainers.image.title=Tidegate \
  org.opencontainers.image.description="Spend budgets and reporting for usage-priced third-party APIs." \
  org.opencontainers.image.licenses=Apache-2.0

# Amazon RDS's certificate authorities, so a DATABASE_URL with `sslmode=verify-full` verifies an
# RDS or Aurora server. Readable by everyone: a remote file is otherwise only root's.
ADD --chmod=644 --checksum=sha256:90a6f1a7978a1b1b096dca6c57511ca48d3b8cf052f8e704baf358f34ea2f21b \
  https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem /etc/ssl/certs/rds-global-bundle.pem
# glibc's allocator returns a block of at least MALLOC_MMAP_THRESHOLD_ bytes to the system as soon as
# it is freed. 128 KiB is its default, but unless this is set it raises that to the largest block
# freed so far. After one GitHub webhook of 25 MiB, each thread would then keep freed buffers of
# that size for itself, which add up to more memory than docs/deploy.md recommends.
ENV PORT=8080 \
  CLIENT_DIR=/app/client \
  MALLOC_MMAP_THRESHOLD_=131072 \
  PGSSLROOTCERT=/etc/ssl/certs/rds-global-bundle.pem
COPY --from=server /tidegate /app/tidegate
COPY --from=web /src/dist/client /app/client
# uid 1000, as the Node image's `node` user was, which the deploy's security context may expect.
USER 1000:1000
EXPOSE 8080
# `serve` by default; `migrate` applies the database's migrations and exits, `check-ready` asks
# the running server whether it is ready, and `create-organization` makes an organization.
ENTRYPOINT ["/app/tidegate"]
CMD ["serve"]
