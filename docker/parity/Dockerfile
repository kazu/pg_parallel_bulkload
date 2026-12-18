FROM ppbl-t1:0
RUN ulimit -v 4194304; apt-get update && apt-get install -y --no-install-recommends gdb \
    && rm -rf /var/lib/apt/lists/*
