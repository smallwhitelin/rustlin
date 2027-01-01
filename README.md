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

> 卷里是编译缓存和 agent/会话数据，不要用 `docker volume rm` / `docker system prune --volumes` 清理。

更多细节（手工进容器、构建日志、退出码）见 [README-DOCKER.md](README-DOCKER.md)。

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
