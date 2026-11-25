# Linux 信令与中继

本文的独立部署使用 Caddy 提供 HTTPS 和 WebSocket，使用 desk-signal 和 SQLite 保存账号、设备及凭据摘要，使用 coturn 提供中继。活动会话和一次性票据保存在信令进程中，重启后客户端重新连接并获取授权。已有 Docker Nginx 占用 80 和 443 端口时，按[复用现有 Nginx 的步骤](existing-nginx/README.md)接入。

## 校验并解包

将 Linux x86_64 的 0.1.2 归档和同名 `.sha256` 文件放在同一下载目录。在该目录执行以下命令。`sha256sum` 校验成功后才会解包，自检需要 Python 3.12。

```sh
release=deskstream-server-0.1.2-linux-x86_64
sha256sum -c "$release.tar.gz.sha256" &&
  tar -xzf "$release.tar.gz" &&
  cd "$release" &&
  python3 deploy/verify_linux.py "../$release.tar.gz"
```

自检在临时目录用回环端口验证账号登录、设备登记、在线备份和恢复。下文的部署命令均从解包后的顶层目录运行。Compose 使用归档中的 `bin/desk-signal` 构建 Ubuntu 24.04 信令镜像，并用 `deploy/coturn/Dockerfile` 构建非特权中继镜像。该中继镜像适用于本配置的 3478 端口，可在 `cap_drop: ALL` 下启动。

从源码仓库运行相同部署命令时，信令镜像会从 Rust 源码编译。在 Linux x86_64 构建机上，先执行 `cargo build --release --locked -p desk-signal`，再执行 `python3 deploy/package_linux.py --binary target/release/desk-signal`，可将发行归档及其校验文件写入仓库的 `dist/`。

发行目录中的 `THIRD-PARTY-RUST.txt` 列出 Rust 依赖及适用平台，`THIRD-PARTY-RUST.zip` 收录对应的上游许可和声明。

## 启动

需要 Docker Engine、Compose v2、Python 3、一个指向公网 IPv4 的域名。开放 TCP 80、443、3478 和 UDP 3478、49160–49200。云安全组和主机防火墙均须允许这些端口。云主机使用一对一 NAT 时还需逐端口映射中继端口。

从解包后的顶层目录或源码仓库根目录执行，替换示例域名、公网 IP 和网卡地址。网卡直接持有公网 IP 时可省略 `--bind-ip`。

```sh
python3 deploy/configure.py stream.example.com 203.0.113.10 --bind-ip 10.0.0.5
docker compose -f deploy/compose.yaml config -q
docker compose -f deploy/compose.yaml up -d --build
docker compose -f deploy/compose.yaml exec signal desk-signal --db /data/desk.sqlite3 user add alice
curl --fail https://stream.example.com/healthz
```

创建账号时输入至少 12 个 UTF-8 字节的密码。初始化脚本在权限为 0700 的 `deploy/config/` 生成随机 TURN 共享密钥，已有配置会中止初始化。Caddy 证书和账户数据库各有独立 Docker volume。备份时，用 SQLite 在线备份或先暂停信令服务再复制完整数据卷，同时保管配置目录。

## 账号和设备管理

```sh
docker compose -f deploy/compose.yaml exec signal desk-signal --db /data/desk.sqlite3 device list alice
docker compose -f deploy/compose.yaml exec signal desk-signal --db /data/desk.sqlite3 device revoke alice DEVICE_UUID
docker compose -f deploy/compose.yaml exec signal desk-signal --db /data/desk.sqlite3 user reset alice
```

撤销设备会连带使其已绑定的登录令牌失效。密码重置同时撤销账号下全部令牌与设备，需要重新登录和登记设备。HTTP 撤销在返回前断开会话，另一进程执行的管理命令通过每秒一次的设备检查使在线连接失效。

## 备份与恢复

`backup` 在服务运行期间生成单一 SQLite 快照，包含已提交的 WAL 数据。目标文件必须是新文件。备份目录需仅管理员可读，其中的配置归档包含 TURN 私钥。Caddy 的 `caddy_data` 命名卷另含证书与 ACME 账户，迁移时应一起保存或由 Caddy 重新申请证书。

```sh
umask 077
mkdir -p backup
stamp=$(date -u +%Y%m%d-%H%M%S)
docker compose -f deploy/compose.yaml exec -T signal desk-signal --db /data/desk.sqlite3 backup "/data/snapshot-$stamp.sqlite3"
docker compose -f deploy/compose.yaml cp "signal:/data/snapshot-$stamp.sqlite3" "backup/db-$stamp.sqlite3"
tar -czf "backup/config-$stamp.tar.gz" deploy/config
```

恢复先选一个新的 Compose 项目。下列命令使用独立空数据卷，确认备份里的设备清单后再安排切换域名和端口。先恢复或准备好原域名对应的 `deploy/config`。

```sh
docker compose -p deskstream-restore -f deploy/compose.yaml run --build --rm --no-deps -T --entrypoint sh signal -ec 'test ! -e /data/desk.sqlite3 && umask 077 && cat > /data/desk.sqlite3' < "backup/db-$stamp.sqlite3"
docker compose -p deskstream-restore -f deploy/compose.yaml run --rm --no-deps -T signal --db /data/desk.sqlite3 device list alice
```

