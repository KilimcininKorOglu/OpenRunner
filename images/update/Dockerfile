# The latest package updates on top of an image that has its tools.
ARG TOOLS
FROM ${TOOLS}
# Set here, because a change of ../Dockerfile makes every server download the
# tools again.
LABEL org.opencontainers.image.source="https://github.com/Open-Runner/OpenRunner"
RUN apt-get update \
    && apt-get upgrade -y \
    && rm -rf /var/lib/apt/lists/*
