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
| `rustlin-cluster.sh` | **当前生产**的多主机 Compose 控制器：通过 SSH 在每台主机分别起 infra/gateway/edge 项目，支持 `check`、`up`、`status`、`scale N`、`add-node`、`stop`、`down`、`bootstrap-nfs` |
| `compose.cluster.yaml` | 集群角色定义：`infra`（PostgreSQL + Redis）、`gateway`（每节点副本 + `rustlin-node-proxy`）、`edge`（公网 L4 proxy）；由 `rustlin-cluster.sh` 以独立项目名和 `.cluster/runtime.env` 调用 |
| `cluster.env.example` / `cluster.nodes.example` | 集群放置、私网地址、端口、NFS、SSH 和每节点副本数模板；实际 `cluster.env` / `cluster.nodes` 不进 git |
| `rustlin-gateway.sh` | **旧同机版**的 Compose 构建 / 启停 / 扩缩容脚本（含 `scale N`）；保留，当前集群不要用 |
| `compose.yaml` | **旧同机版**：一个 Docker network 里的 gateway 副本、proxy、PostgreSQL、Redis 和独立卷 `rustlin-users`；当前集群用 `compose.cluster.yaml` |
| `.env.example` | `.env` 模板：数据库/Redis 密码、模型端点、并发、TTL 等；`.env` 不进 git；集群另读 `cluster.env` |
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

## 多主机 Docker Compose 集群（当前生产）

现在 `/home/zero/rig` 使用 `rustlin-cluster.sh` + `compose.cluster.yaml` 管理跨主机的 Docker
Compose 部署，不需要 Kubernetes。控制机通过 SSH 在每台主机上调用该主机自己的 Docker daemon
和 Compose plugin，按角色建立相互独立的 Compose 项目：存储、网关节点和公网入口可以全在一台
机器，也可以分到多台机器。**加机器就是往 `cluster.nodes` 加一个 gateway 主机；加每个节点的
副本数就是 `scale N`。** 旧的同机 `compose.yaml` 与 `~/rustlin-gateway.sh` 保留作单机版，
当前 aibox 已切换到集群栈，不要再启动旧栈（会抢占 8787 端口）。

### 拓扑、端口和共享状态

| 角色 / Compose 项目 | 所在主机 | 服务和入口 | 数据与共享方式 |
| --- | --- | --- | --- |
| `rustlin-infra` | `RUSTLIN_CLUSTER_INFRA_HOST`（当前为 `local`） | `rustlin-postgres` 绑定宿主私网 `RUSTLIN_CLUSTER_INFRA_BIND:5432`，`rustlin-redis` 绑定 `…:6379`；不发布到公网 | 卷 `rustlin-postgres-data`、`rustlin-redis-data`；以及 infra 主机上的 NFS 导出 `/srv/rustlin/righome` |
| `rustlin-node-1`、`rustlin-node-2`、… | 每行 `cluster.nodes` 对应一台 gateway 主机 | 每台默认 2 个无状态 `rustlin-gateway` 副本；该节点自己的 `rustlin-node-proxy` 监听 `<节点地址>:8788`，转发本机 `rustlin-gateway:8787` | 通过 NFS 把 infra 的 `/srv/rustlin/righome` 挂成共享卷 `rustlin-node-righome` → `/righome`（含 `users/`、模板、skills、`bin/good`、会话）；各主机自己的 `rigtarget`/`rigregistry` 只做编译缓存 |
| `rustlin-edge` | `RUSTLIN_CLUSTER_EDGE_HOST`（当前为 `local`） | `rustlin-proxy` 公网入口 `RUSTLIN_CLUSTER_EDGE_BIND:8787`，例如 `0.0.0.0:8787` | 无状态，只读源码和 `rigtarget` 来运行编译好的 proxy；不存用户状态 |

