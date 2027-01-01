# rustlin-gateway

`rustlin-gateway` 是 rustlin 的多用户 Axum HTTP/SSE 网关。前端用 `POST /api/users` 领取
`user_id`、Linux UID 和一对短期 access / 长期 refresh token，用 access token 请求
`/api/me`、`/api/chat`、`/api/chat/stream`；access 过期后用 refresh token 换一对新 token。
每个用户有独立的 `RIGHOME`、工作目录、Linux UID 和会话，agent 的 shell 工具也以该 UID 运行。

网关是三个 Docker Compose 服务之一：短期凭据放 Redis，账户和长期 refresh 会话放
PostgreSQL，用户工作文件在 `righome` 卷。开发说明和实测结果也见仓库根目录的
`README-DOCKER.md` 与 `README.md`。

## 快速开始（Compose）

在仓库根目录（服务器上是 `/home/zero/rig`）：

```bash
cd /home/zero/rig
cp .env.example .env
# 在 .env 里把 POSTGRES_PASSWORD 和 REDIS_PASSWORD 改成两个独立随机值，例如 openssl rand -hex 32
chmod 600 .env

~/rustlin-gateway.sh start   # 增量编译网关，启动/更新三个服务并等待 healthy
```

`start` 会先构建 `/rig/target/debug/rustlin-gateway`，再 `docker compose up -d --wait`，最后
重启网关让绑定目录里刚构建的二进制生效并等待健康检查通过。重复执行是安全的。`.env` 不进 git；
`.env.example` 只有占位符。

