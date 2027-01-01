# rustlin-gateway

`rustlin-gateway` 是 rustlin 的多用户 Axum HTTP/SSE 网关。前端用 `POST /api/users` 领取 `user_id`
和一次性返回的 bearer token，再用 token 把文本发给 agent；可以把整轮回答作为 JSON 取回，也可以用
SSE 边生成边接收。每个用户有独立的 `RIGHOME`、工作目录、Linux UID 和会话，agent 的 shell 工具
同样被限制在该 UID 下运行。

## 快速开始

```bash
# 1. 分配一个用户（token 只在这次响应里出现；服务器只保存 SHA-256 摘要）
curl -sS -X POST http://127.0.0.1:8787/api/users
# 201 {"ok":true,"user_id":"u-…","token":"rlu_…","uid":20001,"created_at":…}

# 2. 用 token 调用
curl -sS http://127.0.0.1:8787/api/me -H "Authorization: Bearer $TOKEN"

curl -sS -X POST http://127.0.0.1:8787/api/chat \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"text":"你好"}'
```

请把 token 当作密码保存，不要放进 URL 或日志。服务器不可恢复 token；遗失时只能新建用户。
如果还持有当前 token，可以调用 `POST /api/me/rotate-token` 换一个新 token，旧的立即失效。

## 接口

所有接口都监听 `0.0.0.0:8787`（可用 `RUSTLIN_GATEWAY_ADDR` 修改）。除 `GET /healthz` 和
`POST /api/users` 外，均须带 `Authorization: Bearer <token>`。

### `GET /healthz`

公开的存活检查：`{"ok": true}`。

### `POST /api/users`

公开注册接口，不需要请求体。成功返回 `201`：

```json
{"ok": true, "user_id": "u-…", "token": "rlu_…", "uid": 20001, "created_at": 1798800000}
```

`user_id` 是服务端生成的不可预测 ID。`uid` 从 `RUSTLIN_UID_BASE`（默认 20001）递增。
账户超过 `RUSTLIN_MAX_USERS` 时返回 `429 too_many_users`。

### `GET /api/me`

返回 token 对应的 `user_id`、`uid`、`created_at` 和 `max_per_user`。

### `POST /api/me/rotate-token`

用当前 `Authorization: Bearer <token>` 调用，不需要请求体。返回 `200`，格式与创建用户相同：
`{"ok": true, "user_id": "u-…", "token": "rlu_…", "uid": 20001, "created_at": …}`。
新 token 只在这里出现一次；旧 token 立即失效。账户文件和内存索引原子替换为新的 SHA-256 摘要。
账户目录、UID、workspace、会话都保持不变。

### `POST /api/chat`

请求体：

```json
{"text": "你好，介绍一下你自己", "session": "1798794263-19"}
```

`session` 可省略；省略时每条消息都会新开 rig 会话，并把新 id 放在响应的 `session` 字段里。
要继续同一会话，把上次返回的完整 `session` id 填回来即可。它必须是由本网关返回的
数字加短横线形式的 id，不存在的 id 会新建一个空会话。`text` 也可以写成 `message` 或 `prompt`。
会话按用户隔离：`session` 是每个用户名下独立的命名空间，不同用户恰好用了同一个 id 也
只会各自读写自己目录里的会话。网关把这个 id 通过 `RIG_SESSION` 环境变量交给直接运行的
agent，不经过 launcher，也不传 `-r`。
成功时返回：

```json
{"ok": true, "user_id": "u-…", "text": "你好！", "session": "…", "usage": {…}, "first_token_ms": 812}
```

`first_token_ms` 是从 rig 的 `turn_start` 事件到首个模型文本事件的毫秒数。

错误时返回 `{"ok": false, "error": {"code": "…", "message": "…"}}`：
`401 missing_token` / `invalid_token` 表示 token 没带或不对；请求校验错误使用 400；
模型不可用等运行失败使用 5xx。

### `POST /api/chat/stream`

请求体同 `/api/chat`，响应是 `text/event-stream`。事件按顺序为：

