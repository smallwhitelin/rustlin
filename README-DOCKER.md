# 用 Docker 跑 rig（qwen4 端点）

这是这个 rig 源码 checkout 的本地 Docker 运行封装，不改动 rig 上游代码。
用到的文件都在仓库根目录：

| 文件 | 作用 |
| --- | --- |
| `Dockerfile` | 环境镜像 `rig-env:1.97.1`：`rust:1.97.1-slim` + rsproxy cargo 镜像配置 + 环境变量 |
| `rig-run.sh` | `docker run` 启动 rig：挂载源码 + 三个 docker 卷 + qwen4 环境变量 |
| `rig-rebuild.sh` | 一键重建并运行：镜像 → launcher → agent → 运行 |
| `README-DOCKER.md` | 本说明 |
| `.dockerignore` | 让 `docker build` 只取 `Dockerfile`（源码运行时挂载） |
| `settings.minimal.toml` | 最小 agent 配置：保留 tools / skills / 会话等核心，编译时跳过 TUI 等分支 |
| `rustlin-gateway.sh` | Axum 网关 + PostgreSQL + Redis 的 Compose 构建 / 启停脚本 |
| `compose.yaml` | 三个服务 `rustlin-gateway`、`rustlin-postgres`、`rustlin-redis` 和独立数据卷 |
| `.env.example` | `.env` 模板：数据库/Redis 密码、模型端点、并发、TTL 等；`.env` 不进 git |
| `crates/rustlin-gateway/README.md` | 多用户网关的接口、token 刷新/注销、隔离和环境变量说明 |

家目录里有两个指向本目录的符号链接：`~/rig-docker.sh` → `rig-run.sh`，
`~/rig-rebuild.sh` → `rig-rebuild.sh`。

## 快速开始

改完源码，一键重建并运行：

    ~/rig-rebuild.sh -p "你的任务"          # 单次问答（headless），答完退出
    ~/rig-rebuild.sh -p --json "你的任务"    # JSON lines
    ~/rig-rebuild.sh                        # 交互式会话
    ~/rig-rebuild.sh -r <session-id>        # 其他 rig 参数原样传给 rig

不显式重建、直接运行（launcher 自己会 "Build the agent if needed"）：

    ~/rig-docker.sh -p "你的任务"
    ~/rig/rig-run.sh -p "你的任务"

## 改源码后的流程

1. 直接在宿主机改 `/home/zero/rig` 里的源码（文件属主 zero，可直接编辑）。
2. 运行 `~/rig-rebuild.sh [rig 参数]`：
   - `docker build` 按 `Dockerfile` 构建/更新环境镜像（Dockerfile 没变时走缓存）；
   - `cargo build -p rig` 重编 launcher：`/rig/target/debug/rig`；
   - `rig build` 重新生成 agent 工程、增量编译并暂存新 agent；
   - `exec rig-run.sh "$@"` 用新的二进制运行 rig。
3. 只改 agent 侧代码（`rig-harness`、`rig-basics`、`rig-tui`、plugins …）其实可以
   不显式重建 launcher：`rig-run.sh` 启动时 launcher 自己会 "Build the agent if needed"
   增量编译。

## 挂载 / 卷 / 环境变量

宿主机的 `/home/zero/rig`（脚本里的 `$REPO`）→ 容器 `/rig`（bind mount，实时共享，
容器内没有源码副本）。

| docker 卷 | 容器内 | 内容 |
| --- | --- | --- |
| `rigtarget` | `/rig/target` | cargo target：launcher 编译产物（宿主机的 `rig/target` 是空目录，被卷遮住） |
| `rigregistry` | `/usr/local/cargo/registry` | cargo registry 缓存（rsproxy） |
| `righome` | `/righome`（`RIG_HOME`） | agent 构建缓存/暂存、`sessions/`、`build.log` |

`rig-run.sh` 给容器的环境变量：

    RIG_HOME=/righome
    RIG_SOURCE=/rig
    RUSTUP_TOOLCHAIN=1.97.1-x86_64-unknown-linux-gnu
    OPENAI_API_KEY=sk-local-qwen4-placeholder
    OPENAI_BASE_URL=http://47.120.70.16:6024/v1

默认模型 `-m openai/RadixArk/Qwen4-35B-A3B-NVFP4`（加在
`crates/rig-core/src/catalog/models.json` 的 `openai` 下；备份 `models.json.bak-qwen4`）。

