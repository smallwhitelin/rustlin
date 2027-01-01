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
| `rustlin-gateway.sh` | 多副本网关 + proxy + PostgreSQL + Redis 的 Compose 构建 / 启停 / 扩缩容脚本（含 `scale N`） |
| `compose.yaml` | `rustlin-gateway` 副本服务、`rustlin-proxy`、`rustlin-postgres`、`rustlin-redis` 和独立卷（含共享 `rustlin-users`） |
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

## 网关 Compose 栈：gateway 副本 + proxy + PostgreSQL + Redis

登录凭据不再只放网关内存或本地 JSON 文件。Compose 在同一私有网络里运行无状态的 gateway
副本（默认 2 个）、一个代理和两个集中存储；副本可以水平增减，状态都放在共享后端：

| 服务 / 容器 | 镜像 | 对外端口 | 持久化 |
| --- | --- | --- | --- |
| `rustlin-gateway`（副本服务，容器名 `rustlin-rustlin-gateway-1/2/…`） | `${RIG_IMAGE:-rig-env:1.97.1}` | 无，仅网络内 `expose 8787` | 挂 `/home/zero/rig:/rig`、外部卷 `rigtarget`/`rigregistry`/`righome`，以及共享卷 `rustlin-users:/righome/users` |
| `rustlin-proxy` | 同上 | `${RUSTLIN_GATEWAY_PORT:-8787}:8787` | 同一个网关二进制镜像，挂源码与 `rigtarget` 以运行 `/rig/target/debug/rustlin-proxy` |
| `rustlin-postgres` | `postgres:17-alpine` | 无（仅内部 5432） | `rustlin-postgres-data`：用户、Linux UID、refresh 会话 |
| `rustlin-redis` | `redis:7.4-alpine` | 无（仅内部 6379） | `rustlin-redis-data`：短期 access token、撤销 family 标记、跨副本每用户 lease；AOF everysec |

`rustlin-proxy` 是对入站 TCP 连接的 round-robin 转发器（每 2 秒重解析
`rustlin-gateway:8787` 的多个副本地址，2 秒连接超时，失败可试下一个地址，连上后双向透传）。
只有它发布宿主机端口；`/healthz` 返回的 `instance` 是容器 HOSTNAME，可用来确认请求命中不同副本。
代理不做 HTTP 级重试、TLS 终止或主动健康摘除——已建立连接固定在一个上游直到断开。

首次启动（在 `/home/zero/rig`）：

    cp .env.example .env
    # 编辑 .env，把 POSTGRES_PASSWORD 和 REDIS_PASSWORD 换成两个不同的随机值（openssl rand -hex 32）
    chmod 600 .env
    ~/rustlin-gateway.sh start

`start` 会增量 `cargo build -p rustlin-gateway`（同时编译 gateway 和 proxy），
`docker compose ... up -d --wait`（等存储 healthy 以及默认 2 个 gateway 副本、proxy 都 healthy），
然后重启全部 gateway 副本和 proxy 让刚编译的二进制真正生效。无固定容器名的 gateway 不会再
以 `rustlin-gateway` 这个名字出现；旧单容器 `rustlin-gateway`（无本项目标签或旧 Compose 单实例）
会由脚本先移除再创建副本服务（应用名 `rustlin`）。`.env` 只存在宿主机、权限 600 且被 git
忽略；Compose 用它拼出容器内 `DATABASE_URL`、`REDIS_URL`，密码不会出现在 README/仓库里。

    ~/rustlin-gateway.sh status     # 看全部 gateway 副本、proxy、两个存储的 healthy 状态
    ~/rustlin-gateway.sh logs       # 整个栈末尾 100 行日志
    ~/rustlin-gateway.sh scale 4    # 持久化写 .env 的 RUSTLIN_GATEWAY_REPLICAS=4，扩到 4 副本并等 healthy
    ~/rustlin-gateway.sh restart    # 重启 gateway 副本和 proxy（不重新读 .env、不重建二进制）
    ~/rustlin-gateway.sh stop       # 停栈，保留容器和卷
    ~/rustlin-gateway.sh down       # 删容器和网络，保留卷

`scale` 接受 1–64；`RUSTLIN_GATEWAY_REPLICAS` 是唯一设置副本数的地方，改完重新 `cargo build`
会用 Compose 的 `deploy.replicas` 增减 `rustlin-rustlin-gateway-N` 容器。直接 `docker restart`
某个副本不会重读 `.env`；改环境变量或代码后运行 `~/rustlin-gateway.sh start` 或 `scale N`。
只 build 的 `~/rustlin-gateway.sh build` 不动服务。**不要删** `rustlin-postgres-data`、
`rustlin-redis-data`、`rustlin-users`；也不要删旧的 `righome`、`rigtarget`、`rigregistry`。
备份 PostgreSQL 可在宿主机运行
`docker exec rustlin-postgres pg_dump -U rustlin rustlin > rustlin.sql`（输出含账户与 token 摘要，
按敏感文件保护）。还需要在一致时间点备份 `rustlin-users`（用户目录）以及 `righome` 里一致的
agent 模板/二进制，否则只恢复 PostgreSQL 也拿不到对应用户文件。

