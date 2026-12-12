# 接口说明

网关默认在 `http://127.0.0.1:11500`。设置了 `api_key` 时，客户端接口要带 `Authorization: Bearer <key>`
或 `x-api-key: <key>`。本机管理接口无需密钥，只能通过回环地址访问。

### 家庭共享入口

在本机启用后，各私有 IPv4 地址使用相同端口提供下表中的推理和模型查询接口。只接受来自私有 IPv4 地址的连接，须通过 Bearer 或 `x-api-key` 提交独立共享密钥。浏览器跨源访问还需在 `cors_origins` 中允许相应来源。共享入口不提供网页、静态资源或管理接口。

共享设备仅能使用已授权的网关模型 ID，不解析上游别名。支持常用推理字段，不接受引擎选择、程序路径、启动参数或服务端工具执行选项。缺少或错误密钥返回 401，不支持的参数返回 400，不可见的模型和未提供的接口返回 404。切换会打断在途请求时返回 409 和 `error.type = "model_busy"`。引擎启动或连接失败返回 503。

本机 `GET /lmm/status` 返回 `legacy_bind` 迁移标志和 `config_issues` 列表。每项包含文件名 `name`、原因 `reason`（invalid 或 unreadable）及是否有可恢复的 `backup`。

## 客户端接口

按请求里的 `model` 字段转给对应的引擎进程。模型 id 就是界面上显示的 id（仅本机可以用引擎报告的上游名字）。
本机 `auto_load = true` 时，请求没加载的模型会先加载再回答。

### OpenAI 兼容

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/v1/models` | 已加载（含加载中）的模型；开了 auto_load 时也列出可加载的模型 |
| POST | `/v1/chat/completions` | 支持流式；没传的采样参数用这个模型保存的默认值补上 |
| POST | `/v1/completions` | 同上 |
| POST | `/v1/responses` | 原样转发，引擎要支持 |
| POST | `/v1/embeddings` | 原样转发 |

### Anthropic Messages

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/v1/messages` | 引擎描述文件的 `api` 里有 `anthropic` 时原样转发（llama-server 和 splash 都有） |
| POST | `/v1/messages/count_tokens` | 同上 |

### Ollama 风格

给只支持 Ollama 的工具用，内部转换成 OpenAI 请求。

| 方法 | 路径 |
| --- | --- |
| GET | `/api/version`、`/api/tags`、`/api/ps` |
| POST | `/api/show`、`/api/chat`、`/api/generate` |

支持流式（NDJSON）、`options` 里的常用采样参数、`images`、`tools`、`format`。不支持 `/api/pull`、`/api/create` 等管理模型文件的接口。

## 管理接口 `/lmm`

全部管理接口仅限本机。`{client}` 支持 `opencode` 和 `open-webui`。返回 `state` 和 `auto_sync`，能确定目标文件时还返回 `path`。OpenCode 2 额外返回管理器生成的 `config.providers.lmm`，网关密钥通过环境变量 `LMM_API_KEY` 提供。Open WebUI 返回目标地址 `url`，启用网关鉴权时首次连接会将密钥写入本机数据库。接口不会返回客户端的密钥。

`current` 表示配置一致，未探测模型推理。其余状态包括 `missing`（待添加）、`outdated`（可更新）、`empty`（暂无可用模型）、`manual`（手动合并）、`modified`（检测到外部改动，暂停写入）、`not_found`（未找到数据库）、`multiple`（多个实例）、`disabled`（已停用）、`limited`（压缩被关闭或超过当前上限）和 `unavailable`（无法读取）。手动冲突暂停期间仍可关闭同步。本机配置文件损坏时需先修复。

预览和加载使用相同的参数格式。例如 `{"params":{"ctx_size":32768,"mmproj_cpu":true}}` 让支持该选项的 llama.cpp 使用 32,768 上下文，并将已选用的视觉投影放到 CPU。单次加载不改配置。投影文件仍占用内存，图片处理可能明显变慢。`memory_pressure_risk` 只提示风险，不改变预算限制。非流式响应缺少引擎计时时，监控中的 `gen_tps` 为 null。

