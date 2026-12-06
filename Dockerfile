# Multi-stage build for the market-making agent (`mm`). Base images are pinned by manifest-list digest so
# the same Dockerfile builds on linux/amd64 and linux/arm64.

FROM rust:1.98.0-slim-bookworm@sha256:1469a27c125cb5a3aebfa4f4e4665d935b02fb72cc093b2c974b3d740e43f157 AS builder

WORKDIR /build

# Layer 1: manifests only, so dependency compilation is cached independently of
# the real source. The crate list is fixed by the spec.
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates/mm-core/Cargo.toml crates/mm-core/
COPY crates/mm-sim/Cargo.toml crates/mm-sim/
COPY crates/mm-lab/Cargo.toml crates/mm-lab/
COPY crates/mm-venue/Cargo.toml crates/mm-venue/
COPY crates/mm-cli/Cargo.toml crates/mm-cli/

# Stub sources so cargo can build the dependency graph. mm-cli is the `mm`
# binary; the other four crates are libraries.
RUN mkdir -p crates/mm-core/src crates/mm-sim/src crates/mm-lab/src crates/mm-venue/src crates/mm-cli/src \
    && touch crates/mm-core/src/lib.rs crates/mm-sim/src/lib.rs crates/mm-lab/src/lib.rs crates/mm-venue/src/lib.rs \
    && printf 'fn main() {}\n' > crates/mm-cli/src/main.rs

RUN cargo build --release --locked -p mm-cli

# Layer 2: real sources. Touch them so cargo does not trust the stub artifacts'
# timestamps and rebuilds every workspace crate.
COPY crates ./crates
RUN find crates -name '*.rs' -exec touch {} + \
    && cargo build --release --locked -p mm-cli

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e

RUN groupadd --gid 10001 app \
    && useradd --uid 10001 --gid 10001 --create-home --no-log-init app

WORKDIR /app

COPY --from=builder /build/target/release/mm /usr/local/bin/mm
COPY --chown=app:app config ./config
COPY --chown=app:app scenarios ./scenarios

# mm redteam writes findings into scenarios/found/, mm bench/demo write reports/.
RUN mkdir -p reports scenarios/found \
    && chown -R app:app reports scenarios/found

USER app

ENTRYPOINT ["mm"]
CMD ["demo"]
