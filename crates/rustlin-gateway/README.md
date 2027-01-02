# rustlin-gateway

`rustlin-gateway` 是 rustlin 的多用户 Axum HTTP/SSE 网关。前端用 `POST /api/users` 领取
`user_id`、Linux UID 和一对短期 access / 长期 refresh token，用 access token 请求
`/api/me`、`/api/chat`、`/api/chat/stream`；access 过期后用 refresh token 换一对新 token。
每个用户有独立的 `RIGHOME`、工作目录、Linux UID 和会话，agent 的 shell 工具也以该 UID 运行。

网关以多个无状态副本运行（每台 gateway 主机默认 2 个）。当前生产由仓库根目录的
`rustlin-cluster.sh` 通过 SSH 管理彼此独立的 Docker Compose 项目：infra 项目的 PostgreSQL
和 Redis 是共享后端；每个 gateway 主机跑副本和一个本机 Caddy（服务名仍为
`rustlin-node-proxy`）；edge 项目的 Caddy（服务名仍为 `rustlin-proxy`）监听对外入口 8090，把每个 HTTP
请求按 `least_conn` 分给各节点。两层都主动检查 `/healthz`、对 SSE 立即 flush；运行中的 Caddy
镜像默认是 `caddy:2.8-alpine`，不是旧同机路径的自编 L4 `rustlin-proxy`。所有节点经 NFS
挂载同一份 `/righome`（含 `users/`、模板、skills、`bin/good` 和历史会话）。短期凭据和
跨主机/副本的每用户执行锁在 Redis，账户和长期 refresh 会话在 PostgreSQL。完整的机器角色、
首次部署和加机器步骤见仓库根目录的 `README-DOCKER.md`；旧同机
`compose.yaml`/`~/rustlin-gateway.sh` 仍保留作单机路径，当前集群不要和它同时启动。

## 快速开始（多主机 Compose 集群）

在仓库根目录（服务器上是 `/home/zero/rig`）：

```bash
cd /home/zero/rig
cp .env.example .env
# 在 .env 里把 POSTGRES_PASSWORD 和 REDIS_PASSWORD 改成两个独立随机值，例如 openssl rand -hex 32
chmod 600 .env

# 集群配置：infra/edge 位置、私网地址、端口、NFS、每主机副本数
cp cluster.env.example cluster.env
cp cluster.nodes.example cluster.nodes
# 编辑 cluster.env 和 cluster.nodes；每行 gateway 主机是 <ssh-target|local> <私网地址>

# 首次/迁移：infra 主机上准备 NFS 共享；已有 righome 卷可作种子
sudo RUSTLIN_CLUSTER_NFS_SEED_FROM=/var/lib/docker/volumes/righome/_data \
  ./rustlin-cluster.sh bootstrap-nfs
./rustlin-cluster.sh check
./rustlin-cluster.sh up        # 构建并在各主机启动 infra → gateway → edge，等全部 healthy

```

详细的主机前提（Docker + Compose plugin、各主机同一路径的仓库、`rig-env:1.97.1` 镜像、
NFS 服务端/客户端、非交互 SSH）、旧单机栈迁移到 NFS 种子、真实/逻辑双机验收限制都在
`README-DOCKER.md`。已有用户数据时不要只跑上面的种子：旧单机扩容版的 `rustlin-users` 卷
如有内容，要先复制到 `/srv/rustlin/righome/users/`。`.env`、`cluster.env`、`cluster.nodes`、
`.cluster/` 都已被 git 忽略。重复运行 `up` 是幂等的；`scale N` 改的是**每台** gateway 主机的
副本数，例如 2 台主机 N=2 共 4 个副本。

旧同机单栈仍可在没有集群栈运行时用 `~/rustlin-gateway.sh start`；它使用 `compose.yaml`、
Redis/PostgreSQL 容器和本地 `rustlin-users` 卷，不是当前部署路径。

```bash
# 1. 分配一个用户
curl -sS -X POST http://127.0.0.1:8090/api/users
```

响应 `201`（下面是字段示例，实际 token 是随机的一次性返回值）：

```json
{
  "ok": true,
  "user_id": "u-0123456789abcdef",
  "uid": 20001,
  "created_at": 1798800000,
  "token_type": "Bearer",
  "access_token": "rla_…",
  "expires_in": 1800,
  "access_token_expires_at": 1798801800,
  "refresh_token": "rlr_…",
  "refresh_expires_in": 2592000,
  "refresh_token_expires_at": 1799078400
}
```

```bash
# 2. 用 access token 调用
curl -sS http://127.0.0.1:8090/api/me -H "Authorization: Bearer $ACCESS"

curl -sS -X POST http://127.0.0.1:8090/api/chat \
  -H "Authorization: Bearer $ACCESS" -H 'Content-Type: application/json' \
  -d '{"text":"你好"}'

# 3. access 过期（401 invalid_token）后换新对；请串行调用 refresh
curl -sS -X POST http://127.0.0.1:8090/api/auth/refresh \
  -H 'Content-Type: application/json' -d "{\"refresh_token\":\"$REFRESH\"}"
```

请把两种 token 当密码保存，不要放进 URL、日志或提交到仓库。服务端不回显已存的 token，也
不保存明文；**这是“注册后凭条会话”的版本，还没有手机号/密码登录或找回入口**——refresh token
丢失或整族被撤销后只能重新 `POST /api/users`。

### Token 生命周期（客户端约定）

| 凭据 | 形式 | 存放 | 默认有效期 |
| --- | --- | --- | --- |
| access token | 随机 `rla_` + 64 hex | 仅 Redis（key 是它的 SHA-256，带 TTL） | 30 分钟（`RUSTLIN_ACCESS_TTL_SECONDS=1800`） |
| refresh token | 随机 `rlr_` + 64 hex | 仅 PostgreSQL 的 `refresh_sessions` 表（SHA-256） | 30 天（`RUSTLIN_REFRESH_TTL_SECONDS=2592000`） |

- 每次成功 `POST /api/auth/refresh` 发一对新 access + refresh；旧 refresh 立即失效，新的
  refresh 继承同一 `family_id`。**普通刷新后旧 access 仍可用到自己的 TTL**（或该 family 被撤销）。