流量路径：客户端 → edge `:8787` → 各节点的 `节点地址:8788` → 本机 gateway 副本
`rustlin-gateway:8787`。`rustlin-proxy` 是每个入站 TCP 连接一次选择的 L4 轮转器：edge 把流量
分给所有节点，本机 node-proxy 再分给本机副本，所以轮转粒度是每个客户端连接，不是每个 HTTP
请求。它在连接失败时会尝试下一个地址，但**没有 HTTP 级重试、主动健康摘除或跨节点会话粘性**；
已建立连接固定在一个上游直到断开。升级/扩副本时连接会断，客户端重连后继续工作的依据是共享
PostgreSQL/Redis/NFS，而不是旧 TCP 连接。`/healthz`、`/api/me` 中的 `instance` 是 gateway 容器
的 HOSTNAME，可用来确认流量分布在几个副本上。

只应公开 edge 的 8787（以及以后放在它前面的 HTTPS 入口）。node 的 8788、PostgreSQL 5432、
Redis 6379、NFS 的 111/2049/mountd 都只给私网/安全组内互通。gateway 通过私网地址访问共享
PostgreSQL/Redis，`DATABASE_URL`/`REDIS_URL` 没有 TLS，Redis/Postgres 也没有发布到公网——这是
当前可信私网部署的前提。gateway 的 agent 子进程已做环境白名单清洗，不会继承这些密码。

### 配置文件和主机准备

仍是 `.env` 保存密钥、模型和网关参数；另加三个文件（`/cluster.env`、`/cluster.nodes`、
`/.cluster/` 已被 `.gitignore` 忽略）：

| 文件 | 作用 |
| --- | --- |
| `.env`（从 `.env.example` 复制） | `POSTGRES_PASSWORD`、`REDIS_PASSWORD`、模型端点、TTL/并发/超时等；权限 600，不入 git |
| `cluster.env`（从 `cluster.env.example` 复制） | `RUSTLIN_CLUSTER_PREFIX`/`_DATA_PREFIX`（默认都 `rustlin`）、infra/edge 主机（`local` 或 SSH 目标）、`INFRA_ADDRESS/BIND`、PG/Redis 端口、NFS 地址/导出路径/版本、每节点端口 8788、edge bind/port、`RUSTLIN_GATEWAY_REPLICAS`、可选 SSH 端口/密钥、仓库路径和状态目录 |
| `cluster.nodes`（从 `cluster.nodes.example` 复制） | 每行 `<ssh-target\|local> <私网地址>`；当前只有 `local 192.168.10.36`。地址用于 edge 访问该节点的 8788，并自动加入 NFS 允许列表 |
| `.cluster/runtime.env` | 控制器从 `.env`、`cluster.env` 生成，权限 600，含拼好的密码连接串；不要手改或提交 |

每台 gateway/edge 主机必须：有 Linux Docker 和 `docker compose`，仓库在同一个绝对路径
（默认 `/home/zero/rig`，即 `RUSTLIN_CLUSTER_REPO_DIR`），有 `rig-env:1.97.1` 镜像，并能由
`rustlin-gateway.sh build` 用该镜像在挂载的源码上 cargo 构建；每个 gateway 主机都能非交互 SSH
（BatchMode，公钥授权）。`RUSTLIN_CLUSTER_INFRA_HOST`/`_EDGE_HOST` 不是 `local` 时也用 SSH；
当前默认都在控制器本机。SSH 到带 docker 权限的账号等价于远端 root，请保护密钥和
`authorized_keys`。脚本会为每个节点写本机 `.cluster/runtime.env` 并校验 Compose 插值。
**脚本不会同步源码**：每台主机需各自检出/复制同一版本到 `RUSTLIN_CLUSTER_REPO_DIR`；改完代码
先分发到所有 gateway/edge 主机的该路径，再 `up`。`cluster.env` 和各主机的 `.cluster/runtime.env`
由控制器写；远端主机也要能读到同一 `cluster.env` 的配置值（已写入 runtime.env）。