可以用环境变量覆盖默认值：`RIG_MODEL`、`RIG_BASE_URL`、`RIG_API_KEY`、`RIG_IMAGE`
（默认 `rig-env:1.97.1`）。如果命令行里自己带了 `-m` / `--model`，就不会再加默认模型。

## 注意

- 不要删掉三个 docker 卷（`docker volume rm` / `docker system prune --volumes`）：
  `rigtarget`、`rigregistry`、`righome` 里是编译缓存和 agent/会话数据。
- 容器是 `--rm` 一次性的；要持久化的东西只落在 `/home/zero/rig`（源码）或 `/righome`（卷）。
- agent 构建日志在 `/righome/build.log`（righome 卷里）。
- 退出码：0 成功；1 launcher/构建错误；2 命令行被拒绝。
- 手工进容器（调试用）：

      docker run --rm -it -v /home/zero/rig:/rig -v rigtarget:/rig/target \
        -v rigregistry:/usr/local/cargo/registry -v righome:/righome -w /rig \
        rig-env:1.97.1 bash

## 网关 Compose 栈：gateway + PostgreSQL + Redis

登录凭据不再只放网关内存或本地 JSON 文件。现在用 Compose 在同一私有网络里运行三个服务：

| 服务 / 容器 | 镜像 | 对外端口 | 持久化 |
| --- | --- | --- | --- |
| `rustlin-gateway` | `${RIG_IMAGE:-rig-env:1.97.1}` | `${RUSTLIN_GATEWAY_PORT:-8787}:8787` | 挂 `/home/zero/rig:/rig` 和外部卷 `rigtarget`、`rigregistry`、`righome` |
| `rustlin-postgres` | `postgres:17-alpine` | 无（仅内部 5432） | `rustlin-postgres-data`：用户、Linux UID、refresh 会话 |
| `rustlin-redis` | `redis:7.4-alpine` | 无（仅内部 6379） | `rustlin-redis-data`：短期 access token、撤销 family 标记；AOF everysec |

首次启动（在 `/home/zero/rig`）：

    cp .env.example .env
    # 编辑 .env，把 POSTGRES_PASSWORD 和 REDIS_PASSWORD 换成两个不同的随机值（openssl rand -hex 32）
    chmod 600 .env
    ~/rustlin-gateway.sh start

`start` 会增量 `cargo build -p rustlin-gateway`，`docker compose ... up -d --wait`
（等 PostgreSQL/Redis 的 healthcheck 通过），然后重启 gateway 让刚编译的二进制真正生效并等待
`/healthz` healthy。旧单容器 `rustlin-gateway` 没有 compose project 标签时会被先移除，再创建
Compose 服务（应用名 `rustlin`）。`.env` 只存在宿主机、权限 600 且被 git 忽略；Compose 用它拼出
容器内 `DATABASE_URL`、`REDIS_URL`，密码不会出现在 README/仓库里。

    ~/rustlin-gateway.sh status     # 三服务状态/健康
    ~/rustlin-gateway.sh logs       # 三服务末尾日志
    ~/rustlin-gateway.sh restart    # 仅重启 gateway（不重新读 .env、不重建二进制）
    ~/rustlin-gateway.sh stop       # 停三服务，保留容器和卷
    ~/rustlin-gateway.sh down       # 删三服务容器，保留卷

`docker restart rustlin-gateway` 不会读入修改后的 `.env`；改环境变量或代码后运行
`~/rustlin-gateway.sh start`。`docker compose` 且只 build 的 `~/rustlin-gateway.sh build`
不会动服务。不要删 `rustlin-postgres-data`、`rustlin-redis-data`（认证数据，升级前要备份）；
也不要删旧的 `righome`、`rigtarget`、`rigregistry`。备份 PostgreSQL 可在宿主机运行
`docker exec rustlin-postgres pg_dump -U rustlin rustlin > rustlin.sql`（输出含账户与 token 摘要，
按敏感文件保护）。