- 旧 refresh 再次出现（重放）视作凭据泄露：整个 family 的全部 refresh 行被撤销，同时在 Redis
  写 `rustlin:revoked-family:<family_id>` 标记，**该 family 的所有 access 立即返回 401**。已经
  成功换出的新 refresh 也一样失效。同一 family 的 refresh/logout 在 PostgreSQL 事务内用
  advisory lock 串行化，所以并发换票与注销也不会同时成功；客户端仍应把并发 401 的刷新合并成
  一次（single-flight），不要同时用同一 refresh 发两次请求。
- access 校验以 PostgreSQL 为准：Redis 查到令牌后，还会确认用户仍存在且其 family 有一条
  未撤销、未过期的 refresh 行。Redis 里残留的 access key 或缺失的 revoked-family 标记都不能
  绕过数据库状态；注销/重放会同时撤销数据库行并立即封掉该 family 的 access。
- access 到期返回 `401 invalid_token`。不要因此删掉 refresh；用 `/api/auth/refresh` 换新对后
  重试原请求一次。只有 refresh 也失败才回到注册。
- 注销：`POST /api/auth/logout`，body `{"refresh_token":"rlr_…"}`，不需要 access。
  成功返回 `{"ok":true,"revoked":true}`；未知/已失效 token 也返回 200 `revoked:false`（幂等）。
  注销立即撤销该 family 的 refresh 与 access。
- Redis/PostgreSQL 暂时不可用时，认证与 `/healthz` 返回 **`503 auth_unavailable`**，**不是
  `401`**；客户端应退避重试，不能因此删除本地 token 或登出。已有的 access 即使未到期也会遇到 503。
- 过期的 refresh 行保留 7 天用于重放检测，之后由后台任务按
  `RUSTLIN_REFRESH_CLEANUP_INTERVAL_SECONDS`（默认 3600 秒）清理；有效会话不受影响。

## 接口

网关监听 `0.0.0.0:8787`（`RUSTLIN_GATEWAY_ADDR` 可改）。除 `GET /healthz`、`POST /api/users`、
`POST /api/auth/refresh`、`POST /api/auth/logout` 外，均须带 `Authorization: Bearer <access_token>`。
所有 JSON 错误均为 `{"ok":false,"error":{"code":"…","message":"…"}}`。

### `GET /healthz`

公开。依次对 PostgreSQL 执行 `SELECT 1`、对 Redis `PING`，两者都正常才返回
`200 {"ok":true,"instance":"<实例标识>"}`；任一个不可用返回 `503 auth_unavailable`。
实例标识取 `RUSTLIN_INSTANCE_ID`，没有时取容器的 `HOSTNAME`，都没有时为 `unknown`，可用来
观察负载均衡实际命中了哪些副本。Compose 的 gateway 与两层 Caddy（node/edge）healthcheck
都调用此端点。

### `POST /api/users`

公开注册，不需要请求体。创建用户、Linux UID（从 `RUSTLIN_UID_BASE` 默认 20001 递增）、私有目录及
首个 token family，返回 `201`，字段见上。账户数达到 `RUSTLIN_MAX_USERS` 后返回
`429 too_many_users`。`user_id` 是服务端随机生成的 `u-` + 16 hex。

### `GET /api/me`

返回当前 access 对应的 `user_id`、`uid`、`created_at`、`max_per_user` 和响应请求的
`instance`。

### `POST /api/auth/refresh`

请求体 `{"refresh_token":"rlr_…"}`。成功 `200`，返回与创建用户相同的完整凭据对象：同一个
`user_id`/`uid`/`created_at`（不会换用户或 UID）、`token_type:"Bearer"`、新的两枚 token、TTL
秒数和绝对过期时间（Unix 秒）。空字符串返回 `400 empty_refresh_token`；未知、过期、已轮换或
已撤销的 refresh 返回 `401 invalid_refresh`。旧的已轮换 token 再出现还会触发整族撤销。

### `POST /api/auth/logout`

请求体 `{"refresh_token":"rlr_…"}`。按 refresh 所在的 family 撤销全部 refresh 行并在 Redis
立即封掉该 family 的所有 access。幂等：未知 token 返回 `200 {"ok":true,"revoked":false}`；
数据库里仍能找到记录的 token（包括此前已经撤销的）返回 `revoked:true`。空字符串返回
`400 empty_refresh_token`。

### `POST /api/chat`

请求体：

```json
{"text": "你好，介绍一下你自己", "session": "1798794263-19"}
```

`session` 可省略；省略时新开 rig 会话，新 id 在响应的 `session` 里。续聊时把上次返回的完整
`session` 填回即可。它必须是本网关返回的数字和短横线形式的 id（最多 256 字符）；不存在的合法
id 会新建一个空会话。`text` 也可以写成 `message` 或 `prompt`。会话按用户隔离：`session` 在每个
用户名下是独立命名空间，不同用户恰好用了同一个 id 也只读自己的目录。网关通过 `RIG_SESSION`
环境变量把 id 交给直接运行的 agent，不经过 launcher，也不传 `-r`。

成功时返回：

```json
{"ok": true, "user_id": "u-…", "text": "你好！", "session": "…", "usage": {…}, "first_token_ms": 812}
```

`first_token_ms` 是从 rig 的 `turn_start` 事件到首个模型文本事件的毫秒数。错误示例：
`401 missing_token`（没带 Authorization）、`401 invalid_token`（无效/过期/已撤销 access）、
`400 empty_text`、`400 invalid_session`、`401 invalid_token`、`503 auth_unavailable`、
`504 turn_timeout`；模型不可用等运行失败为 5xx。完整一轮（含工具）默认最多 1800 秒，由
`RUSTLIN_TURN_TIMEOUT_SECONDS` 控制；超时后网关先让 rig 正常停止并清理工具进程，再返回此错误。

### `POST /api/chat/stream`

请求体同 `/api/chat`，响应 `text/event-stream`。事件顺序：