infra 主机要先装 NFS 服务端和 `rsync`（当前 aibox 用 `sudo apt-get install -y nfs-kernel-server
nfs-common rsync`），每个 gateway 主机要有 NFSv4 客户端（Ubuntu 通常 `nfs-common`；内核
`nfs`/`nfsv4` 模块），且 111/2049/mountd 只对 gateway 地址开放。NFS 导出项由脚本管理：
`rw,sync,no_subtree_check,no_root_squash`，只允许 `cluster.nodes` 中的地址和可选的
`RUSTLIN_CLUSTER_NFS_ALLOW`。`no_root_squash` 是为了让各 gateway 容器以分配的数值 UID
读写；不要把 NFS 暴露给不受信网络。

### 首次部署 / 从旧同机栈迁移

以下命令都在 `/home/zero/rig` 执行：

1. 复制并编辑配置：`cp .env.example .env`（已有 `.env` 就保留真实密钥）、
   `cp cluster.env.example cluster.env`、`cp cluster.nodes.example cluster.nodes`，改主机、
   私网地址等，然后 `chmod 600 .env`。全新安装需重新生成两个 64 位十六进制随机密码。
2. 若旧同机栈还在运行，先 `~/rustlin-gateway.sh down` 释放 8787 并删除旧容器网络（保留卷）。
3. 在 infra 主机首次做 NFS 导出/种子（本次从旧的 `righome` 卷迁入）：
   `sudo RUSTLIN_CLUSTER_NFS_SEED_FROM=/var/lib/docker/volumes/righome/_data ./rustlin-cluster.sh bootstrap-nfs`。
   它只在 `/srv/rustlin/righome` 为空时 `rsync -a --numeric-ids` 拷贝，并检查 `bin/good`；
   重复执行只会更新 `/etc/exports` 的 `rustlin-cluster` 管理块（原文件备份
   `/etc/exports.rustlin-cluster.orig`），不会覆盖已有数据。**旧的同机扩容栈把用户目录放在
   `rustlin-users` 卷**；如果它不是空的，要在启动前把该卷完整复制到
   `/srv/rustlin/righome/users/`（保留数值 UID/GID、0700），bootstrap 不会替你合并。本次实测
   旧用户目录为空，所以没有数据要搬。旧卷先不要删除，确认后才清理。
4. 运行 `./rustlin-cluster.sh check`（检查配置、SSH、仓库和 Compose 插值），再运行
   `./rustlin-cluster.sh up`。`up` 会在每台 gateway host 增量构建 gateway+proxy，然后依次
   `up infra → up gateway → up edge`，等 PG/Redis healthy、每节点恰好 `REPLICAS` 个 gateway
   healthy 以及 edge healthy；首次或改代码后可能需要编译时间。
5. 用 `./rustlin-cluster.sh status` 查看所有主机的本集群容器；经入口反复请求 `/healthz` 看
   `instance` 是否覆盖所有副本。加新机：把仓库、镜像、Docker/Compose、NFS 客户端准备好并授权
   SSH，运行 `./rustlin-cluster.sh add-node zero@<新主机私网IP> <新主机私网IP>`，在 infra 主机
   **再跑一次 `sudo ./rustlin-cluster.sh bootstrap-nfs`** 批准新地址的 NFS 导出，最后
   `./rustlin-cluster.sh up` 让 edge 重新生成并包括新节点。

### 日常启停、扩缩容和故障语义

    ./rustlin-cluster.sh check
    ./rustlin-cluster.sh up                 # 全部角色；up gateway / up edge / up infra 可单独启动
    ./rustlin-cluster.sh status
    ./rustlin-cluster.sh scale 4            # 每台 gateway 主机 4 个副本，并持久化到 cluster.env
    ./rustlin-cluster.sh add-node zero@10.0.0.40 10.0.0.40
    ./rustlin-cluster.sh stop               # 停本集群容器但保留它们
    ./rustlin-cluster.sh down               # 删本集群容器和网络，不删卷
    ./rustlin-cluster.sh bootstrap-nfs      # 仅 infra 主机、sudo；增删节点后更新导出
    ./rustlin-cluster.sh help