| event | data |
| --- | --- |
| `start` | `{"session": "…", "user_id": "u-…"}` |
| `text` | `{"delta": "新增的文本片段"}`（可出现多次） |
| `done` | `{"text": "完整回答", "session": "…", "user_id": "u-…", "usage": {…}, "first_token_ms": 812}` |
| `error` | `{"code": "…", "message": "…"}` |

发生错误时流以 `error` 结束。浏览器可以直接用 `fetch()` 读取响应体，也可以传 POST 体后用库解析
SSE（浏览器原生 `EventSource` 只支持 GET）。模型在调用工具前后输出的文字会作为 `text` 发出；
网关自己不生成“稍等一下”之类的占位语。

### CORS

所有响应都带 `Access-Control-Allow-Origin: *`，`OPTIONS` 预检直接返回 204，允许
`Authorization`、`Content-Type` 请求头。身份只来自显式 Authorization 头，没有 Cookie，所以
任意来源的通配符不会让浏览器自动带上别的用户的身份。公开到互联网前仍应加 HTTPS。

## 多用户隔离

- **身份**：token 是 32 字节随机数，账户文件中只存 SHA-256 摘要（`.accounts/*.json`，root 700）。
  网关只相信 `Authorization` 里的 token，请求体里没有用户字段，不能指定别人的 `user_id`。
  账户索引首次使用时从 `.accounts` 懒加载到内存，之后一次认证只计算一次 SHA-256 并查表，
  不再为每个请求逐个读取和解析账户文件；创建用户与轮换 token 会同步更新索引。
- **目录**：创建账户时在 `$RUSTLIN_USERS_DIR/<user_id>/` 下生成 `righome/` 和 `workspace/`，
  二者归该账户的 UID 所有、700；并把 `$RUSTLIN_SETTINGS_TEMPLATE` 复制为
  `<righome>/settings.toml`，把 `$RUSTLIN_SKILLS_TEMPLATE` 复制为 `<righome>/skills/`。
  `/righome/users` 本身是 root 的 711（可穿过、不可列目录）。
- **进程**：网关以 root 启动（仅用于创建目录、chown 和降权），每个 agent 子进程在 exec 前
  `setgroups(0, NULL) → setgid(uid) → setuid(uid)`，cwd 是该用户的 workspace，`RIG_HOME` 是该用户
  的 righome，`HOME`/`USER` 也相应设置。read/edit/write/shell 工具都以这个 UID 运行：另一个
  用户的 700 目录不可读，因此猜中别人的 session id 也拿不到别人的会话文件。
- **二进制**：网关直接执行已编译的 `/righome/bin/good`，不再走 `/rig/target/debug/rig` 启动器。
  启动器每次调用会重生成本用户的 project/target 并触发 cargo，这对每用户 RIGHOME 不可行；
  直跑 good 不需要 per-user 编译。请把 `RUSTLIN_RIG_BIN` 指到 good（`rustlin-gateway.sh` 已设）。
- **并发**：全局默认最多 8 个 agent 进程（`RUSTLIN_MAX_CONCURRENCY`）；同一用户的请求默认排队
  串行（`RUSTLIN_MAX_PER_USER=1`），所以同一用户同时开多个会话可以，但一个时间只跑一个。调大
  该值会让同一用户的多个进程共享同一 RIGHOME，需要自行保证不同都会话之间的文件一致性。
- **模板**：新用户拿的是创建时的 settings/skills 副本；之后修改 `/righome/settings.toml` 不会
  自动更新已有用户。管理员备份或清理时可直接操作 `/righome/users/<user_id>` 与
  `/righome/users/.accounts/<user_id>.json`；账户索引在首次使用时载入内存，直接改这些文件后
  需要重启网关才会生效。不要在多进程/多容器之间共享同一个 accounts 目录。
- **限制**：`POST /api/users` 目前是开放注册，没有邮箱验证、管理员审批或限流。持有当前 token
  可调用 `POST /api/me/rotate-token` 轮换并让旧 token 立即失效；还没有管理员批量吊销或删除账户接口。
  网关只提供 HTTP；正式手机端上线前需要有 HTTPS 终止和端口防火墙（此仓库按之前决定不含
  nginx/Caddy），并建议在网关前再加注册/请求限速。不要把 8787 明文端口直接公开到互联网。