**共享卷迁移警告**：新版把新建的 `rustlin-users` 挂到 `/righome/users`，会遮住旧 `righome`
卷里的同名目录。旧部署若已有真实用户文件，要先停网关，把旧 `/righome/users` 完整复制进
`rustlin-users` 并保留数值属主和 0700 权限，再启动；本机这次升级确认旧目录为空、DB 无用户，
所以无数据丢失也不需要迁移。没有自动迁移脚本。

`.env` 可覆盖的网关变量：

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `POSTGRES_DB` / `POSTGRES_USER` / `POSTGRES_PASSWORD` | `rustlin` / `rustlin` / 必填 | PostgreSQL 数据库、用户和密码 |
| `REDIS_PASSWORD` / `REDIS_MAXMEMORY` | 必填 / `256mb` | Redis requirepass（AOF everysec、noeviction） |
| `RIG_MODEL` / `RIG_BASE_URL` / `RIG_API_KEY` | Qwen4 模型 / 本机 6024 端点 / 本地占位密钥 | agent 模型和端点 |
| `RUSTLIN_GATEWAY_PORT` | `8787` | 仅 `rustlin-proxy` 发布的宿主机端口 |
| `RUSTLIN_GATEWAY_REPLICAS` | `2` | `rustlin-gateway` 副本数；`scale N` 会写回 `.env`。N 副本的并发上限是 N×`RUSTLIN_MAX_CONCURRENCY` |
| `RUSTLIN_RIG_TOOLS` | `read,edit,write,shell` | 给 agent 的工具 |
| `RUSTLIN_MAX_CONCURRENCY` / `RUSTLIN_MAX_PER_USER` | `8` / `1` | 每个 gateway 进程 / 每用户跨所有副本同时运行的 agent 轮数上限 |
| `RUSTLIN_MAX_USERS` / `RUSTLIN_UID_BASE` | `4096` / `20001` | 用户数和首个 Linux UID |
| `RUSTLIN_ACCESS_TTL_SECONDS` | `1800` | 短期 access token：Redis key TTL，也是 API 的 `expires_in` |
| `RUSTLIN_REFRESH_TTL_SECONDS` | `2592000` | 长期 refresh token：PostgreSQL 会话到期（30 天） |
| `RUSTLIN_TURN_TIMEOUT_SECONDS` | `1800` | 单轮完整调用（含工具）的超时秒数；超时 JSON 504 `turn_timeout`，SSE `error` |
| `RUSTLIN_REFRESH_CLEANUP_INTERVAL_SECONDS` | `3600` | 后台清理早于 refresh 过期超过 7 天的行的间隔（秒） |

网关还认 `DATABASE_URL`、`REDIS_URL`、`RUSTLIN_GATEWAY_ADDR`、`RUSTLIN_INSTANCE_ID`、
`RUSTLIN_USERS_DIR`、`RUSTLIN_SETTINGS_TEMPLATE`、`RUSTLIN_SKILLS_TEMPLATE`、`RUSTLIN_RIG_BIN`；
`rustlin-proxy` 认 `RUSTLIN_PROXY_LISTEN`（默认 `0.0.0.0:8787`）和
`RUSTLIN_PROXY_UPSTREAM`（默认 `rustlin-gateway:8787`），Compose 已固定设置。完整契约与错误码见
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
和防火墙。refresh/logout 会在 PostgreSQL 内串行化同一 family；access 除查 Redis 外还检查
PostgreSQL 中该 family 的活跃 refresh 行（数据库是撤销与过期的真源），所以删掉 Redis 的撤销
标记也不能让已撤销的 token 复活。过期超过 7 天的 refresh 行会被后台任务按
`RUSTLIN_REFRESH_CLEANUP_INTERVAL_SECONDS` 清理。

并发控制现在是跨副本的：`RUSTLIN_MAX_CONCURRENCY` 是每个 gateway 进程的本地信号量上限，集群
上限随副本数线性增长；`RUSTLIN_MAX_PER_USER` 用 Redis 的
`rustlin:user-slot:{user_id}:{index}` lease（`SET NX PX 60000`，15 秒续租、结束/超时 CAS
释放）在所有副本上生效。同一用户的新请求轮询等待空槽，等待到一轮超时仍无槽则返回
`429 user_busy`。正常副本退出立即释放，硬崩溃最迟 60 秒过期；这个租约不是 fencing token，
进程被暂停超过 60 秒或与 Redis 分区超过租期时不能严格保证每用户上限，所以不要把
`RUSTLIN_MAX_PER_USER` 调到大于 1 后让多进程共用 RIGHOME 而不处理文件一致性。

### 扩缩容与多机边界