| event | data |
| --- | --- |
| `start` | `{"session":"…","user_id":"u-…"}` |
| `text` | `{"delta":"新增的文本片段"}`（可出现多次） |
| `done` | `{"text":"完整回答","session":"…","user_id":"u-…","usage":{…},"first_token_ms":812}` |
| `error` | `{"code":"…","message":"…"}` |

发生错误时流以 `error` 结束。浏览器可以用 `fetch()` 读响应体，或用支持 POST 的 SSE 库（原生
`EventSource` 只支持 GET）。模型调用工具前后输出的文字会作为 `text` 发出；网关自己不生成
“稍等一下”之类的占位语，也不转发工具事件。客户端断开后 gateway 会向该请求的 agent 发
SIGTERM，等待 rig 清理工具进程，超时则 SIGKILL 进程组。每轮达到时限时 JSON 接口返回
`504 turn_timeout`；SSE 会发 `error`（`code:"turn_timeout"`）并结束，不发送 `done`。

### CORS

所有响应带 `Access-Control-Allow-Origin: *`，`OPTIONS` 预检返回 204，允许 `Authorization` 和
`Content-Type` 请求头。身份只来自显式 Authorization 头，没有 Cookie，所以任意来源的通配符不会
让浏览器自动带上别人的身份。当前对外 edge 是明文 `:8090`，上公网仍应加 HTTPS，并限制注册和请求速率。

## 多用户隔离

- **身份与凭据**：网关只相信 `Authorization` 里的 access token，请求体里没有用户字段，不能指定
  别人的 `user_id`。Redis 的 key 是 access 的 SHA-256；PostgreSQL 的 `refresh_sessions` 只存
  refresh 的 SHA-256。访问令牌（`rla_`/`rlr_` + 64 位十六进制随机数，来自 `/dev/urandom`）只在
  响应中返回一次。Redis 的 access TTL 过期即自动删除；撤销用 family 标记立刻生效。
- **目录**：创建账户时在 `$RUSTLIN_USERS_DIR/<user_id>/` 下生成 `righome/` 和 `workspace/`，
  均归该账户 UID 所有、0700；把 `$RUSTLIN_SETTINGS_TEMPLATE` 复制为 `<righome>/settings.toml`，
  `$RUSTLIN_SKILLS_TEMPLATE` 复制为 `<righome>/skills/`。`/righome/users` 是 root 的 711。
  新用户拿到的是创建时的 settings/skills 副本，后来改模板不会回填已有用户。
- **进程**：网关以 root 启动（只用于建目录、chown 和降权）；每个 agent 子进程在 exec 前
  `setgroups(0, NULL) → setgid(uid) → setuid(uid)`，cwd 是该用户 workspace，`RIG_HOME` 是该用户
  righome，`HOME`/`USER` 也相应设置。read/edit/write/shell 都以这个 UID 运行，因此另一个用户的
  700 目录不可读，猜中别人的 session id 也拿不到会话。
- **环境**：agent 以清空后的环境启动，只透传
  `PATH`/`LANG`/`LC_ALL`/`LC_CTYPE`/`TZ`/`RUST_LOG`/`RIG_SOURCE`/`SSL_CERT_FILE`/`SSL_CERT_DIR`
  和模型端点凭据 `OPENAI_BASE_URL`/`OPENAI_API_KEY`，再设置每个请求的 `RIG_HOME`/`HOME`/`USER`/
  `LOGNAME`/`RUSTLIN_USER_ID`。它不会继承 `DATABASE_URL`、`REDIS_URL` 等带密码的
  网关凭据，所以即使使用 shell 工具也拿不到数据库或 Redis 的访问串。
- **资源与超时清理**：每轮受 `RUSTLIN_TURN_TIMEOUT_SECONDS`（默认 1800）限制；超时或 SSE
  客户端断开时，网关向 rig 发 SIGTERM，让它通过进程 ledger 停止持有独立 session 的 shell
  工具组，最多等 10 秒再 SIGKILL；之后释放每用户和全局并发名额。不能只杀 rig 的进程组，因为
  shell 工具会把命令放到自己的 session。
- **二进制**：直接执行已编译的 `/righome/bin/good`，不是每次重新 cargo 的
  `/rig/target/debug/rig` 启动器。Compose 已把 `RUSTLIN_RIG_BIN` 指向 good。
- **并发（跨主机/副本有效）**：`RUSTLIN_MAX_CONCURRENCY`（默认 8）是**每个 gateway 进程**
  同时运行的 agent 上限，由进程内信号量控制；集群合计是主机数 × 每主机副本数 × 该值。
  `RUSTLIN_MAX_PER_USER`（默认 1）由 Redis lease 跨所有节点和副本生效：执行前依次尝试
  `rustlin:user-slot:{user_id}:{index}`（index 从 0 到上限-1）的 `SET NX PX 60000`；持有期间
  每 15 秒用 compare-and-pexpire 续租，结束或超时用 compare-and-delete 释放。所有槽都占用时每
  100ms 重试，直到等待满 `RUSTLIN_TURN_TIMEOUT_SECONDS` 后返回 `429 user_busy`。正常退出立即
  释放，副本崩溃时租约最迟 60 秒过期。这个 TTL 租约不是 fencing token：若持有者被暂停超过 60
  秒或与 Redis 断连超过租期，可能出现短暂的同用户重叠，因此不要把每用户并发调到大于 1 还让
  多个进程共享同一 RIGHOME；那需要自行处理会话/文件一致性。
- **账户管理**：账户在 PostgreSQL（`users`、`refresh_sessions` 启动时自动 `CREATE IF NOT EXISTS`）。
  删除测试或注销账户需同时清理数据库和目录，例如
  `DELETE FROM users WHERE user_id='…'`（refresh 级联删除）、`rm -rf /righome/users/<user_id>`，
  有需要可用 `FLUSHDB` 清 Redis。当前**没有管理员吊销/删除账户的 HTTP 接口**；不要手工改 Redis
  key 来代替正常 refresh/logout。旧的 `.accounts/*.json` 文件账户机制已移除，本版不自动迁移旧账户。
