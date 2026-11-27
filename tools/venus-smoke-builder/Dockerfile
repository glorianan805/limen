FROM debian@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251

COPY debian.sources /etc/apt/sources.list.d/debian.sources

RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        glslang-tools=12.0.0-2 \
        libvulkan-dev=1.3.239.0-1 \
        musl-tools=1.2.3-1 \
    && rm -rf /var/lib/apt/lists/*
