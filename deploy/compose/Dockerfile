# Build context is staged by prepare.sh from installed release binaries.
FROM debian:trixie-slim AS base
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl git python3-minimal openssh-client procps \
    && rm -rf /var/lib/apt/lists/*
ENV LANG=C.UTF-8
ARG UID=1000
ARG GID=1000
RUN groupadd -o -g "${GID}" agentgrid && useradd -m -o -u "${UID}" -g agentgrid agentgrid
ENV HOME=/home/agentgrid
USER agentgrid

FROM base AS control-plane
COPY bin/agentgrid-control-plane /usr/local/bin/
COPY web/ /opt/web/
COPY cp-entrypoint gateway-bridge.py /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/cp-entrypoint"]

FROM base AS gateway
COPY bin/agentgrid-gateway /usr/local/bin/
COPY gateway-bridge.py /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/gateway-bridge.py", "listen"]

FROM base AS node
USER root
# Local speech models use a virtualenv and the complete Python standard library.
RUN apt-get update && apt-get install -y --no-install-recommends \
    python3 python3-venv libgomp1 libsndfile1 \
    && rm -rf /var/lib/apt/lists/*
USER agentgrid
COPY bin/agentgrid-node-daemon bin/adapter-* bin/docker opencode /usr/local/bin/
COPY node-entrypoint /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/node-entrypoint"]

FROM base AS opencode
COPY bin/opencode /usr/local/bin/
WORKDIR /home/agentgrid
ENTRYPOINT ["opencode", "serve", "--service"]

FROM base AS cloudflared
COPY bin/cloudflared /usr/local/bin/
ENTRYPOINT ["cloudflared", "tunnel", "--no-autoupdate"]