- **限制**：`POST /api/users` 是开放注册，没有邮箱验证、管理员审批或注册限流；没有手机号/密码
  登录或找回入口；没有管理员批量吊销。当前 edge Caddy 对外监听明文 `:8090`（global `auto_https off`），
  HTTP 还没有 TLS，上公网前必须有 HTTPS 终止、注册/请求限速和防火墙。不要把 PostgreSQL/Redis
  或 NFS 端口发布到公网。单机多副本和逻辑双主机 Compose 已实测；真实物理多机限制与验证范围见
  下面的「横向扩容」和根目录 `README-DOCKER.md`。

## 横向扩容（Docker Compose 多主机）

**已实现并由 `rustlin-cluster.sh` 管理的是多主机 Docker Compose 拓扑**：每个主机有自己的
Docker daemon 和 Compose 项目，控制器通过 SSH 调用同一份 `compose.cluster.yaml` 的不同 profile。
默认角色如下（所有角色可在一台机器，也可拆开）：

| 项目 | 主机 | 内容 |
| --- | --- | --- |
| `<prefix>-infra` | `RUSTLIN_CLUSTER_INFRA_HOST`（当前 `local`） | 唯一的 PostgreSQL 17、Redis 7.4，只在 infra 私网地址发布 5432/6379；NFS 导出 `/srv/rustlin/righome` |
| `<prefix>-node-<N>` | `cluster.nodes` 每行一台 gateway 主机 | 每主机 `RUSTLIN_GATEWAY_REPLICAS` 个无状态 gateway（默认 2）＋本机 Caddy（服务名 `rustlin-node-proxy`），只在该节点私网地址发布 8788 |
| `<prefix>-edge` | `RUSTLIN_CLUSTER_EDGE_HOST`（当前 `local`） | edge Caddy（服务名 `rustlin-proxy`），入口 8090，上游为所有节点的 `<地址>:8788` |

入口链路：客户端 → edge Caddy `:8090` → 每个节点地址的 `:8788`（node Caddy）→ 本机
`rustlin-gateway:8787` 副本。两层都是 Docker 中的 Caddy 2.8 HTTP 反向代理，配置由控制器生成到
`.cluster/caddy/edge.Caddyfile`、`node-N.Caddyfile` 并只读挂载（勿手改）：

- `lb_policy least_conn`，每个 HTTP 请求重新选择上游；**同一条 keep-alive 连接的多个请求也可
  命中不同副本**，不再有“一条 TCP 连接固定在一个上游”的 L4 限制。SSE 请求一旦建立，由处理该
  请求的副本完成整条流。
- 主动检查 `GET /healthz`（间隔 1 秒、超时 1 秒、失败 1 次即摘除）；连接失败时
  `lb_try_duration 3s`、`lb_try_interval 250ms`、`dial_timeout 500ms` 在窗口内重选。
  `flush_interval -1` 立即转发 SSE 块。已发送/已开始的请求不会自动重放（`POST /api/chat`
  尤其如此）；扩缩容或实例停止时已有 SSE/聊天连接会断，客户端用同一 session 重连。
- edge 上游来自 `cluster.nodes` 的全部 `<地址>:8788`；node 上游来自该节点当前 gateway 副本 IP。
  `scale N` 更新 node Caddyfile 并 `caddy reload` 热加载，不重建 gateway/Caddy 进程；`up` /
  `up edge` 会重写并重建对应层。`/healthz` 与 `/api/me` 的 `instance` 是容器 HOSTNAME，用来
  确认实际命中几个副本/主机。

扩容时的共享状态：短期 access、撤销 family 标记和**每用户 lease** 在 Redis；用户/UID/refresh
family 在 PostgreSQL；全部用户目录、模板、skills、历史会话、`bin/good` 在 infra 导出的同一
NFS `/srv/rustlin/righome`，各节点将它挂为共享卷 `rustlin-node-righome` → `/righome`。副本
之间的 `RUSTLIN_MAX_PER_USER` 由 Redis `SET NX PX 60000` 的 `rustlin:user-slot:*` lease 生效
（15 秒续租，正常退出 CAS 释放，硬崩溃最迟 60 秒过期），不依赖 HTTP/TCP 连接粘性。因此任意节点/副本
都能用同一 access token 接同一 session；同用户跨主机串行，不同用户可并行。

### 配置和操作

- `cluster.env`（由 `cluster.env.example` 复制）放 `RUSTLIN_CLUSTER_*` 放置/网络/NFS/SSH
  参数与 `RUSTLIN_GATEWAY_REPLICAS`；`.env` 继续放密钥、模型、gateway 调参。
- 可选 `RUSTLIN_CLUSTER_CADDY_IMAGE`（默认 `caddy:2.8-alpine`）和
  `RUSTLIN_CLUSTER_CADDY_PULL_FROM`（例如本机实测可用的
  `docker.m.daocloud.io/library/caddy:2.8-alpine`）。控制器发现镜像缺失会 `docker pull`；指定
  备用源时主拉取失败可 pull 该参考再 tag 成配置的镜像名。
- `cluster.nodes` 每行 `<ssh-target|local> <私网地址>`；`add-node` 只追加该行，随后要在
  infra 主机重跑 `sudo ./rustlin-cluster.sh bootstrap-nfs`（更新 NFS 允许地址）再 `up`。
- 控制器脚本命令：`check`、`up [infra|gateway|edge]`、`status`、`scale N`（1–64，写回
  `cluster.env` 的 `RUSTLIN_GATEWAY_REPLICAS`，**每台** gateway 主机变 N 个副本）、
  `add-node SSH_TARGET ADDR`、`stop`、`down`（保留卷）、`bootstrap-nfs`（infra、root）。
  `up` 会在各 gateway 主机执行 `rustlin-gateway.sh build`（只编译，不启动旧 Compose），确保
  Caddy 镜像后先启动 gateway 副本，再按实际副本 IP 生成/校验 node Caddyfile 并启动 node Caddy；
  最后生成/校验 edge Caddyfile 并启动 edge Caddy，等全部 healthy。edge 主机现在只跑 Caddy，
  不挂源码/target，但仍要能看到 `compose.cluster.yaml` 和生成的配置；为简单可把同一仓库版本
  分发到所有主机。脚本不同步源码：每台 gateway 主机必须在同一绝对路径有同一版本仓库和
  `rig-env:1.97.1` 镜像；改 gateway 代码要分发到所有 gateway 主机再 `up`。
