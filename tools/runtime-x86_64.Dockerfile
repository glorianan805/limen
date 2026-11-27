FROM debian@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a

ENV DEBIAN_FRONTEND=noninteractive

COPY debian-trixie.sources /etc/apt/sources.list.d/debian.sources

RUN apt-get update && apt-get install -y --no-install-recommends \
    libdrm2=2.4.124-2 \
    libxcb1=1.17.0-2+b1 \
    libxcb-dri3-0=1.17.0-2+b1 \
    libxcb-present0=1.17.0-2+b1 \
    libwine=10.0~repack-6 \
    wine64=10.0~repack-6 \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*
