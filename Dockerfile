# Docker environment for building and running rig from this checkout.
#
#   docker build -t rig-env:1.97.1 .
#
# The checkout is bind-mounted at /rig at run time (see rig-run.sh / rig-rebuild.sh).
FROM rust:1.97.1-slim

# crates.io via the rsproxy sparse mirror (reachable from this server).
RUN printf '%s\n' \
      '[source.crates-io]' \
      'replace-with = "rsproxy-sparse"' \
      '' \
      '[source.rsproxy-sparse]' \
      'registry = "sparse+https://rsproxy.cn/index/"' \
      > /usr/local/cargo/config.toml

# rust-toolchain.toml in the checkout pins 1.97.1 plus components/targets this
# slim image does not have. Pin the installed toolchain by name so rustup does
# not try to download them.
ENV RUSTUP_TOOLCHAIN=1.97.1-x86_64-unknown-linux-gnu

# Defaults for the mounted layout used by rig-run.sh.
ENV RIG_HOME=/righome \
    RIG_SOURCE=/rig

WORKDIR /rig