- 首次或新增节点需要 infra 主机安装 `nfs-kernel-server`、`nfs-common`、`rsync`，gateway
  主机安装 NFSv4 客户端（通常 `nfs-common`）；只需私网开放 111/2049/mountd。NFS 导出用
  `rw,sync,no_subtree_check,no_root_squash`，只允许 `cluster.nodes` 地址和可选
  `RUSTLIN_CLUSTER_NFS_ALLOW`；`no_root_squash` 用于保留数值 UID/chown/0700 语义，不可对公网
  开放。PostgreSQL/Redis 无 TLS，只绑私网 `RUSTLIN_CLUSTER_INFRA_BIND`；node 的 8788 和 NFS
  也只应留在私网。当前 edge Caddy 对外只开明文 `:8090`（global `auto_https off`），不做 TLS，上公网
  仍要前置 HTTPS。
- 首次迁移的种子可用旧 `righome` 卷：
  `sudo RUSTLIN_CLUSTER_NFS_SEED_FROM=/var/lib/docker/volumes/righome/_data ./rustlin-cluster.sh bootstrap-nfs`。
  只在导出目录为空时复制并保留数值属主；已有数据不覆盖。若旧单机扩容版 `rustlin-users` 卷
  非空，必须另行完整复制到 `/srv/rustlin/righome/users/`。完整步骤见 `README-DOCKER.md`；
  **不能同时启动旧 `~/rustlin-gateway.sh start` 和集群边缘入口**。

容量 = gateway 主机数 × 每主机副本数 × 每进程 `RUSTLIN_MAX_CONCURRENCY`。要加机器就准备新
主机、`add-node`、更新导出并 `up`；要加同机副本就 `scale N`（如果 Host 有足够 CPU/内存）。
默认镜像是 debug 构建，生产前应压测和改合适构建。当前仍是单点基础设施：一台 infra 主机承载
唯一 PostgreSQL、Redis 和 NFS 导出，没有数据库/NFS 高可用；更大规模要把它们换成托管/高可用
后端，或按用户分片固定路由，并使用真正的高可用共享存储。gateway 容器自身有
`restart: unless-stopped`，但控制器不自动修复宕机主机或重放进行中的一轮。

### 实测范围

- 当前 Caddy L7 版：lead 在单 gateway 主机（2 副本）通过 **104 项**黑盒检查，在临时双逻辑
  gateway 主机（4 副本）通过 **80 项**。覆盖两层 Caddy 的同 keep-alive 连接多请求分发、
  `/api/me` 与 `/healthz` 的副本分布、NFS 目录 UID/0700、跨副本/跨节点同 session 续聊、
  经 edge 的 SSE `start/text/done` 提前递送（非缓冲）、Redis 跨副本租约与不同用户并行、
  refresh 轮换/重放整族撤销、单节点 `scale 2→3→2`、双节点每台 `2→3→2`（4→6→4）的
  配置更新与 `caddy reload`、停一个 gateway 或 node Caddy 后继续 200 并恢复。终态恢复成
  1 个 gateway 主机 ×2 副本、库/Redis/用户目录为空。
- 独立 DSH 子代理从干净基线复验 **250 项通过 / 0 失败**（baseline 5、topology 23、
  keepalive_edge 4、keepalive_node 4、users 42、isolation 27、session 10、SSE 12、lease 19、
  tokens 26、scale 34、failover 23、cleanup 9、final 12）。包括 3 个用户与 0700 NFS 权限、
  每层同连接 30 个请求按请求分布（edge 15/15，node 17/13）、SSE 首事件 63.4ms/文字
  9530.8ms/done 9549.7ms（跨度 9486ms）、lease TTL 约 60s 及跨副本阻塞、refresh 重放撤销、
  `scale 2→3→2`（7.84s / 2.66s）、停 gateway 后 181 次 `/healthz` 全 200 与约 5.11s 恢复；
  最后 6 容器 healthy、2 副本、PG 0/0、Redis 0、用户目录空。DSH 记录切换首个请求 758.4ms
  尾延迟（其余 p95 8.9ms，均 HTTP 200），`caddy reload` 有非致命 Caddyfile 未格式化 warning。
- 2027-01-02 稍后将对外入口从 8787 改为 `0.0.0.0:8090`（只改 `cluster.env` 后 `up edge`）。
  从公网 IP `47.120.70.16:8090` 用同一 client TCP 连接请求 40 次 `/healthz` 全部 200，
  两个副本实例分布 18/22，响应 `Server: Caddy, Caddy`；无 token 的 `/api/me` 返回 401
  `missing_token` 和 CORS 头。节点层 8788 和 gateway 的 8787 未改。
- **限制**：双节点是同一 aibox、同一 Docker daemon/内核上通过 `192.168.10.37/32` 地址别名+
  回环 SSH 模拟的**逻辑** gateway 主机，不是独立物理机/VM；它验证了 SSH+Compose 控制面、
  两套节点项目、跨私网地址路由和同机 NFS 客户端挂载，不验证真实跨机网络、断电、跨内核
  NFSv4/UID 映射或真实基础设施故障。并发 refresh 竞态、自然 TTL 到期、进程崩溃中请求恢复
  和长时间压力测试未测；在声称生产多机前必须用真实第二主机复测。PG/Redis/NFS 仍单点，
  Caddy 目前对外只监听明文 `:8090`（无 HTTPS），node 8788、PG/Redis、NFS 端口必须留私网。
- 历史：之前 L4 多主机版 lead 87/61、DSH 165/0；同机扩容版 105/160（DSH）；单实例版
  DSH 345/345。旧路径 `compose.yaml` + `~/rustlin-gateway.sh`（同一 Docker network 中的
  gateway 副本、自编 L4 `rustlin-proxy`、PG、Redis、卷 `rustlin-users`）保留可用，但不再
  是当前集群部署方式；当前使用 `compose.cluster.yaml`、`rustlin-cluster.sh` 与 Docker Caddy。

