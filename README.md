# rustlin

**rustlin** 是 [rig](https://github.com/0xPlaygrounds/rig) 的修改版（fork），基于 rig `v0.48.0-rc.5`（上游 commit `55796a7`）。
它沿用上游的 crate 名与命令名 `rig`，在原有 Rust AI agent 框架和 terminal coding agent 之上，
增加了 Docker 运行环境、一键重建脚本，以及 qwen4（SGLang）OpenAI 兼容端点配置。

## 相对上游的修改

| 文件 | 改动 |
| --- | --- |
| `Dockerfile`、`.dockerignore` | 新增环境镜像 `rig-env:1.97.1`：`FROM rust:1.97.1-slim`，内置 rsproxy cargo 镜像配置；`ENV RUSTUP_TOOLCHAIN=1.97.1-x86_64-unknown-linux-gnu`、`RIG_HOME=/righome`、`RIG_SOURCE=/rig`。 |
| `rig-run.sh` | 新增 `docker run` 封装：把源码 bind mount 到 `/rig`，挂 `rigtarget` / `rigregistry` / `righome` 三个 docker 卷，设置 `OPENAI_API_KEY`、`OPENAI_BASE_URL`，默认 `-m openai/RadixArk/Qwen4-35B-A3B-NVFP4`。 |
| `rig-rebuild.sh` | 新增一键重建脚本：`docker build` → `cargo build -p rig` → `rig build` → `rig-run.sh "$@"`。 |
| `crates/rig-core/src/catalog/models.json` | `openai` 供应商下新增模型条目 `RadixArk/Qwen4-35B-A3B-NVFP4`（Qwen4 35B A3B NVFP4，SGLang；context 1048576、output 65536、支持 tool_call）。 |
| `README-DOCKER.md` | 新增 Docker 运行/重建的详细中文说明。 |
| `README.md` | 本文件：rustlin 说明 + 上游 rig README。 |
| `crates/rustlin-gateway`、`rustlin-gateway.sh`、`compose.yaml`、`.env.example` | 新增多用户 Axum HTTP/SSE 网关（`POST /api/users`、`/api/auth/refresh`、`/api/auth/logout`、`/api/me`、`/api/chat`、`/api/chat/stream`、`/healthz`）：Redis 短期 access + PostgreSQL 长期 refresh、Bearer 鉴权、每用户 RIGHOME / workspace / Linux UID 隔离。默认 2 个无状态 gateway 副本，由内置 `rustlin-proxy` TCP 负载均衡分发；Redis lease 做跨副本每用户互斥，共享卷 `rustlin-users` 保存用户目录，`scale N` 可扩缩副本。 |
| `settings.minimal.toml` | 新增最小 agent 配置：保留工具、skills 等核心能力，关闭 TUI 等附加功能，编译时不再引入 `rig-tui` / `rig-plugins`。 |

## 快速开始（Docker）

仓库在服务器上（源码 `/home/zero/rig`）：

```bash
# 改完源码后：一键重建并运行
~/rig-rebuild.sh -p "你的任务"          # 单次问答（headless）
~/rig-rebuild.sh -p --json "你的任务"    # JSON lines
~/rig-rebuild.sh                        # 交互式会话

# 直接运行（不会显式重建；launcher 会自己 Build the agent if needed）
~/rig-docker.sh -p "你的任务"
```

家目录里的 `~/rig-rebuild.sh`、`~/rig-docker.sh` 是指向本仓库 `rig-rebuild.sh` / `rig-run.sh` 的符号链接。
两个脚本都用 `readlink -f "$0"` 定位仓库目录，所以从任意目录执行都可以。

构建环境镜像：

```bash
cd /home/zero/rig
docker build -t rig-env:1.97.1 .
```

### 默认端点 / 模型

| 项 | 值 |
| --- | --- |
| 模型 | `openai/RadixArk/Qwen4-35B-A3B-NVFP4` |
| Endpoint | `http://47.120.70.16:6024/v1`（SGLang，OpenAI-compatible） |
| API Key | `sk-local-qwen4-placeholder` |
| 工具链 | Rust 1.97.1（`rust:1.97.1-slim`） |

可用环境变量覆盖：`RIG_MODEL`、`RIG_BASE_URL`、`RIG_API_KEY`、`RIG_IMAGE`。
命令行自己带 `-m` / `--model` 时，`rig-run.sh` 不会再添默认模型。

### 改源码后的流程

1. 直接改 `/home/zero/rig` 下的源码（bind mount 进容器 `/rig`，实时生效）。
2. `~/rig-rebuild.sh [rig 参数]`：`docker build`（有缓存）→ `cargo build -p rig`（launcher）→ `rig build`（agent）→ 运行。
3. 只改 agent 侧代码（`rig-harness`、`rig-basics`、`rig-tui`、plugins …）时可以不显式重建 launcher，
   `rig-run.sh` 启动时 launcher 自己也会 “Build the agent if needed” 增量编译。

## Docker 卷

| docker 卷 | 容器内 | 内容 |
| --- | --- | --- |
| `rigtarget` | `/rig/target` | cargo target：launcher 编译产物 |
| `rigregistry` | `/usr/local/cargo/registry` | cargo registry 缓存（rsproxy） |
| `righome` | `/righome`（`RIG_HOME`） | agent 构建缓存/暂存、`sessions/`、`build.log` |
| `rustlin-users` | 网关副本的 `/righome/users` | 多用户网关的全部用户目录（共享卷，遮住 `righome` 卷里的同名目录） |

> 卷里是编译缓存和 agent/会话数据，不要用 `docker volume rm` / `docker system prune --volumes` 清理。

更多细节（手工进容器、构建日志、退出码）见 [README-DOCKER.md](README-DOCKER.md)。


## Axum 网关（rustlin-gateway）

`crates/rustlin-gateway` 是给前端用的多用户 Axum HTTP/SSE 网关。Docker Compose 栈默认有 2 个无状态 `rustlin-gateway` 副本、1 个 `rustlin-proxy`（唯一发布宿主机 8787 的 TCP 入口）、`rustlin-postgres`（PostgreSQL 17）和 `rustlin-redis`（Redis 7.4）。PostgreSQL、Redis 只在私有网络内、各有独立卷；用户目录在挂给所有副本的共享卷 `rustlin-users`。第一次启动先复制 `.env.example` 为 `.env`，把 `POSTGRES_PASSWORD`、`REDIS_PASSWORD` 改成随机值并 `chmod 600 .env`，再运行 `~/rustlin-gateway.sh start`（增量构建 gateway+proxy → `compose up --wait` → 重启副本和 proxy → 等全部 healthy）。默认 `RUSTLIN_GATEWAY_REPLICAS=2`，可用 `~/rustlin-gateway.sh scale N` 扩缩。`.env` 不入 git，密码不要贴日志。

- `POST /api/users`：公开分配 `user_id`、Linux UID 和一对 token。`access_token`（`rla_…`）默认 30 分钟，Redis 只存它的 SHA-256 key 加 TTL；`refresh_token`（`rlr_…`）默认 30 天，PostgreSQL 只存它的 SHA-256。响应带 `expires_in`、`access_token_expires_at`、`refresh_expires_in`、`refresh_token_expires_at`；之后请求带 `Authorization: Bearer <access_token>`。
- `POST /api/auth/refresh`：body `{"refresh_token":"rlr_…"}`，发一对新 token，旧 refresh 立即失效。重放已用 refresh 会撤销整个 token family（并立即封掉其所有 access）。客户端并发的 401 刷新请合并成一次；普通换票后旧 access 仍可用到自己的 TTL。
- `POST /api/auth/logout`：凭 refresh 注销该 family，立即撤销 refresh 和 access；幂等。
- `GET /api/me`：返回当前用户身份。
- `POST /api/chat`：请求 `{"text":"…","session":"可选"}`，完成后返回 JSON（`ok`、`user_id`、`text`、`session`、`usage`、`first_token_ms`）。
- `POST /api/chat/stream`：同一个请求体；SSE 依次发 `start`、`text`（`{"delta":"…"}`）、`done`，失败时发 `error`；`start` / `done` 里有 `user_id`。模型调用工具前后产生的文字会实时发出，网关不自己造占位语。
- `GET /healthz`：同时检查 PostgreSQL 和 Redis，均正常才 200；任一存储不可用返回 **503 `auth_unavailable`**（不是 401，客户端不应因此登出）。所有响应带 CORS 头，`OPTIONS` 预检返回 204。

续接会话时，把上一次响应的 `session`（数字和短横线）填回请求即可；会话按用户隔离，不同用户恰好使用同一个 id 也只见自己的会话。省略 `session` 会新建会话并返回新 id。

账户、UID 和 refresh 会话在 PostgreSQL（`users` / `refresh_sessions`，启动时自动建表）；短期 access 在 Redis。用户凭据只在创建/刷新时返回一次，服务器不存明文；旧的 `/righome/users/.accounts` 文件账户版已移除，本版不自动迁移旧账户（实际升级时无旧账户）。每个用户的正本在 `/righome/users/<user_id>/`（`righome/`、`workspace/`，各自 UID 所有、0700）。网关以 root 创建目录并 chown，随后把每个 agent 子进程降权到该用户自己的 UID/GID（清除附加组）；工具（read/edit/write/shell）也在这个 UID 下运行。用户之间不能互读会话或工作区。网关直接调用 `/righome/bin/good`，不再走会重新 cargo 构建的 `/rig/target/debug/rig` 启动器。

并发：`RUSTLIN_MAX_CONCURRENCY`（默认 8）是每个 gateway 进程的 agent 上限（集群合计为 N 副本 × 8）；`RUSTLIN_MAX_PER_USER`（默认 1）是每用户跨所有副本的并发轮数上限，由 Redis lease（KEY `rustlin:user-slot:*`，TTL 60s、每 15s 续租）强制。跨副本锁让同一用户跨副本仍串行、不同用户可并行；所有槽占用时轮询等待，超过轮次时限返回 `429 user_busy`。遇到扩容/副本故障不丢会话：状态在共享 PostgreSQL、Redis、`rustlin-users` 卷。每轮默认最多 `RUSTLIN_TURN_TIMEOUT_SECONDS=1800` 秒（含工具）；超时 JSON 返回 `504 turn_timeout`，SSE 发 `error` 且不发 `done`，并先让 rig 清理工具进程。agent 子进程的环境只透传白名单，拿不到 `DATABASE_URL`、`REDIS_URL` 等网关凭据。同一 token family 的 refresh/logout 在 PostgreSQL 串行化，access 校验以数据库是否仍有活跃 refresh 行为真源；过期超过 7 天的 refresh 行由后台清理（间隔 `RUSTLIN_REFRESH_CLEANUP_INTERVAL_SECONDS=3600`）。`/healthz` 和 `/api/me` 带 `instance` 便于验证负载均衡是否命中不同副本。`~/rustlin-gateway.sh` 管理栈（`start` / `build` / `scale N` / `stop` / `restart` / `status` / `logs` / `down`）。`.env`、接口、存储、故障恢复、隔离边界、扩容方案与多机条件详见 `crates/rustlin-gateway/README.md`。

> 注册接口目前开放、没有邮箱验证、管理员审批、注册限流或找回入口；没有管理员批量吊销/删除账户的 HTTP 接口。持有 refresh 可 logout 撤销整个 family。HTTP 还没有 TLS；上公网前需要 HTTPS 终止和防火墙。不要把 8787 直接明文暴露。

部署验收（2027-01-01）：14 个单元测试 + 314 项单实例黑盒检查通过（含超时清理、环境白名单、并发 refresh/logout 与过期清理），DSH 子代理独立复验最终有效 **345/345 通过**。本轮增加副本版 **105 项扩容黑盒检查全部通过**：`scale 2→3→2`、经 proxy 命中 2/3 个 `instance`、跨副本共享用户目录和续聊/SSE、Redis 每用户 lease 串行/不同用户并行、stale lease 等待、停一个 gateway 的故障恢复及清空测试数据；DSH 子代理从干净基线独立复验扩容版 **160 项通过 / 0 失败**（154 项脚本断言 + 6 项初始基线检查）。真正跨机仍须共享 PostgreSQL/Redis 与支持 UID 权限的文件卷，默认 Compose 只验证同机多副本，跨机不在本次自动验收范围内。

### 最小 agent 配置（settings.minimal.toml）

`settings.minimal.toml` 是给网关使用的精简配置。安装到 RIG_HOME 后生效：

```bash
docker run --rm -v righome:/righome -v /home/zero/rig:/rig:ro rig-env:1.97.1 \
  cp /rig/settings.minimal.toml /righome/settings.toml
```

- **保留**：`read` / `edit` / `write` / `shell` 工具，以及 `skills`、`agents_md`、模型、登录、会话、压缩、用量、打印。
- **关闭**：终端界面整条 `rig-tui` 分支、`rig-plugins` 分支（含 traffic 记录）；`rig-basics` 里的 activity、attach / remote hosts、reload / update、`/plugins`、`/help` 命令和 welcome。
- 生成工程 `/righome/project/Cargo.toml` 只依赖 `rig-harness` 和 `rig-basics`（不带 `tui` feature），不再引入 `rig-tui`、`rig-plugins`，因此那些代码和它们的依赖不参与编译。`rig-basics` 中的其他插件代码仍在同一 crate 内，只是在配置里关闭。
- 配套的 `.env.example` / `compose.yaml` 给网关默认 `RUSTLIN_RIG_TOOLS=read,edit,write,shell`；如要无工具，在 `.env` 里显式设 `RUSTLIN_RIG_TOOLS=` 后运行 `~/rustlin-gateway.sh start` 让容器读到新环境。

配置可用 `RIG_HOME=/righome ... rig plugin check --build` 验证。多用户网关直接执行已经构建好的 `/righome/bin/good`，**不会**在请求时重新 cargo；模板变了仍要先用 launcher 重建 agent（`~/rig-run.sh` / `~/rig-rebuild.sh`），或在网关容器里运行 `/rig/target/debug/rig build` 预编译。删除 `/righome/settings.toml` 即可恢复默认的完整插件集，之后同样需要重建 agent。

**实测**（同一台 aibox、同一 `rig-env:1.97.1`，空 `RIG_HOME` 全新构建，各测一次）：默认完整插件 858 秒（14m18s，cargo 报 14m13s），`/righome/target` 3.6G；最小配置 753 秒（12m33s，cargo 报 12m29s），target 3.1G。即时间约 -12%、target 约 -14%。编译大头是两者共用的依赖；`rig-tui` / `rig-plugins` 确实不再编译，但单次测速受机器负载影响，省时没有去掉的依赖占比那么显眼。

---

## 上游 rig README

> 以下为上游 rig 的 README 原文（[0xPlaygrounds/rig](https://github.com/0xPlaygrounds/rig)，MIT License）。

<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark) and (prefers-reduced-motion: reduce)" srcset="img/pixel-logo/blade-zoom-dark-still.webp">
  <source media="(prefers-color-scheme: light) and (prefers-reduced-motion: reduce)" srcset="img/pixel-logo/blade-zoom-light-still.webp">
  <source media="(prefers-color-scheme: dark)" srcset="img/pixel-logo/blade-zoom-dark.webp">
  <source media="(prefers-color-scheme: light)" srcset="img/pixel-logo/blade-zoom-light.webp">
  <img src="img/pixel-logo/blade-zoom-dark.webp" width="288" height="120" alt="Rig logo">
</picture>
</p>

<p align="center">
  Rig is a harness: a Rust library for writing AI agents, and a coding agent built on top of it.
</p>

<p align="center">
  <a href="https://crates.io/crates/rig"><img src="https://img.shields.io/crates/v/rig.svg" alt="crates.io"></a>
  <a href="https://crates.io/crates/rig"><img src="https://img.shields.io/crates/d/rig-core.svg?label=downloads" alt="rig-core downloads"></a>
  <a href="https://docs.rs/rig"><img src="https://img.shields.io/docsrs/rig" alt="docs.rs"></a>
  <a href="https://discord.gg/playgrounds"><img src="https://img.shields.io/discord/511303648119226382?label=Discord" alt="Discord"></a>
  <a href="https://ryzome.ai"><img src="img/ryzome-badge.svg" alt="Ryzome"></a>
</p>

<p align="center">
  <a href="https://rig.rs/docs">Guides</a> ·
  <a href="https://docs.rs/rig">API reference</a> ·
  <a href="https://github.com/0xPlaygrounds/rig/blob/main/examples/README.md">Examples</a> ·
  <a href="https://github.com/0xPlaygrounds/rig/blob/main/docs/agent.md">Agent guide</a> ·
  <a href="https://github.com/0xPlaygrounds/rig/blob/main/crates/rig-harness/PLUGINS.md">Plugin guide</a>
</p>

## The coding agent

A terminal coding agent you can take apart. Its tools, commands, sessions,
sign-in and terminal view are each a Bevy plugin, so any of them can be
turned off, replaced or added to. Change one, and `/reload` rebuilds the
agent around you while the session carries on.

```bash
cargo install rig
rig
```

It runs on Linux and macOS with Rust 1.97.1 or newer.

- `/plugins` lists the plugins and turns each one on or off.
- `/help` lists every command.
- `rig -p "fix the failing test"` answers one prompt and exits. Add `--json`
  to get the run as JSON lines.
- `rig --json` stays running for a script or another agent to drive: one
  request per line on stdin, one event per line on stdout, until stdin
  closes. `rig help-agents` prints the whole protocol.

The [agent guide](https://github.com/0xPlaygrounds/rig/blob/main/docs/agent.md) covers the rest, and the
[plugin guide](https://github.com/0xPlaygrounds/rig/blob/main/crates/rig-harness/PLUGINS.md) shows how to write a plugin.

Already paying for another coding agent? The optional
[`rig-bridge`](https://github.com/0xPlaygrounds/rig/blob/main/plugins/rig-bridge/README.md) plugin uses Claude Code, Codex, Grok
Build, Antigravity, Muse or Copilot CLI as a model provider, with that
program's own sign-in and no API key. Rig keeps the conversation and tools.

```bash
rig plugin enable rig_bridge::BridgePlugin
rig --model claude-code/claude-opus-5-5
```

## The library

One interface over more than 20 model providers. Give an agent a plain Rust
function as a tool, and switch providers by changing the model line.

```bash
cargo add rig
cargo add tokio --features macros,rt-multi-thread
```

```rust
use rig::prelude::*;
use rig::providers::openai::{self, OpenAI};
use rig::tool::ToolExecutionError;

/// Add two numbers.
#[rig::rig_tool]
fn add(x: i64, y: i64) -> Result<i64, ToolExecutionError> {
    Ok(x + y)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Reads OPENAI_API_KEY.
    let model = OpenAI::from_env()?.completion(openai::GPT_6_2_SOL);
    let agent = AgentBuilder::new(model)
        .preamble("Use your tools to answer.")
        .tool(Add)
        .build();

    // One model call to pick the tool, one to use its result.
    let response = agent.prompt("What is 1234 + 4321?").max_turns(2).await?;
    println!("{}", response.output());
    Ok(())
}
```

For Claude, import `rig::providers::anthropic::{self, Anthropic}` and the
model line becomes
`Anthropic::from_env()?.completion(anthropic::CLAUDE_SONNET_5_5)`. The agent
and the tool stay as they are.

- A dozen vector stores behind one interface.
- Agents with tools, streaming and typed hooks.
- Completion, embedding, transcription, audio and image models.
- OpenTelemetry GenAI conventions.
- `rig-core` and `rig-agent` build for browser WASM.

Integrations such as vector stores, local models and saved conversations are
Cargo features, for example `cargo add rig --features memory,fastembed`.
[docs.rs lists every feature](https://docs.rs/crate/rig/latest/features).

## Community

Ask questions on [Discord](https://discord.gg/playgrounds).
[CONTRIBUTING.md](https://github.com/0xPlaygrounds/rig/blob/main/CONTRIBUTING.md) says how to contribute, and
[awesome-rig](https://github.com/0xPlaygrounds/awesome-rig) lists projects
built on Rig.

Rig is pre-1.0, so releases break APIs. The [changelog](https://github.com/0xPlaygrounds/rig/blob/main/CHANGELOG.md) and
[migration notes](https://github.com/0xPlaygrounds/rig/blob/main/MIGRATING.md) say what changed. Rig is MIT licensed.

<p align="center">
<a href="https://playgrounds.network/"><img src="img/built-by-playgrounds.svg" alt="Built by Playgrounds" width="30%"></a>
</p>