## 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `RUSTLIN_GATEWAY_ADDR` | `0.0.0.0:8787` | 监听地址（`main.rs` 读取） |
| `RUSTLIN_RIG_BIN` | `rig` | 要执行的 agent 二进制。Docker 里设 `/righome/bin/good`；旧的 `/rig/target/debug/rig` 启动器不再使用 |
| `RUSTLIN_RIG_MODEL` | `openai/RadixArk/Qwen4-35B-A3B-NVFP4` | 传给 agent 的 `--model` |
| `RUSTLIN_RIG_TOOLS` | `read,edit,write,shell` | 传给 agent 的 `--tools=<值>`；空字符串表示不给 agent 开工具 |
| `RUSTLIN_MAX_CONCURRENCY` | `8` | 全网关同时运行的 agent 进程上限，超出的排队 |
| `RUSTLIN_MAX_PER_USER` | `1` | 每个用户同时运行的 agent 进程上限，超出的排队 |
| `RUSTLIN_USERS_DIR` | `/righome/users` | 每用户状态根目录；须在可写卷上并仅由网关 root 使用 |
| `RUSTLIN_SETTINGS_TEMPLATE` | `/righome/settings.toml` | 新用户 settings 的模板（必须存在） |
| `RUSTLIN_SKILLS_TEMPLATE` | `/righome/skills` | 新用户 skills 的模板目录（存在则复制） |
| `RUSTLIN_UID_BASE` | `20001` | 首个用户的 Linux UID；以后逐个 +1。不要与系统账户冲突 |
| `RUSTLIN_MAX_USERS` | `4096` | 最多账户数 |
| `RUST_LOG` | `info` | tracing 日志过滤，例如 `rustlin_gateway=debug` |

模型端点沿用 agent 的环境变量：`OPENAI_BASE_URL=http://47.120.70.16:6024/v1`、
`OPENAI_API_KEY=sk-local-qwen4-placeholder`。容器还有一个模板用的 `RIG_HOME=/righome` 和
`RIG_SOURCE=/rig`；子进程的 `RIG_HOME` 会被逐请求覆盖为各用户的目录。

## 构建与运行（Docker）

平时用仓库根目录的 `~/rustlin-gateway.sh start`：它会用 `rig-env:1.97.1` 镜像增量构建网关，
再重建并启动 `rustlin-gateway` 容器（另外支持 `build` / `stop` / `restart` / `status` / `logs`）。
脚本以容器默认 root 运行网关，并把 `RUSTLIN_RIG_BIN` 指向 `/righome/bin/good`。要重新生成
这个二进制，按 `README-DOCKER.md` 跑一次 `~/rig-rebuild.sh`。手工构建：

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

```bash
docker run -d --name rustlin-gateway --restart unless-stopped -p 8787:8787 \
  -v /home/zero/rig:/rig -v rigtarget:/rig/target -v rigregistry:/usr/local/cargo/registry \
  -v righome:/righome -w /rig \
  -e RUSTUP_TOOLCHAIN=1.97.1-x86_64-unknown-linux-gnu \
  -e RIG_HOME=/righome -e RIG_SOURCE=/rig \
  -e OPENAI_BASE_URL=http://47.120.70.16:6024/v1 \
  -e OPENAI_API_KEY=sk-local-qwen4-placeholder \
  -e RUSTLIN_RIG_BIN=/righome/bin/good \
  -e RUSTLIN_GATEWAY_ADDR=0.0.0.0:8787 \
  rig-env:1.97.1 /rig/target/debug/rustlin-gateway
```

镜像里的 `righome` 卷保存旧模板、good 和所有用户目录，不要删除；`rigtarget` 是编译缓存。
`cargo test -p rustlin-gateway` 当前覆盖 token 校验、创建两个用户后的 UID/目录权限/摘要存储、
账户上限，以及 token 轮换后旧 token 失效、磁盘重载仍可用。