所有 POST 和 PUT 都要带 `Content-Type: application/json`。浏览器只能从本程序自己的页面调用。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/lmm/sharing` | 返回 `enabled`、地址列表 `addresses`、可选 ID `available`、有效共享 ID `models`、失效数量 `unavailable_count`、密钥状态 `key_ready` 和 `errors` |
| PUT | `/lmm/sharing` | `{"enabled":true,"models":["model-a"]}` 覆盖共享选择。首次开启需要选择模型。`{"enabled":false}` 关闭共享并保留选择和密钥 |
| POST | `/lmm/sharing/key/reveal` | `{}` 在开启时返回 `{"key":"…"}`，响应禁止缓存 |
| POST | `/lmm/sharing/key/rotate` | `{}` 生成并返回新密钥，响应禁止缓存，旧密钥立即失效 |
| POST | `/lmm/config/recover` | `{"name":"settings.json","action":"restore"}` 恢复已验证的备份，`reset` 重置。仅接受问题列表中的文件，成功返回状态 |
| POST | `/lmm/config/open` | `{}` 打开管理器配置目录，不接受路径参数 |
| GET | `/lmm/memory` | 整机当前已用物理内存 `used_bytes` 和物理内存总量 `total_bytes`，单位为字节。读数不可用时 `used_bytes` 为 `null`。模型占用和预算见 `/lmm/status` |
| GET | `/lmm/status` | 硬件、网关地址、内存使用（`memory.measured_bytes` 是引擎进程实测占用，`measured_mapped_bytes` 是其中映射进内存的模型文件，`in_use_bytes` 是估算）、`max_loaded_models`、`auto_load`、`warnings`（`system_memory_low`；`stray_engine`：没人管的引擎进程，带 `pid`、`model_id`（引擎名）、`bytes`（占的内存）、`detail`（模型文件名）；`stale_engines_stopped`：启动时停掉了上次运行留下的引擎，`detail` 是模型名，显示 10 分钟；`model_paged_out`：模型文件驻留量大幅下降，或生成停顿且引擎持续大量读盘，`bytes` 是还在内存里的，`limit_bytes` 是最多时）、引擎检测结果、已在运行的外部服务 |
| PUT | `/lmm/settings` | `{"max_loaded_models": 1, "auto_load": true}`；`max_loaded_models` 1 表示一次一个模型，0 表示不限；`auto_load` 在客户端里列出所有模型、选中时自动加载（默认开）。保存到 settings.json，返回新的 status |
| GET | `/lmm/clients/compaction` | 仅限本机。返回管理器保存的 `thresholds`，以网关模型 ID 为键，单位为 token |
| PUT | `/lmm/clients/compaction` | 仅限本机。用 `{"thresholds":{"model-a":32000,"model-b":56000}}` 更新指定模型，未列出的保持原值。`null` 停止管理该模型。目标必须为正整数、低于容量且不超过启用同步的客户端上限，越界返回 422。返回保存值和 `opencode`、`open-webui` 各自的写入状态，`off` 表示关闭同步。保存成功后若某一端写入失败，保留目标值，修复后可重新保存 |
| GET | `/lmm/clients/{client}` | 预览连接和自动同步状态。OpenCode 返回管理器的 `thresholds`、各模型可用上限 `caps`。Open WebUI 返回读到的模型阈值 `thresholds` 与全局上限 `cap`。关闭自动压缩时上限为 0 |
| PUT | `/lmm/clients/{client}` | `{}` 立即应用并保留同步开关，`{"auto_sync":true}` 立即应用并开启同步，`{"auto_sync":false}` 关闭同步并保留客户端配置。无法安全合并或 OpenCode 无可用模型时，写入请求返回 409 |
| POST | `/lmm/rescan` | 重新检测引擎、模型和外部服务 |
| GET | `/lmm/model-dirs` | 返回最近一次扫描的 `folders`，每项含 `path`、`source`、`state` 和去重后的主模型数 `models`、草稿数 `drafts` |
| POST | `/lmm/model-dirs` | `{"action":"add","path":"~/Models"}` 添加目录并返回最新扫描结果。对来源为 `app` 的目录可用 `remove`，对 `folder` 可用 `pause` 或 `resume`，路径取自查询结果 |
| GET | `/lmm/models` | 全部模型及其运行状态 |
| GET | `/lmm/models/{id}` | 单个模型，包括保存的参数、可用引擎的参数表、`effective`（下次加载实际会传的参数，`sources` 标出每项是 `saved`、`script`（来自记住的启动脚本）还是 `auto`；`script_path` 是记住的脚本；`context_source` 是上下文长度的来源：`set` 你设的、`script` 启动脚本、`fit` 按内存自动、`auto` 固定默认、`engine` 没传由引擎决定）和 `running`（正在运行的进程用的参数，没运行时是 null） |
| POST | `/lmm/models/{id}/load` | `{"params": {...}, "make_room": false, "force": false}`；params 可省略，省略时用保存的参数。返回实例信息，`unloaded` 列出为它卸载的模型，`warnings` 列出 `over_budget`、`memory_capped`、`memory_pressure_risk` 等提示 |
| POST | `/lmm/models/{id}/unload` | `{}` 仅卸载空闲模型，忙时返回 409。用户确认后传 `{"force":true}` 中断请求并卸载 |
| GET | `/lmm/models/{id}/logs` | 引擎进程最后 500 行输出 |
| GET/PUT | `/lmm/models/{id}/profile` | 保存的加载参数、默认采样参数、闲置卸载时间。llama.cpp 的 `load.ctx_checkpoints` 控制每槽检查点个数，`load.cache_ram` 指定额外提示缓存上限（MiB，0 关闭），`load.mmproj` 可传投影文件路径或 `auto` |
| POST | `/lmm/models/{id}/preview` | 返回启动命令、内存估计和预算，不启动。`est_memory_bytes` 为占用估算，`required_bytes` 为启动所需预算，`budget_bytes` 为本次预算，`pressure_limited` 表示系统内存压力是否降低了上限。`kv_bytes` 为 KV 缓存估算（未知时为 null），`projector_bytes` 为选中的视觉投影文件大小。`memory_warning` 在 Apple 芯片上预估占用超过系统当前可用值且引擎未设内存上限时返回 `memory_pressure_risk`，其余情况为 null |
| POST | `/lmm/models/{id}/import` | `{"command": "启动命令或整个启动脚本"}`、`{"path": "~/bin/start-model"}`（读这台电脑上的脚本，能解析 `$0` 和引入的配置文件）或 `{"scan": true}`（在正在运行的进程里找用这个模型的）；返回读出的 `engine`、`values`、`draft_model`、`extra_args`，`read`（读出的项数，和界面提示里的数一致）、`matched`（认出的参数个数，也算上值读不出的，用来判断是哪个引擎），以及 `unresolved`（用了读不出的变量的参数）。参数本身不保存；按 `path` 读成功时会记住这个脚本（`remembered: true`），以后加载时没保存的参数从它读 |
| DELETE | `/lmm/models/{id}/script` | `{}`；不再从记住的启动脚本读参数 |
| GET | `/lmm/models/{id}/monitor?logs_since=N&recent=N` | 实时监控：`active`、`live`（进行中的请求：`phase` 是 `prompt` 读提示或 `generating` 生成中，`elapsed_ms`、`tokens`、`ttft_ms`、`gen_tps`（首字以来的平均）、`current_tps`（最近 5 秒，停住时为 0）、`prompt_estimate`，最早一个请求还带 llama.cpp 日志里的 `prompt_done`/`prompt_total`）、`paged_out`（`in_memory_bytes`、`peak_bytes`，模型文件被挤出内存时才有）、`slots`、`queued`、`totals`、`last`、`recent`（最近的请求，含首字时间、生成和读提示速度、出错和中途停止）、`process`（实测内存和 CPU；`mapped_bytes` 是其中映射进内存的模型文件，活动监视器的“内存”列不算这部分）、`resources`（每 2 秒一个点）、`context`（`size`、`source`、`set`、`engine_reported`、`model_max`、`last_tokens`）、`logs`（`lines`，`next` 传回 `logs_since` 只拿新行） |
| POST | `/lmm/models/{id}/bench` | 对已加载的模型测速，返回任务 id |
| POST | `/lmm/models/{id}/autotune` | `{"goal": "speed" 或 "context", "max_trials": 10}`，模型要先卸载，返回任务 id |
| GET | `/lmm/jobs/{id}` | 任务进度和结果 |
| GET | `/lmm/strays` | 没人管的引擎进程（父进程已经不在了）：`pid`、`engine_id`、`engine_name`、`memory_bytes`、`command_line`、`model_file` |
| POST | `/lmm/strays/{pid}/stop` | `{}`；先重新确认它还是没人管的引擎，再停止（Ctrl+C，3 秒后 SIGTERM，10 秒后强制结束）。不是的话返回 409 |
| GET | `/lmm/engines` | 引擎检测结果和完整描述 |
| POST | `/lmm/engines/validate` | `{"toml": "..."}` 检查描述文件 |
| POST | `/lmm/engines` | `{"toml": "..."}` 或 `{"manifest": {...}}`，可带 `program_path`（填路径设置程序，空字符串清除，不带则不变）和 `replaces`（修改时原来的 id）。保存到配置目录并重新检测 |
| GET | `/lmm/engines/presets` | 向导第一步的类型：`llamacpp-custom`、`mlx-lm`、`koboldcpp`、`remote`、`custom`，各带说明、`supported_here` 和一份可改的描述 |
| POST | `/lmm/engines/compose` | `{"manifest": {...}}` 或 `{"toml": "..."}`，可带 `program_path`；返回 `toml`、`manifest`、`notices`（`no_model_placeholder`、`no_formats`、`no_program`、`program_missing`、`unsupported_here`、`replaces_builtin`）和 `program_found`，不保存 |
| POST | `/lmm/engines/test` | 同上，可带 `model_id`；试启动一次（找程序、读版本，有模型时启动、问一句、停掉），返回任务 id。任务结果有 `version`、`ready_secs`、`reply`（去掉了思考内容）、`thinking_only`（只来得及思考、没给出答案）、`gen_tps`、`command_line`、`log_tail` |
| PUT | `/lmm/engines/{id}/path` | 仅适用于本机支持的内置引擎。`{"path":"~/bin/llama-server"}` 保存程序路径后重新检测，空字符串清除界面设置。成功返回 `{"ok":true}` |
| GET | `/lmm/engines/{id}/manifest` | 一个引擎的描述文件原文、`user_file`、`overrides_builtin`、`program_path`、`in_use` |
| DELETE | `/lmm/engines/{id}` | `{}`；只删自己加的（或对内置引擎的修改），正在运行模型时返回 409 |
| GET | `/lmm/remotes` | 转发的外部服务：`name`、`base_url`、`has_key`、`source`（`app` 或 `config`）、`models` |
| POST | `/lmm/remotes/test` | `{"base_url": "...", "api_key": "..."}` 测试连接，返回规范化的地址和模型列表；本程序自己的地址会被拒绝 |
| POST | `/lmm/remotes` | `{"name": "...", "base_url": "...", "api_key": "..."}` 测试后保存到 settings.json |
| DELETE | `/lmm/remotes/{name}` | `{}`；只能删界面里加的 |

加载时的内存处理：

- `max_loaded_models` 默认是 1：加载新模型时，先卸载最久没用的模型，再加载
- 允许多个模型时，内存预算放不下会返回 409，`error.type` 是 `not_enough_memory`，`error.details` 里有 `needed_bytes`、`in_use_bytes`、`budget_bytes` 和 `would_unload`（卸载哪些模型就放得下；为空表示卸载全部也放不下）
- 带 `"make_room": true` 重试会先卸载 `would_unload` 里的模型；带 `"force": true` 会不管预算直接加载，实例带 `over_budget` 警告
- splash 这类按 `--max-memory` 运行的引擎，分到的上限少于它想要的一半时，也算放不下
- 没人管的引擎（`stray_engine`）占的内存也算在已用里：它们映射的模型文件在系统看来是“可用”的缓存，不算进去就会以为放得下

加载参数（`params` 和 profile 里的 `load`）：

```json
{
  "engine": "llamacpp",
  "draft_model": "auto",
  "ctx_size": 32768,
  "gpu_layers": 99,
  "extra_args": ["--jinja"]
}
```

`draft_model` 可以是 `auto`（用检测到的同系列草稿模型）、`none`、草稿模型的 id，或一个路径或 Hugging Face 引用。
其余键对应引擎描述文件里 `[[params]]` 的 `key`。

### 目录状态和错误

目录来源包括界面添加的 `app`、配置中的 `folder` 和自动发现的 `huggingface`、`llama.cpp`、`lmstudio`、`engine`。扫描完成为 `ok`，已暂停为 `paused`。无法读取部分内容时为 `partial`，达到扫描上限时为 `limited`。根目录不可用时返回 `missing`、`permission`、`not_directory` 或 `unreadable`。

目录变更冲突返回 HTTP 409，`error.type` 为 `folder_error`。`error.code` 提供稳定的错误码，`error.message` 提供英文说明。路径需为绝对路径或以 `~/` 开头（`absolute_path`）。根目录不可用时沿用上面的原因。重复目录为 `duplicate`，目录记录有变化时为 `stale`，需重新查询。若变更会移除或替换已加载的模型，先卸载该模型（`in_use`）。配置损坏时先恢复设置（`repair_settings`），保存失败时检查写入权限和磁盘空间（`save_failed`）。

### 例子

```bash
curl -s localhost:11500/lmm/models | jq '.models[] | {id, engines, state: .instance.state}'
curl -s -X POST -H 'Content-Type: application/json' -d '{"params":{"ctx_size":16384}}' \
  localhost:11500/lmm/models/gemma-4-26b-q4_k_m/load
curl -s localhost:11500/v1/chat/completions -H 'Content-Type: application/json' \
  -d '{"model":"gemma-4-26b-q4_k_m","messages":[{"role":"user","content":"你好"}]}'
curl -s -X POST -H 'Content-Type: application/json' -d '{}' localhost:11500/lmm/models/gemma-4-26b-q4_k_m/unload
```
