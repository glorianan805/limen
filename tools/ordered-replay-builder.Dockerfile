FROM debian@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a
COPY debian-trixie.sources /etc/apt/sources.list.d/debian.sources
RUN apt-get update && apt-get install -y --no-install-recommends \
    gcc=4:14.2.0-1 g++=4:14.2.0-1 \
    && apt-get clean && rm -rf /var/lib/apt/lists/*
