FROM ubuntu:24.04
RUN groupadd --gid 10001 signal && useradd --system --uid 10001 --gid signal signal \
    && install -d -o signal -g signal -m 0700 /data
COPY --chmod=0755 bin/desk-signal /usr/local/bin/desk-signal
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/desk-signal"]
CMD ["--db","/data/desk.sqlite3","serve","--listen","0.0.0.0:8787"]