`.env` 可覆盖的网关变量：

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `POSTGRES_DB` / `POSTGRES_USER` / `POSTGRES_PASSWORD` | `rustlin` / `rustlin` / 必填 | PostgreSQL 数据库、用户和密码 |
| `REDIS_PASSWORD` / `REDIS_MAXMEMORY` | 必填 / `256mb` | Redis requirepass（AOF everysec、noeviction） |
| `RIG_MODEL` / `RIG_BASE_URL` / `RIG_API_KEY` | Qwen4 模型 / 本机 6024 端点 / 本地占位密钥 | agent 模型和端点 |
| `RUSTLIN_RIG_TOOLS` | `read,edit,write,shell` | 给 agent 的工具 |
| `RUSTLIN_MAX_CONCURRENCY` / `RUSTLIN_MAX_PER_USER` | `8` / `1` | 全网关 / 每用户同时 agent 进程上限 |
| `RUSTLIN_MAX_USERS` / `RUSTLIN_UID_BASE` | `4096` / `20001` | 用户数和首个 Linux UID |
| `RUSTLIN_ACCESS_TTL_SECONDS` | `1800` | 短期 access token：Redis key TTL，也是 API 的 `expires_in` |
| `RUSTLIN_REFRESH_TTL_SECONDS` | `2592000` | 长期 refresh token：PostgreSQL 会话到期（30 天） |
| `RUSTLIN_TURN_TIMEOUT_SECONDS` | `1800` | 单轮完整调用（含工具）的超时秒数；超时 JSON 504 `turn_timeout`，SSE `error` |
| `RUSTLIN_REFRESH_CLEANUP_INTERVAL_SECONDS` | `3600` | 后台清理早于 refresh 过期超过 7 天的行的间隔（秒） |

网关还认 `DATABASE_URL`、`REDIS_URL`、`RUSTLIN_GATEWAY_ADDR`、`RUSTLIN_USERS_DIR`、
`RUSTLIN_SETTINGS_TEMPLATE`、`RUSTLIN_SKILLS_TEMPLATE`、`RUSTLIN_RIG_BIN`，完整契约与错误码见
`crates/rustlin-gateway/README.md`。不要把 PostgreSQL 5432 或 Redis 6379 发布到宿主机/公网。

认证流程概要：`POST /api/users` 返回一次性的 `access_token`（`rla_…`，服务端只在 Redis 存
SHA-256 key）和 `refresh_token`（`rlr_…`，服务端只在 PostgreSQL 存 SHA-256）。聊天请求用
`Authorization: Bearer <access_token>`；access 默认 30 分钟后 `401 invalid_token`。用
`POST /api/auth/refresh`（body `{"refresh_token":"rlr_…"}`）串行换一对新 token：旧 refresh 立即
失效，普通刷新后旧 access 仍可用到自己的 TTL。重放旧的已用 refresh 会撤销整个 token family
（包括所有 access 和刚换出的 refresh）；`POST /api/auth/logout` 同样立刻撤销整个 family。
Redis 或 PostgreSQL 故障使认证返回 `503 auth_unavailable` 而非 401，客户端此时不应删除 token
或登出。并发刷新请合并（single-flight），不要用同一 refresh 并发请求。当前没有手机号/密码
登录、找回入口、注册限流或管理员删用户的 HTTP 接口，注册接口公开；上公网前要加 HTTPS 终止
和防火墙，并注意每个用户的并发限制目前仅在同一网关进程内有效。refresh/logout 会在 PostgreSQL
内串行化同一 family；access 除查 Redis 外还检查 PostgreSQL 中该 family 的活跃 refresh 行（数据库
是撤销与过期的真源），所以删掉 Redis 的撤销标记也不能让已撤销的 token 复活。过期超过 7 天的
refresh 行会被后台任务按 `RUSTLIN_REFRESH_CLEANUP_INTERVAL_SECONDS` 清理。

agent 子进程会先清空环境，只透传白名单及 `OPENAI_BASE_URL`/`OPENAI_API_KEY` 等模型设置，
不会得到 `DATABASE_URL`、`REDIS_URL` 等网关密码。整轮执行受 `RUSTLIN_TURN_TIMEOUT_SECONDS`
限制（默认 1800 秒）；超时或 SSE 客户端断开时，网关先向 rig 发 SIGTERM，让 rig 用自己的
进程 ledger 清理独立 session 中的 shell 工具进程，最多等 10 秒后 SIGKILL，并发名额随之释放。

