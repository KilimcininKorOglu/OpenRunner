# The latest package updates on top of an image that has its tools.
ARG TOOLS
FROM ${TOOLS}
RUN apt-get update \
    && apt-get upgrade -y \
    && rm -rf /var/lib/apt/lists/*