实测的扩容方式是同一 Docker 主机上增加 gateway 容器：同机加 CPU/内存后提高
`RUSTLIN_MAX_CONCURRENCY` 或运行 `~/rustlin-gateway.sh scale N`。默认 Compose 中的副本共享
同一 PostgreSQL、Redis 和 `rustlin-users` 卷，所以扩缩容、重启单个副本不会中断其他副本；
任意存活副本都能用同一 access token 接同一 session。本轮已实测 2→3→2、每用户跨副本互斥、
不同用户并行、同 session 跨副本续聊/SSE、停一个副本后由 proxy 继续服务和恢复。

**目前默认 Compose 只覆盖同机多副本，没有跨机器自动化，也没有跨机实测。** 要真加到第二台
机器，至少需要：所有主机上的 gateway 都指向同一个可达且隔离的 PostgreSQL 和 Redis（不是各
自一份本地 Compose 存储）；`/righome/users` 在每台主机都是同一份共享 POSIX 文件系统（NFS/
CephFS 等，保留数值 UID/GID、0700、chown 和锁语义），不再用本机 named volume；模板与
`/righome/bin/good` 也要共享或同步为同一版本；入口用能发现所有主机 gateway 地址的负载均衡
或 DNS（自带 proxy 只会解析一个主机名成多个地址，不负责跨宿主机服务发现）；网络/端口
规划也不能重复。网关本身是无状态的且锁/凭据已集中，但部署上仍需要这些共享基础设施。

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

本轮扩容版又在同一台 aibox 上通过 **105 项黑盒检查**（0 失败）：经代理获得 2 个副本的不同
`instance`、`scale 2→3→2`、创建两个用户并验证共享卷文件夹属主/权限、access token 跨扩容和
故障持续有效、同一 session 在两个副本上续聊、经 proxy 的 SSE、`RUSTLIN_MAX_PER_USER=1` 的
跨副本串行和不同用户并行、stale Redis lease 到期后的等待成功、停一个副本时 proxy 继续 200
且恢复后重新分发，最后清空 2 个测试用户和 Redis。该脚本也是临时验收工具，不入仓库。

随后 DSH 子代理从干净基线独立复验扩容版，结果为 **160 项通过 / 0 失败**（154 项脚本断言
与 6 项初始基线检查）。它实测到 Redis lease 约 15.3 秒续租、A 上同用户慢请求运行期间 B
上的同用户请求继续等待而另一用户先完成、`scale 3` 15.49 秒 / `scale 2` 10.24 秒、停一个
gateway 后经 proxy 连续 30 次 health 全部 200 且恢复后两个实例重新分流；最终恢复 2 副本
healthy、库/Redis/用户目录为空。跨主机存储与网络仍未验收。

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
`docker exec rustlin-rustlin-gateway-1 /rig/target/debug/rig build` 预编译，构建成功的
`good` 会落到 `/righome/bin/`。已经运行的 `rustlin-gateway` **不会**因为模板文件变了就自己
重新 cargo；新请求直接运行的是上一次构建好的 `/righome/bin/good`。
`rustlin-gateway` 默认给 agent 加 `--tools=read,edit,write,shell`，并使用最小配置；多用户版
直接调用已编译的 `/righome/bin/good`，每用户跨所有副本最多 1 轮、每个 gateway 副本最多 8 轮
（默认值，可用 `RUSTLIN_MAX_PER_USER` / `RUSTLIN_MAX_CONCURRENCY` 覆盖）。

新用户由 `POST /api/users` 建立，目录在共享卷 `rustlin-users` 挂载的
`/righome/users/<user_id>/`，网关将其 agent 子进程降到分配的 Linux UID 再执行，因此每个用户
只能看到自己的 `righome/settings.toml`、skills、workspace 和会话。请保留
`/righome/settings.toml` 和 `/righome/skills/` 作为新用户模板；修改它们不会回填已有用户。

会话续接：把响应中的 `session` id 填回 `/api/chat` 或 `/api/chat/stream`。网关给直接运行的 `good` 设置 `RIG_SESSION` 环境变量（launcher 的 `-r` 不适用于 `good`）。会话 id 按用户隔离，同 id 在两个用户下是两份独立会话。

改完网关代码或 `.env` 用 `~/rustlin-gateway.sh start` 增量编译并由 Compose 更新服务，脚本会重启
所有 gateway 副本和 proxy 让新二进制生效并等 healthy。`docker restart` 某个副本不会重读
`.env`；环境变量是创建容器时确定的，改 `.env` 后必须走 `start` 或 `scale N`。

全新构建单次实测（同机、同镜像、空 RIG_HOME）：默认完整插件 858 秒（14m18s，
cargo 报 14m13s），target 3.6G；最小配置 753 秒（12m33s，cargo 报 12m29s），
target 3.1G。约省时 12%、target 小 14%。大头是共用依赖，完整编译仍要十几分钟；
切换后旧 target 里的 TUI 编译产物会留在卷里，不会自动删除。