## 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `DATABASE_URL` | 无（必填） | PostgreSQL URL，例如 `postgres://rustlin:…@rustlin-postgres:5432/rustlin?sslmode=disable`。缺失时启动失败 `database_url_missing` |
| `REDIS_URL` | 无（必填） | Redis URL，例如 `redis://:…@rustlin-redis:6379/0`。缺失时启动失败 `redis_url_missing` |
| `RUSTLIN_ACCESS_TTL_SECONDS` | `1800` | access token 和 Redis access key 的 TTL（秒，>0） |
| `RUSTLIN_REFRESH_TTL_SECONDS` | `2592000` | refresh token 的 TTL（秒，>0，也用于 Redis revoked-family 标记的过期上限） |
| `RUSTLIN_TURN_TIMEOUT_SECONDS` | `1800` | 一轮完整 agent 调用（含工具）的时限（秒，>0）；超时返回/发送 `turn_timeout` |
| `RUSTLIN_REFRESH_CLEANUP_INTERVAL_SECONDS` | `3600` | 后台清理早于过期超过 7 天的 refresh 行的间隔（秒，>0） |
| `RUSTLIN_GATEWAY_ADDR` | `0.0.0.0:8787` | 监听地址（`main.rs` 读取；Compose 中每个副本监听 8787） |
| `RUSTLIN_INSTANCE_ID` | 容器的 `HOSTNAME` | 可选的实例名，出现在 `/healthz` 和 `/api/me` 的 `instance` 字段 |
| `RUSTLIN_GATEWAY_REPLICAS` | `2` | gateway 副本数。集群中由 `cluster.env` 提供，是**每台 gateway 主机**的副本数，`scale 1..64` 写回那里；旧同机 Compose 从 `.env` 读取总副本数 |
| `RUSTLIN_RIG_BIN` | `rig` | agent 二进制；Compose 里设 `/righome/bin/good`，旧 launcher 不再使用 |
| `RUSTLIN_RIG_MODEL` | `openai/RadixArk/Qwen4-35B-A3B-NVFP4` | 传给 agent 的 `--model` |
| `RUSTLIN_RIG_TOOLS` | `read,edit,write,shell` | 传给 agent 的 `--tools=<值>`；空字符串关闭工具 |
| `RUSTLIN_MAX_CONCURRENCY` | `8` | 每个 gateway 进程同时运行的 agent 进程上限（进程内信号量）；集群上限为 主机数 × 每主机副本数 × 该值 |
| `RUSTLIN_MAX_PER_USER` | `1` | 每用户跨所有主机/副本的并发轮数上限（Redis lease）；超出时轮询等待 |
| `RUSTLIN_USERS_DIR` | `/righome/users` | 每用户状态根目录；须在可写卷上并仅由网关 root 使用 |
| `RUSTLIN_SETTINGS_TEMPLATE` | `/righome/settings.toml` | 新用户 settings 模板（必须存在） |
| `RUSTLIN_SKILLS_TEMPLATE` | `/righome/skills` | 新用户 skills 模板目录（存在则复制） |
| `RUSTLIN_UID_BASE` | `20001` | 首个用户 Linux UID；以后逐个 +1。不要与系统账户冲突 |
| `RUSTLIN_MAX_USERS` | `4096` | 最多账户数 |
| `RUST_LOG` | `info` | tracing 日志过滤，例如 `rustlin_gateway=debug` |

模型端点沿用 agent 的环境变量：`OPENAI_BASE_URL`、`OPENAI_API_KEY`（Compose `.env` 里对应
`RIG_BASE_URL`、`RIG_API_KEY`，默认 `http://47.120.70.16:6024/v1`、`sk-local-qwen4-placeholder`）。
容器还有模板用的 `RIG_HOME=/righome`、`RIG_SOURCE=/rig`；子进程逐请求的 `RIG_HOME` 被覆盖成
各用户目录。

多主机模式还需要 `cluster.env` 的 `RUSTLIN_CLUSTER_*`（由 `rustlin-cluster.sh` 消费，不传给
gateway 进程）：`PREFIX`/`DATA_PREFIX`、`INFRA_HOST`/`EDGE_HOST`、`INFRA_ADDRESS`/`INFRA_BIND`、
`POSTGRES_PORT`/`REDIS_PORT`、`NFS_ADDRESS`/`NFS_EXPORT`/`NFS_VERSION`、`NODE_PORT`、
`EDGE_BIND`/`EDGE_PORT`、`SSH_PORT`/`SSH_KEY`、`REPO_DIR`/`STATE_DIR`、`NFS_SEED_FROM`/
`NFS_ALLOW`、`CADDY_IMAGE`/`CADDY_PULL_FROM` 以及上面的 `RUSTLIN_GATEWAY_REPLICAS`。默认值/注释
见根部 `cluster.env.example`；控制器生成各主机 `.cluster/runtime.env`（600），不要手改。

当前集群的两层入口是 Docker Caddy，不再使用自编 `rustlin-proxy`：控制器生成
`.cluster/caddy/edge.Caddyfile` 和 `node-N.Caddyfile`，用 `caddy validate` 预检，node 层用
`caddy reload` 热加载。该镜像由 `CADDY_IMAGE` 选择、缺失时自动 pull（或从 `CADDY_PULL_FROM`
拉取后 tag），见上条。

旧同机 Compose 的自编 `rustlin-proxy` 二进制仍读 `RUSTLIN_PROXY_LISTEN`（默认
`0.0.0.0:8787`）和 `RUSTLIN_PROXY_UPSTREAM`（默认 `rustlin-gateway:8787`）；上游也支持逗号
分隔的多个 `host:port`。这条 legacy 路径和旧同机 Compose 不参与当前 Caddy 集群。

## 旧同机 Compose 部署（`compose.yaml`，保留；当前集群不用）

仓库根目录：

