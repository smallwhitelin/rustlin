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
| `rustlin-gateway.sh` | Axum 网关 `rustlin-gateway` 的构建 / 启停脚本 |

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

设置或修改 `/righome/settings.toml` 后，下次 rig 启动（含 `~/rig-run.sh`
或网关的新请求）会重新生成工程并增量构建；也可以先在运行中的网关容器
执行 `docker exec rustlin-gateway /rig/target/debug/rig build` 预编译。
`rustlin-gateway` 默认给 agent 加 `--tools=read,edit,write,shell`，并使用最小配置；多用户版直接调用已编译的 `/righome/bin/good`，每用户同时最多 1 轮、全网关同时最多 8 轮（默认值，可用 `RUSTLIN_MAX_PER_USER` / `RUSTLIN_MAX_CONCURRENCY` 覆盖）。

新用户由 `POST /api/users` 建立，目录在 `/righome/users/<user_id>/`，网关将其 agent 子进程降到分配的 Linux UID 再执行，因此每个用户只能看到自己的 `righome/settings.toml`、skills、workspace 和会话。请保留 `/righome/settings.toml` 和 `/righome/skills/` 作为新用户模板；修改它们不会回填已有用户。

会话续接：把响应中的 `session` id 填回 `/api/chat` 或 `/api/chat/stream`。网关给直接运行的 `good` 设置 `RIG_SESSION` 环境变量（launcher 的 `-r` 不适用于 `good`）。会话 id 按用户隔离，同 id 在两个用户下是两份独立会话。

改完网关代码用 `~/rustlin-gateway.sh start` 重建并应用（会重建容器并带上新环境变量，如 `RUSTLIN_RIG_BIN=/righome/bin/good`）。单纯 `docker restart` 不会改环境变量，可能仍指向旧启动器。

全新构建单次实测（同机、同镜像、空 RIG_HOME）：默认完整插件 858 秒（14m18s，
cargo 报 14m13s），target 3.6G；最小配置 753 秒（12m33s，cargo 报 12m29s），
target 3.1G。约省时 12%、target 小 14%。大头是共用依赖，完整编译仍要十几分钟；
切换后旧 target 里的 TUI 编译产物会留在卷里，不会自动删除。