`scale N`（1–64）改 `cluster.env` 的 `RUSTLIN_GATEWAY_REPLICAS`，然后 **每台** gateway 主机都
变成 N 个副本；总副本数 = 主机数 × N，总并发上限还要乘每个 gateway 进程的
`RUSTLIN_MAX_CONCURRENCY`（默认 8）。因此从 1 台加到 2 台（N=2）就是 2→4 副本；各 gateway
无状态，会话和用户目录在共享存储。单机的 `rustlin-gateway.sh scale` 是旧同机版工具，不要对
当前集群使用。

一轮里的每用户互斥仍由共享 Redis 的 `rustlin:user-slot:{user_id}:{index}` lease 强制（TTL
60 秒、15 秒续租、结束 CAS 释放）；它跨主机/副本生效，不依赖 TCP 粘性。某个 gateway 或
node-proxy 挂掉时，新的 TCP 连接由 edge/本机 proxy 尝试可用地址；已运行的 SSE/聊天连接会断，
**不会自动重放**那一轮。gateway 容器有 `restart: unless-stopped`，所以进程崩溃后 Docker 会
拉起它；`rustlin-cluster.sh` 本身不自动修复被暂停/消失的主机。**当前仍是单点**：infra 主机
承载唯一的 PostgreSQL、Redis 和 NFS 导出，它挂了整个集群不可用；本方案没有做数据库/NFS
高可用，也没有备用控制器。规模更大时应把 PG/Redis 换托管高可用服务、NFS 换具备同样数值
UID/GID、chown、锁和原子替换语义的共享存储（或按用户分片并固定路由），并放真正的 L4/HTTPS
负载均衡。当前 proxy 没有 TLS，上公网仍须在前面放 HTTPS 终止。

### 验收记录与本轮边界（2027-01-01）

- 单 gateway 主机（2 副本）通过 **87 项**黑盒检查：经 edge 分配、NFS 共享用户目录与 0700/UID
  属主、同 session 在副本 A/B 续聊、SSE、Redis 跨副本租约串行/不同用户并行、refresh 轮换和
  重放整族撤销、`scale 2→3→2`、停一个副本/节点 proxy 后继续服务与恢复；最后清理测试账户。
- 临时双**逻辑**主机（同 aibox 上 `192.168.10.37/32` 地址别名 + 回环 SSH 第二节点，共 4 副本）
  通过 **61 项**黑盒检查：每节点 2 副本、edge 将连接分到所有 4 个 instance、每个 node-proxy
  仅分发本机副本；跨节点同用户会话依次在 node1/node2 接续并看到同一文件；跨节点 lease 互斥
  且其它用户并行；refresh 在 node2 换新后 node1 重放旧 refresh 撤销整族；`scale 3→2` 得
  6→4 副本；分别停一个远端 gateway、停 node2 proxy 时 edge 仍成功且恢复后四副本回来。测试
  后恢复成当前 1 个 gateway 主机 × 2 副本、edge 2 instance，测试用户/Redis/目录已清空，临时
  别名、SSH 临时密钥/授权行、第二节点配置和容器全部删除。
- **限制要说清楚**：第二个节点是同一台 aibox 上的逻辑主机，不是独立物理机/虚拟机。它验证了
  SSH/远端 Compose 管理、两套节点项目、跨网络地址路由及同机 NFS 客户端挂载，不等同于真实
  多机网络、真实磁盘故障、跨内核 NFS/UID 映射或断电测试。多机部署达到可用前应找一台真实
  第二主机跑一次同样的检查；当前没有验收实际物理多机，也不宣称 PG/Redis/NFS 高可用。
- 独立的 DSH 子代理从干净基线对当前部署再次验收：**165 项通过 / 0 失败**（基线 24、用户 27、
  NFS 权限 16、跨用户隔离 6、副本 6、聊天 7、SSE 6、跨副本互斥 10、token 19、扩缩容 19、
  故障恢复 7、清理 7、终态 11）。覆盖 3 个临时用户的创建/交叉读隔离/撤销与清理、`scale 3→2`
  （每节点 2↔3 副本）、停启一个 gateway、PG/Redis/NFS 空终态；并发 refresh 竞态、真正等待
  TTL 到期和进程崩溃中的请求恢复不在这次 DSH 验收范围。首轮脚本自身参数/清理缺陷修正后做了
  完整重跑；这同样只是单次部署的行为验收，不冒充真实独立第二主机或断电测试。