- `compose.yaml`：`rustlin-gateway` 是副本服务（无固定容器名、无 `ports`，只 `expose` 8787；
  `deploy.replicas` 取 `${RUSTLIN_GATEWAY_REPLICAS:-2}`）；`rustlin-proxy` 是唯一发布
  `${RUSTLIN_GATEWAY_PORT:-8787}:8787` 的入口；`rustlin-postgres` 和 `rustlin-redis` 的
  5432/6379 只在同一私有 compose 网络内，不写 `ports`。代理的 `depends_on` 等 gateway
  healthy；它和 gateway 都通过 bash `/dev/tcp` 请求 `/healthz`（镜像里没有 curl/wget）。
- `.env.example` → `.env`（chmod 600，git 忽略）：`POSTGRES_DB`/`POSTGRES_USER`/
  `POSTGRES_PASSWORD`、`REDIS_PASSWORD`、`REDIS_MAXMEMORY`（默认 `256mb`），以及 `RIG_IMAGE`、
  `RUSTLIN_GATEWAY_PORT`、`RIG_MODEL`、`RIG_BASE_URL`、`RIG_API_KEY`、`RUSTLIN_RIG_TOOLS`、
  `RUSTLIN_GATEWAY_REPLICAS`、并发/用户/UID/TTL 等变量。Compose 自己拼出 `DATABASE_URL`
  和 `REDIS_URL`（用户名、密码和 `POSTGRES_*` 都来自 `.env`，不写进仓库）。
- PostgreSQL 用 `postgres:17-alpine`，`pg_isready` healthcheck，卷 `rustlin-postgres-data`。
- Redis 用 `redis:7.4-alpine`，启动参数 `--appendonly yes --appendfsync everysec --requirepass`
  （来自 `REDIS_PASSWORD`）`--maxmemory` `--maxmemory-policy noeviction`，卷
  `rustlin-redis-data`，healthcheck 是带密码的 `redis-cli ping`。
- gateway 用 `rig-env:1.97.1`，`init: true`，挂 `/home/zero/rig:/rig` 和外部卷 `rigtarget`、
  `rigregistry`、`righome`，并把新的共享卷 `rustlin-users` 挂到 `/righome/users`；副本依赖
  两个 store healthy。代理复用同一个 `rig-env` 镜像，挂源码和 `rigtarget` 以运行刚构建的
  `rustlin-proxy`。
- `righome` 保存 `/righome/settings.toml`、`/righome/skills`、`/righome/bin/good` 等模板和
  工具；`rustlin-users` 保存全部用户目录（`<user_id>/righome`、`workspace`）。`rigtarget`
  是编译缓存；这三个外部/共享卷不要删除。`rustlin-postgres-data`、`rustlin-redis-data` 是
  认证与 token family 数据（含撤销状态和跨副本 lease）；它们也不能删。迁移/备份前至少协调
  备份 PostgreSQL 和 `rustlin-users`，并保留 `righome` 中一致版本的模板和 agent。

日常命令（`~/rustlin-gateway.sh`）：

```bash
~/rustlin-gateway.sh start     # 编译 gateway+proxy，创建/更新栈并重启、等所有副本 healthy
~/rustlin-gateway.sh build     # 只编译两个二进制（不改服务）
~/rustlin-gateway.sh scale 4   # 写回 RUSTLIN_GATEWAY_REPLICAS=4，扩到 4 个 gateway 副本并等 healthy
~/rustlin-gateway.sh status    # compose ps，可看到副本编号、代理和两个存储
~/rustlin-gateway.sh logs      # 整个栈末尾 100 行日志
~/rustlin-gateway.sh restart   # 重启 gateway 副本和 proxy（不改环境变量，不会重新构建）
~/rustlin-gateway.sh stop      # 停容器，保留卷
~/rustlin-gateway.sh down      # 删除容器和网络，保留卷
```

`scale` 接受 1–64；它通过脚本安全地改 `.env` 的 `RUSTLIN_GATEWAY_REPLICAS`，重编译后
`compose up` 并等每个副本都 healthy。网关副本没有固定容器名（Compose 生成
`rustlin-rustlin-gateway-1`、`-2`…），所以不要对 `rustlin-gateway` 这个名字执行 `docker exec`
或 `docker restart`；直接 `docker restart <某个副本>` 也不会重读环境变量。改 `.env` 或代码后
用 `~/rustlin-gateway.sh start` 或 `scale N`。`start`/`scale` 若发现旧的无 Compose 标签或旧
单容器 gateway，会先移除它再创建/调整副本服务。`.env` 不提交；密码只放这里。

**从旧单实例升级到共享卷**：新版把新卷 `rustlin-users` 挂到 `/righome/users`，会遮住旧
`righome` 卷里的同名目录。旧部署若已有真实用户目录，必须先停网关，把旧 `/righome/users`
完整复制到 `rustlin-users`（保留所有者和 0700 权限），再启动并检查；本机这次升级前已经确认
`/righome/users` 为空且 PostgreSQL 无用户，所以不需要迁移，也没有数据丢失。没有自动迁移脚本。

手工单测和构建（不依赖数据库）：

```bash
docker run --rm \
  -v /home/zero/rig:/rig -v rigtarget:/rig/target -v rigregistry:/usr/local/cargo/registry \
  -w /rig -e RUSTUP_TOOLCHAIN=1.97.1-x86_64-unknown-linux-gnu \
  rig-env:1.97.1 cargo test -p rustlin-gateway

docker run --rm \
  -v /home/zero/rig:/rig -v rigtarget:/rig/target -v rigregistry:/usr/local/cargo/registry \
  -w /rig -e RUSTUP_TOOLCHAIN=1.97.1-x86_64-unknown-linux-gnu \
  rig-env:1.97.1 cargo build -p rustlin-gateway
```

`cargo test -p rustlin-gateway` 当前有 **14 个 gateway 单元测试 + 2 个 proxy 单元测试**（不依赖外部服务）：请求校验、默认值、
Bearer 解析、token 前缀/唯一性/摘要、`record_from_row`、refresh 请求解析、子进程环境白名单
和超时错误映射，以及 proxy 的多上游解析；数据库/Redis 相关的行为（登录颁发、轮换、重放整族撤销、过期、logout、503
恢复、跨用户 UID 隔离等）用一台真实部署做了 **314 项黑盒检查**（端到端脚本是部署验收工具，
不在仓库里作为 cargo test 运行）。其中包含超时/断连后独立 session 的 shell 工具进程清理、
refresh 过期行保留与后台清理、同一 family 的并发 refresh/logout 等。
随后由 DSH 子代理从干净基线独立复验：最终有效检查 **345/345 通过**；其中原始脚本的 2 个
断言过严（rig 给 shell 自动注入的编辑器分页默认环境变量、以及 rig 会从工具子环境移除
`RIG_SESSION` 的既有安全设计），经实际 agent 进程环境和补充探针 13 项确认均不是网关缺陷。

