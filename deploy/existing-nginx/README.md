# 复用现有 Nginx 部署 DeskStream

本例适用于已通过 Docker 运行 Nginx、由它持有站点证书及监听公网 80/443 的 Linux 主机。DeskStream 仅新增 `signal` 和 `turn` 两个容器。Nginx 经共享 Docker 网络连接信令；coturn 直接使用宿主网络。以下命令在源码仓库或 Linux 发行包的**顶层目录**执行，使用有 Docker 权限且可保护备份的管理员账户。[两容器 Compose](compose.yaml) · [独立站点配置](site.conf.example)

## 接入现有代理

1. 将业务域名的 A 记录指向服务器的公网 IPv4，确认 Nginx 现有证书覆盖该域名。云防火墙和主机防火墙放行 TCP 3478、UDP 3478 及 UDP 49160–49200，已有 HTTPS 入口继续使用 443/TCP。一对一 NAT 下，中继 UDP 端口需要保留原端口号映射到宿主机。
2. 查明 Nginx 容器和它使用的自定义 Docker 网络。在同一个管理 shell 中填写实际值。以下示例地址为文档专用地址。

```sh
proxy_container=nginx
docker inspect --format '{{range $name, $network := .NetworkSettings.Networks}}{{println $name}}{{end}}' "$proxy_container"
export DESK_PROXY_NETWORK=nginx_proxy
docker network inspect "$DESK_PROXY_NETWORK" --format '{{.Name}} {{.Driver}}'
domain=stream.example.com
dc() { docker compose -f deploy/existing-nginx/compose.yaml "$@"; }
```

3. 新部署首次初始化配置。网卡直接持有公网地址时省略 `--bind-ip`。迁移现有部署时，将保存的 `config/` 按原权限还原至 `deploy/config/`，保留原 TURN 共享密钥及与公网映射相符的地址。父目录权限为 `0700`，其中的配置文件可由非 root 容器通过独立只读挂载读取。

```sh
umask 077
python3 deploy/configure.py "$domain" 203.0.113.10 --bind-ip 10.0.0.5
dc config -q
dc config --services
```

4. 上一条输出应只有 `signal` 和 `turn`。项目名默认是 `deskstream-cloud`，SQLite 位于项目卷 `deskstream-cloud_signal_data`。接管既有部署前，用 `docker volume inspect deskstream-cloud_signal_data` 核对原卷和项目名，并保留在线快照。启动后先从宿主回环验证信令。

```sh
dc up -d --build
dc ps
curl --fail http://127.0.0.1:18787/healthz
```

5. 将 `deploy/existing-nginx/site.conf.example` 复制为现有 Nginx 的 `http` 上下文所包含的独立站点文件，例如挂载的 `conf.d/deskstream.conf`。将所有 `stream.example.com` 替换为业务域名，并填写 **Nginx 容器内** 的证书链及私钥路径。模板使用 Docker DNS，在信令容器重建后重新解析其地址；WebSocket 一次性票据所在路径关闭请求日志。按以下顺序检查和加载站点。

```sh
docker exec "$proxy_container" nginx -t && docker exec "$proxy_container" nginx -s reload
curl --fail "https://$domain/healthz"
for service in signal turn; do
  dc exec -T "$service" sh -c 'id -u; grep -E "^(CapEff|CapBnd|NoNewPrivs):" /proc/1/status'
done
```

健康端点应返回 `{"status":"ok"}`；两个容器的 UID 均应非零，`CapEff` 和 `CapBnd` 应全零，`NoNewPrivs` 应为 1。新库可执行 `dc exec signal desk-signal --db /data/desk.sqlite3 user add alice`，在提示时输入密码。两个 Windows 端使用同一账号登录业务域名，依次核对设备在线、启用主机后可连接、默认 ICE 实选路径和强制中继时两端显示的 `relay`。测试中继时确认视频和音频计数增长；测试跨 NAT 直连时将端点置于两个独立网络。

## 在线备份与隔离恢复

以下命令在同一个管理 shell 中运行。在线快照和 TURN 配置只保存在管理员私有的目录内。Nginx 证书仍由现有站点的证书备份或签发流程管理。重建同一部署还需保留站点配置和 Docker 网络名。

```sh
set -e
umask 077
install -d -m 0700 backups
snap=$(mktemp -d "$PWD/backups/deskstream.XXXXXXXX")
name=$(basename "$snap").sqlite3
dc exec -T signal desk-signal --db /data/desk.sqlite3 backup "/data/$name"
dc exec -T signal cat "/data/$name" > "$snap/desk.sqlite3"
tar -czf "$snap/config.tar.gz" -C deploy config
(cd "$snap" && sha256sum desk.sqlite3 config.tar.gz > SHA256SUMS && sha256sum -c SHA256SUMS)
dc exec -T signal rm -- "/data/$name"
```

恢复演练用当前信令镜像启动单个临时容器，关闭其网络并挂载专用数据卷。将 `account` 设为备份中已存在的账号。命令从备份读取设备，即使该账号尚未绑定设备也应返回成功。

```sh
account=alice
image=$(dc images -q signal)
restore_volume=$(docker volume create)
docker run --rm -i --network none --read-only --cap-drop ALL --security-opt no-new-privileges=true \
  --mount "type=volume,src=$restore_volume,dst=/data" --entrypoint sh "$image" -ec \
  'umask 077; test ! -e /data/desk.sqlite3; cat > /data/desk.sqlite3; exec desk-signal --db /data/desk.sqlite3 device list "$1"' \
  sh "$account" < "$snap/desk.sqlite3"
docker volume rm "$restore_volume"
```

实际迁移时，把管理员备份转移到新主机并将 `snap` 指向其绝对路径。进入发行包顶层，按前文设置代理网络、`dc` 和 `account`。在服务首次启动前运行以下命令，恢复到该项目的新数据卷。已有配置目录或数据库会让流程停止。

```sh
set -e
umask 077
(cd "$snap" && sha256sum -c SHA256SUMS)
test ! -e deploy/config
tar -xzf "$snap/config.tar.gz" -C deploy
dc config -q
dc run --build --rm --no-deps -T --entrypoint sh signal -ec \
  'umask 077; test ! -e /data/desk.sqlite3; cat > /data/desk.sqlite3; exec desk-signal --db /data/desk.sqlite3 device list "$1"' \
  sh "$account" < "$snap/desk.sqlite3"
```

核对目标公网与网卡地址，必要时在还原的信令和 coturn 配置中更新域名、地址映射并保留共享密钥。核对账号和设备后，按启动步骤验证新服务再切换 DNS。恢复较早快照时重新应用快照之后的设备撤销和密码重置。