- 在这之前同机扩容版通过 105 项检查、DSH 独立复验 **160/0**；单实例版最终 DSH **345/345**。
  旧 `compose.yaml`（PG/Redis/gateway 副本/proxy 同一 Docker network，`rustlin-users` 共享卷）
  和 `~/rustlin-gateway.sh` 仍是可用的单机路径，保留于仓库；本集群使用 `compose.cluster.yaml`
  与 `rustlin-cluster.sh`。

## 最小配置（编译时跳过 TUI 等）

仓库根目录的 `settings.minimal.toml` 放到 RIG_HOME。当前集群的 RIG_HOME 是 infra 主机上
NFS 导出的 `/srv/rustlin/righome`（各 gateway 容器内的 `/righome`），所以在 infra 主机执行：

    install -m 0644 /home/zero/rig/settings.minimal.toml /srv/rustlin/righome/settings.toml

旧同机 `compose.yaml` 路径里它对应的是 `righome` 卷的 `/righome/settings.toml`，可从
`/var/lib/docker/volumes/righome/_data/settings.toml` 直接编辑。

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

设置或修改共享的 `/srv/rustlin/righome/settings.toml` 后，下一次走 launcher 的
`~/rig-run.sh` / `~/rig-rebuild.sh` 会重新生成工程并增量构建；也可以在第一台 gateway 节点
执行 `docker exec rustlin-node-1-rustlin-gateway-1 /rig/target/debug/rig build` 预编译，构建
成功的 `good` 会落到共享 NFS 的 `/righome/bin/`，因此所有节点读同一份。已经运行的
`rustlin-gateway` **不会**因为模板文件变了就自己重新 cargo；新请求直接运行的是上一次构建好
的 `/righome/bin/good`。旧单机版对应的容器名是 `rustlin-rustlin-gateway-1`，卷是 `righome`。
`rustlin-gateway` 默认给 agent 加 `--tools=read,edit,write,shell`，并使用最小配置；多用户版
直接调用已编译的 `/righome/bin/good`，每用户跨所有副本最多 1 轮、每个 gateway 副本最多 8 轮
（默认值，可用 `RUSTLIN_MAX_PER_USER` / `RUSTLIN_MAX_CONCURRENCY` 覆盖）。

新用户由 `POST /api/users` 建立，目录在共享 NFS 的
`/righome/users/<user_id>/`（infra 上 `/srv/rustlin/righome/users/`），网关将其 agent 子进程降到分配的 Linux UID 再执行，因此每个用户
只能看到自己的 `righome/settings.toml`、skills、workspace 和会话。请保留
`/righome/settings.toml` 和 `/righome/skills/` 作为新用户模板；修改它们不会回填已有用户。

会话续接：把响应中的 `session` id 填回 `/api/chat` 或 `/api/chat/stream`。网关给直接运行的 `good` 设置 `RIG_SESSION` 环境变量（launcher 的 `-r` 不适用于 `good`）。会话 id 按用户隔离，同 id 在两个用户下是两份独立会话。

改完 gateway/proxy 代码（并同步到各主机）或 `.env` 后，用 `./rustlin-cluster.sh up` 增量编译
并由各主机 Compose 更新服务，脚本会重建副本、node-proxy 和 edge 并等 healthy；只改
`cluster.env` 也可用 `scale N`。`docker restart` 某个副本不会重读 `.env`；环境变量在创建
容器时确定，改 `.env` 后必须走集群脚本 `up`。旧同机版才用 `~/rustlin-gateway.sh start`。

全新构建单次实测（同机、同镜像、空 RIG_HOME）：默认完整插件 858 秒（14m18s，
cargo 报 14m13s），target 3.6G；最小配置 753 秒（12m33s，cargo 报 12m29s），
target 3.1G。约省时 12%、target 小 14%。大头是共用依赖，完整编译仍要十几分钟；
切换后旧 target 里的 TUI 编译产物会留在卷里，不会自动删除。
