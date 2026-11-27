FROM debian@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251

COPY debian.sources /etc/apt/sources.list.d/debian.sources

RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        bc=1.07.1-3 \
        bison=2:3.8.2+dfsg-1+b1 \
        build-essential=12.9 \
        cpio=2.13+dfsg-7.1 \
        flex=2.6.4-8.2 \
        libelf-dev=0.188-2.1 \
        libssl-dev=3.0.20-1~deb12u2 \
    && rm -rf /var/lib/apt/lists/*

COPY build.sh /usr/local/bin/limen-build-linux
ENTRYPOINT ["/usr/local/bin/limen-build-linux"]