独立运行发行包中的 Linux 程序时，用 `bin/desk-signal --db data/desk.sqlite3 backup backup.sqlite3` 生成相同格式的快照，复制快照到新的数据目录即可启动恢复实例。备份会保留当时仍有效的登录及设备凭据，回退旧快照后需重新执行备份之后发生的密码重置和设备撤销。

## 接入和验收

在 Windows 客户端填写 `https://stream.example.com`。STUN 协助发现 UDP 直连地址。默认给每端一个 TURN/TCP 地址，使屏蔽出站 UDP 的网络也能获取中继候选。希望使用 TURN/UDP 时，把 `deploy/config/signal.env` 中的 `transport=tcp` 改成 `transport=udp` 并重建信令容器。两种方式的中继媒体端口均使用 UDP。仅获准端点会获得有效期一小时的 TURN 凭据。[Caddy WebSocket 反代](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy)

coturn 的 `bps-capacity=750000` 让全部分配共享 750000 B/s（6 Mbps）容量，入站与出站分别计量。`max-bps=375000` 将每个分配限制为 3 Mbps。普通 ICE 客户端省略 BANDWIDTH 时，coturn 为每个分配预留整个单项上限。`user-quota=1` 让同一端点的会话凭据最多占用一个分配，所以双方可各占一个；总容量耗尽时新分配返回 486，分配释放后容量回收。该预算针对中继处理的数据，网卡还承载包头、重传和其它服务流量。跨公网验收需在独立 NAT 后记录实际 candidate pair、码率、丢包和持续时间。[coturn 4.19.2 预留逻辑](https://github.com/coturn/coturn/blob/4.19.2/src/server/ns_turn_server.c#L1459-L1469) · [共享容量计算](https://github.com/coturn/coturn/blob/4.19.2/src/apps/relay/netengine.c#L166-L199)

仅做本机验证时，`desk-signal --db desk.sqlite3 serve` 默认监听 `127.0.0.1:8787`。可通过 `DESK_STUN_URLS`、`DESK_TURN_URLS` 指定逗号分隔的 ICE URL，通过 `DESK_TURN_SECRET_FILE` 指定与 coturn 一致的私有密钥文件。未配置 ICE 服务器时仍支持局域网直接候选地址。

## 控制协议

HTTP 使用 JSON。登录返回的 bearer 放在 `Authorization: Bearer TOKEN`。设备 secret 只在登记响应中返回一次。

| 方法及路径 | 输入 | 成功响应 |
| --- | --- | --- |
| POST /api/login | username, password | token |
| POST /api/logout | bearer | 204 |
| POST /api/devices | bearer, name, kind（host、client、both） | id, secret |
| GET /api/devices | bearer | devices 数组，每项含 id、name、kind、online、service_online |
| DELETE /api/devices/{id} | bearer | 204 |
| POST /api/ws-ticket | bearer, device_id, device_secret | ticket |
| POST /api/device-ticket | device_id, device_secret | ticket |
| POST /api/device-status | device_id、专用状态证明 device_secret、state 固定为 waiting_for_windows_login | 204 |

一次登录令牌绑定一个设备。无人值守主机可用设备凭据取得仅限本机身份的 WebSocket 票据。票据时效 30 秒且只可使用一次。所有管理接口通过 HTTPS 访问，反向代理日志应避免记录 WebSocket URL 的查询参数。

Windows 登录前的服务每 20 秒发送一次状态心跳。主机或双用途设备凭有效心跳可令 `service_online=true`，45 秒后过期。`online` 只表示可参与信令的交互进程已连接。状态证明不能换取 WebSocket 票据，设备撤销后心跳也立即失效。

状态证明为不带填充的 Base64URL 编码 `SHA256(b"deskstream:presence:v1:" || SHA256(设备原始 secret 的 UTF-8 字节))`，内层摘要使用原始 32 字节。43 个 ASCII 大写 A 的测试输入对应 `YgXiXIruXYidfA0Dsp-UeOk_aiH48Cm1Bj17jtO4x4c`。状态接口仅接受这个派生值。

连接 `/api/ws?ticket=TICKET` 后先收到 `ready`。应用消息都含 `type`，每帧最大 128 KiB。

| 发起方 | 消息 | 接收方及结果 |
| --- | --- | --- |
| 控制端 | connect, host_id | 控制端收到 pending 和 session_id。主机收到 request、session_id、peer_id、peer_name |
| 主机 | accept 或 reject, session_id | 双方收到 accepted、session_id、ice_servers 或 ended、session_id、reason |
| 主机 | signal, session_id, data={type: offer, sdp} | 控制端收到相同信令 |
| 控制端 | signal, session_id, data={type: answer, sdp} | 主机收到相同信令 |
| 任一端 | signal, session_id, data={type: candidate, candidate: RTCIceCandidateInit} | 对端收到候选地址 |
| 任一端 | ice, session_id | 当前端收到 ice、session_id、更新后的 ice_servers |
| 任一端 | end, session_id | 双方收到 ended 及结束原因 |
| 已授权会话的任一端 | interrupt, session_id | 双方收到 ended，reason 为 disconnected，可用新会话请求恢复 |

每个设备同时最多占用一个会话，等待主机授权也占用该名额，30 秒超时。仅同一账户的在线设备可以请求连接。主机应先检查本地所有者对被控功能的设置再发送 accept。已有连接被同设备新票据替换后，旧会话结束，重连会话产生新的 session_id。WebSocket 每 15 秒发送协议级 ping，50 秒无入站活动即断开。客户端应在断线及 ended 时关闭对应的 WebRTC 会话。