当前 Caddy L7 版的实测结果：lead 单 gateway 主机（2 副本）**104/0**、临时双逻辑 gateway
主机（4 副本）**80/0**；独立 DSH 子代理从干净基线复验当前部署 **250 通过 / 0 失败**。
关键是两层 Caddy 在同一条 keep-alive 连接上按 HTTP 请求分布到副本；SSE 的 start 先到、
text/done 随生成到达（不是整包缓冲）；扩缩容只重写 node Caddyfile 并 reload；Redis/PG/NFS
和认证逻辑未改。详细类别、数字与限制见上一节“实测范围”和 `README-DOCKER.md`。

历史：同机 L4 扩容版在同一台服务器上另做了 **105 项真实黑盒检查，105 通过 / 0 失败**：
经 proxy 看 `instance`、创建 UID 20001/20002 用户并核对共享卷权限、`scale 2→3→2` 后旧 token
和聊天仍可用、两个副本上的同一 session 续聊、经 proxy 的 SSE、Redis lease 的跨副本串行与
跨用户并行、stale lease 过期后的等待恢复、停一个副本时 proxy 继续 200 且恢复后重新分发，以及
最终清空测试数据。测试前库/Redis/目录均为空，测试后也恢复为空。

随后由独立的 DSH 子代理从干净基线复验扩容版：**160 项通过 / 0 失败**（154 项脚本断言，
另有 6 项初始基线检查）。它复测了经 proxy 命中 2/3 个实例、UID 与共享卷权限、跨用户隔离、
Redis lease 有界 TTL 与约 15 秒续租、同用户跨副本串行且不同用户并行、同 session 跨副本续聊、
SSE、`scale 2→3→2`、停一个副本时 proxy 连续 200 以及恢复后重新分流；最终仍为 2 副本
healthy 且库/Redis/用户目录为空。

历史 L4 多主机 Compose 版在同一台 aibox 上通过 **87 项单节点黑盒检查**（1 个 gateway 主机×2 副本，
`scale 2→3→2`、NFS 共享用户目录、跨副本会话续聊与 SSE、lease 串行、refresh 轮换/重放、
停副本和 node-proxy 恢复）和 **61 项双逻辑节点检查**（`192.168.10.37/32` 地址别名+回环 SSH
第二节点，共 4 副本；跨节点文件/会话、跨节点 lease、refresh 整族撤销、`scale 3→2` 得 6→4
副本、停远端 gateway/proxy 恢复）。验收后恢复成 1 个 gateway 主机×2 副本、库/Redis/用户
目录为空，临时别名/SSH 密钥/第二节点容器网络已删。**限制**：第二节点同机同内核，不是独立
物理机；真实跨机网络、断电和 NFSv4/UID 行为仍需真实第二主机复测，不能把逻辑双节点当成
物理多机验收。infra 的 PostgreSQL/Redis/NFS 仍是单点；详细架构和首次部署/加主机步骤见
根目录 `README-DOCKER.md` 和 `cluster.env.example`/`cluster.nodes.example`。

该版由独立 DSH 子代理从干净基线复验：**165 项通过 / 0 失败**（baseline 24、
users 27、NFS 16、isolation 6、replicas 6、chat 7、SSE 6、mutex 10、tokens 19、scale 19、
failure 7、cleanup 7、final 11）。它在 3 个临时用户上验证了 token/TTL/UID 和 0700 NFS 权限、
两副本 `/api/me` 与跨副本同 session 续聊、经 edge 的 SSE、Redis lease 的跨副本串行和其它用户
并行、跨副本 refresh 重放整族撤销、`scale 3→2` 的 6→4 副本、停启一个 gateway 时 edge 仍
返回 200。终态恢复 2 副本，gateway/node-proxy/edge/infra 全部 healthy，PG users/refresh
0/0、Redis DBSIZE 0、NFS users 目录空，临时文件清理完毕。范围限制：没有做并发 refresh 竞态、
自然 TTL 到期或进程崩溃中请求恢复；这是一轮部署行为验收，不替代真实独立第二主机测试。

### 从旧版本升级

从最早的 `/righome/users/.accounts` 文件账户版升级时，旧账户/永久 token 不被本版读取，没有
自动迁移脚本；本机当时该目录为空。schema 会在 gateway 启动时自动建表。从单 gateway 的
Redis+PostgreSQL 版升级到副本版时，`~/rustlin-gateway.sh scale 2` 会自动移除旧的单容器
`rustlin-gateway`（脚本核对 Compose 标签）并以副本服务重建，同时创建 `rustlin-proxy` 和
`rustlin-users` 卷。**但如果旧 `/righome/users` 里已有用户文件，新卷会先遮住它们，必须按
上一节说明先人工复制进 `rustlin-users` 再启动**；本机升级时该目录为空，所以无迁移。已有
PostgreSQL 表结构不需要手工改，gateway 启动时会自动建立新增索引。

从同机副本版（`compose.yaml`）升级到当前多主机 Compose 版：保留原有 `.env`，新增
`cluster.env`、`cluster.nodes` 并运行 `rustlin-cluster.sh check/up`。先停旧栈，再将旧
`righome` 卷内容以 `rsync -a --numeric-ids` 种到 infra 主机的 `/srv/rustlin/righome`，由
`bootstrap-nfs` 导出给 gateway 地址；旧 `rustlin-users` 若有内容要合入新导出的
`users/`（本机升级时为空）。旧容器/卷不自动删除，确认新栈健康后再清理。不要再对当前集群
运行旧 `~/rustlin-gateway.sh start` 或 `scale`。