部署验收（2027-01-01，本机 aibox）实测通过：14 个无外部依赖的 cargo 单测，以及 314 项真实
端到端检查——创建 4 个 UID 20001–20004 用户；无/坏 token 401；access 过期与 refresh 轮换；
旧 refresh 重放导致新 access 也立即 401；logout 立即撤销；工具 shell 以分配 UID 运行；用户 2
无法读用户 1 的 0700 目录；PostgreSQL/Redis 分别停掉时认证 503、恢复后自愈；重启网关后会话
仍有效；测试结束清空测试账户、会话和凭据。验收脚本是临时测试工具，不在仓库中。
本轮新增验证还覆盖超时后 shell 工具进程无残留、环境变量不泄漏网关凭据、PostgreSQL 作为
refresh 有效性的真源、同一 family 的并发刷新/注销，以及 7 天后过期的 refresh 行清理。
随后 DSH 子代理从干净基线独立复验，最终有效检查 **345/345 通过**（原始 343 PASS/2 FAIL 的
两条断言经查证是 rig 的既有环境行为：工具子进程默认注入编辑器变量、且会移除 AGENT_ONLY 的
`RIG_SESSION`；实际 agent 进程环境与补充探针 13 项确认网关实现正确）。测试账户、PG 行与
Redis 键均已清空。

## 最小配置（编译时跳过 TUI 等）

仓库根目录的 `settings.minimal.toml` 放到 RIG_HOME（`righome` 卷的 `/righome/settings.toml`）：

    docker run --rm -v righome:/righome -v /home/zero/rig:/rig:ro rig-env:1.97.1 \
      cp /rig/settings.minimal.toml /righome/settings.toml

该配置关闭 `rig-tui` 和 `rig-plugins` 两条分支，并禁用 `rig-basics` 的
activity、attach / remote hosts、reload / update、`/plugins`、`/help`、welcome，
保留 read / edit / write / shell 四个工具、skills、AGENTS.md、模型、会话、
压缩、用量、登录和打印。`rig build` 生成的 `/righome/project/Cargo.toml`
只依赖 `rig-harness` 与 `rig-basics`（不再有 `rig-tui`、`rig-plugins`
和 `rig-basics` 的 `tui` feature），所以这部分不编译。

检查配置（会构建 agent）：

    docker run --rm -v /home/zero/rig:/rig:ro -v rigtarget:/rig/target:ro \
      -v rigregistry:/usr/local/cargo/registry -v righome:/righome \
      -e RIG_HOME=/righome -e RIG_SOURCE=/rig \
      -e RUSTUP_TOOLCHAIN=1.97.1-x86_64-unknown-linux-gnu \
      rig-env:1.97.1 /rig/target/debug/rig plugin check --build

设置或修改 `/righome/settings.toml` 后，下一次走 launcher 的 `~/rig-run.sh` /
`~/rig-rebuild.sh` 会重新生成工程并增量构建；也可以执行
`docker exec rustlin-gateway /rig/target/debug/rig build` 预编译，构建成功的
`good` 会落到 `/righome/bin/`。已经运行的 `rustlin-gateway` **不会**因为模板文件变了就自己
重新 cargo；新请求直接运行的是上一次构建好的 `/righome/bin/good`。
`rustlin-gateway` 默认给 agent 加 `--tools=read,edit,write,shell`，并使用最小配置；多用户版直接调用已编译的 `/righome/bin/good`，每用户同时最多 1 轮、全网关同时最多 8 轮（默认值，可用 `RUSTLIN_MAX_PER_USER` / `RUSTLIN_MAX_CONCURRENCY` 覆盖）。

新用户由 `POST /api/users` 建立，目录在 `/righome/users/<user_id>/`，网关将其 agent 子进程降到分配的 Linux UID 再执行，因此每个用户只能看到自己的 `righome/settings.toml`、skills、workspace 和会话。请保留 `/righome/settings.toml` 和 `/righome/skills/` 作为新用户模板；修改它们不会回填已有用户。

会话续接：把响应中的 `session` id 填回 `/api/chat` 或 `/api/chat/stream`。网关给直接运行的 `good` 设置 `RIG_SESSION` 环境变量（launcher 的 `-r` 不适用于 `good`）。会话 id 按用户隔离，同 id 在两个用户下是两份独立会话。

改完网关代码或 `.env` 用 `~/rustlin-gateway.sh start` 增量编译并由 Compose 更新服务，脚本会重启
gateway 让新二进制生效并等 healthy。只执行 `docker restart rustlin-gateway` 不会重读 `.env`；
环境变量是创建容器时确定的，改 `.env` 后必须走 `start`（或 `docker compose up -d`）。

全新构建单次实测（同机、同镜像、空 RIG_HOME）：默认完整插件 858 秒（14m18s，
cargo 报 14m13s），target 3.6G；最小配置 753 秒（12m33s，cargo 报 12m29s），
target 3.1G。约省时 12%、target 小 14%。大头是共用依赖，完整编译仍要十几分钟；
切换后旧 target 里的 TUI 编译产物会留在卷里，不会自动删除。