```bash
# 1. 分配一个用户
curl -sS -X POST http://127.0.0.1:8787/api/users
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
curl -sS http://127.0.0.1:8787/api/me -H "Authorization: Bearer $ACCESS"

curl -sS -X POST http://127.0.0.1:8787/api/chat \
  -H "Authorization: Bearer $ACCESS" -H 'Content-Type: application/json' \
  -d '{"text":"你好"}'

# 3. access 过期（401 invalid_token）后换新对；请串行调用 refresh
curl -sS -X POST http://127.0.0.1:8787/api/auth/refresh \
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

公开。依次对 PostgreSQL 执行 `SELECT 1`、对 Redis `PING`，两者都正常才返回 `200 {"ok":true}`；
任一个不可用返回 `503 auth_unavailable`。Compose 的 gateway healthcheck 调用此端点。

### `POST /api/users`

公开注册，不需要请求体。创建用户、Linux UID（从 `RUSTLIN_UID_BASE` 默认 20001 递增）、私有目录及
首个 token family，返回 `201`，字段见上。账户数达到 `RUSTLIN_MAX_USERS` 后返回
`429 too_many_users`。`user_id` 是服务端随机生成的 `u-` + 16 hex。

### `GET /api/me`

返回当前 access 对应的 `user_id`、`uid`、`created_at` 和 `max_per_user`。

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
让浏览器自动带上别人的身份。上公网前仍应加 HTTPS；不要把 8787 明文直接公开。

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
  `/rig/target/debug/rig` 启动器。`rustlin-gateway.sh` / Compose 已把 `RUSTLIN_RIG_BIN` 指向 good。
- **并发（当前仅单网关进程有效）**：全局默认最多 8 个 agent（`RUSTLIN_MAX_CONCURRENCY`）；每用户
  默认最多 1 个（`RUSTLIN_MAX_PER_USER=1`），同一用户新请求排队。调大每用户并发会让多个进程
  共享同一 RIGHOME，需要自行处理会话/文件一致性。许可信号量在进程内；以后运行多个网关副本时，
  需要改用 Redis 做每用户分布式锁/配额，不能把这个限制原样当作集群保证。
- **账户管理**：账户在 PostgreSQL（`users`、`refresh_sessions` 启动时自动 `CREATE IF NOT EXISTS`）。
  删除测试或注销账户需同时清理数据库和目录，例如
  `DELETE FROM users WHERE user_id='…'`（refresh 级联删除）、`rm -rf /righome/users/<user_id>`，
  有需要可用 `FLUSHDB` 清 Redis。当前**没有管理员吊销/删除账户的 HTTP 接口**；不要手工改 Redis
  key 来代替正常 refresh/logout。旧的 `.accounts/*.json` 文件账户机制已移除，本版不自动迁移旧账户。
- **限制**：`POST /api/users` 是开放注册，没有邮箱验证、管理员审批或注册限流；没有手机号/密码
  登录或找回入口；没有管理员批量吊销。HTTP 还没有 TLS，上公网前必须有 HTTPS 终止、注册/请求
  限速和防火墙。只支持单网关/单机存储：`righome` 卷和用户目录是本地共享卷，扩容多副本/跨机前
  需另行设计共享存储、调度和把并发锁移到 Redis。不要把 PostgreSQL/Redis 端口发布到公网。

## 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `DATABASE_URL` | 无（必填） | PostgreSQL URL，例如 `postgres://rustlin:…@rustlin-postgres:5432/rustlin?sslmode=disable`。缺失时启动失败 `database_url_missing` |
| `REDIS_URL` | 无（必填） | Redis URL，例如 `redis://:…@rustlin-redis:6379/0`。缺失时启动失败 `redis_url_missing` |
| `RUSTLIN_ACCESS_TTL_SECONDS` | `1800` | access token 和 Redis access key 的 TTL（秒，>0） |
| `RUSTLIN_REFRESH_TTL_SECONDS` | `2592000` | refresh token 的 TTL（秒，>0，也用于 Redis revoked-family 标记的过期上限） |
| `RUSTLIN_TURN_TIMEOUT_SECONDS` | `1800` | 一轮完整 agent 调用（含工具）的时限（秒，>0）；超时返回/发送 `turn_timeout` |
| `RUSTLIN_REFRESH_CLEANUP_INTERVAL_SECONDS` | `3600` | 后台清理早于过期超过 7 天的 refresh 行的间隔（秒，>0） |
| `RUSTLIN_GATEWAY_ADDR` | `0.0.0.0:8787` | 监听地址（`main.rs` 读取） |
| `RUSTLIN_RIG_BIN` | `rig` | agent 二进制；Compose 里设 `/righome/bin/good`，旧 launcher 不再使用 |
| `RUSTLIN_RIG_MODEL` | `openai/RadixArk/Qwen4-35B-A3B-NVFP4` | 传给 agent 的 `--model` |
| `RUSTLIN_RIG_TOOLS` | `read,edit,write,shell` | 传给 agent 的 `--tools=<值>`；空字符串关闭工具 |
| `RUSTLIN_MAX_CONCURRENCY` | `8` | 整个网关同时运行的 agent 进程上限，超出排队 |
| `RUSTLIN_MAX_PER_USER` | `1` | 每用户同时运行的 agent 进程上限，超出排队 |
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

## Compose 部署（Redis + PostgreSQL + gateway）

仓库根目录：

- `compose.yaml`：三服务 `rustlin-gateway`、`rustlin-postgres`、`rustlin-redis`，同一私有
  compose 网络 `rustlin_default`。只有 gateway 发布 `${RUSTLIN_GATEWAY_PORT:-8787}:8787`。
  PostgreSQL 的 5432 和 Redis 的 6379 只在网络内，不写 `ports`。
- `.env.example` → `.env`（chmod 600，git 忽略）：`POSTGRES_DB`/`POSTGRES_USER`/
  `POSTGRES_PASSWORD`、`REDIS_PASSWORD`、`REDIS_MAXMEMORY`（默认 `256mb`），以及 `RIG_IMAGE`、
  `RUSTLIN_GATEWAY_PORT`、`RIG_MODEL`、`RIG_BASE_URL`、`RIG_API_KEY`、`RUSTLIN_RIG_TOOLS`、
  并发/用户/UID/TTL 等变量。Compose 自己拼出 `DATABASE_URL` 和 `REDIS_URL`。
- PostgreSQL 用 `postgres:17-alpine`，`pg_isready` healthcheck，卷 `rustlin-postgres-data`。
- Redis 用 `redis:7.4-alpine`，启动参数 `--appendonly yes --appendfsync everysec --requirepass`
  （来自 `REDIS_PASSWORD`）`--maxmemory` `--maxmemory-policy noeviction`，卷
  `rustlin-redis-data`，healthcheck 是带密码的 `redis-cli ping`。
- gateway 用 `rig-env:1.97.1`，`init: true`，挂 `/home/zero/rig:/rig` 和外部卷 `rigtarget`、
  `rigregistry`、`righome`；`depends_on` 两个 store 的 `condition: service_healthy`；healthcheck
  通过 bash `/dev/tcp` 请求 `/healthz`（镜像里没有 curl/wget）。
- 外部卷 `righome` 保存旧模板、good 和所有用户目录，`rigtarget` 是编译缓存；不要删除。新增的
  `rustlin-postgres-data`、`rustlin-redis-data` 是认证数据，备份/迁移前不要删除。

日常命令（`~/rustlin-gateway.sh`）：

```bash
~/rustlin-gateway.sh start     # 构建网关，compose up --wait，重启 gateway 并等 healthy
~/rustlin-gateway.sh build     # 只编译网关二进制（不改服务）
~/rustlin-gateway.sh status    # compose ps
~/rustlin-gateway.sh logs      # 三服务末尾日志
~/rustlin-gateway.sh restart   # 仅重启 gateway（不改环境变量，不会重建二进制）
~/rustlin-gateway.sh stop      # 停三服务，保留卷
~/rustlin-gateway.sh down      # 删除三服务容器，保留卷
```

`docker restart rustlin-gateway` 不会重新读取环境变量；改 `.env` 或代码后应运行
`~/rustlin-gateway.sh start`。`start` 若发现旧的单容器 `rustlin-gateway` 没有本 compose 项目
标签，会先删除它再创建三服务。`.env` 不提交；把密码放这里而不是命令行参数/README。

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

`cargo test -p rustlin-gateway` 当前有 **14** 个不依赖外部服务的单元测试：请求校验、默认值、
Bearer 解析、token 前缀/唯一性/摘要、`record_from_row`、refresh 请求解析、子进程环境白名单
和超时错误映射等。数据库/Redis 相关的行为（登录颁发、轮换、重放整族撤销、过期、logout、503
恢复、跨用户 UID 隔离等）用一台真实部署做了 **314 项黑盒检查**（端到端脚本是部署验收工具，
不在仓库里作为 cargo test 运行）。其中包含超时/断连后独立 session 的 shell 工具进程清理、
refresh 过期行保留与后台清理、同一 family 的并发 refresh/logout 等。
随后由 DSH 子代理从干净基线独立复验：最终有效检查 **345/345 通过**；其中原始脚本的 2 个
断言过严（rig 给 shell 自动注入的编辑器分页默认环境变量、以及 rig 会从工具子环境移除
`RIG_SESSION` 的既有安全设计），经实际 agent 进程环境和补充探针 13 项确认均不是网关缺陷。

### 从旧单容器升级

先备份原容器配置，再生成 `.env`；`~/rustlin-gateway.sh start` 会自动移除旧单容器并以相同名字
创建 compose 的 gateway 服务。旧版 `/righome/users/.accounts` 账户/永久 token 不被本版读取，
没有自动迁移脚本；本机升级时该目录为空，无需迁移。schema 会在 gateway 启动时自动建表。
如果 Redis/PG 仍在启动，gateway 的 `depends_on` 会先等其健康后再启动。
