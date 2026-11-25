FROM coturn/coturn:4.19.2-r0@sha256:ccdbc51e6f072130b0fc9eebda21f8d026d0a25581746c52557e887818011a3f

# This deployment listens above 1023. Copy only the bytes so the upstream
# CAP_NET_BIND_SERVICE file capability cannot prevent exec with cap_drop: ALL.
USER root
RUN cat /usr/bin/turnserver > /usr/bin/turnserver.unprivileged \
    && chmod 0755 /usr/bin/turnserver.unprivileged \
    && mv -f /usr/bin/turnserver.unprivileged /usr/bin/turnserver
USER nobody:nogroup
