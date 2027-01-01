# 接口说明

网关默认在 `http://127.0.0.1:11500`。设置了 `api_key` 时，客户端接口要带 `Authorization: Bearer <key>`
或 `x-api-key: <key>`。本机管理接口无需密钥，只能通过回环地址访问。

## 家庭共享入口

在本机启用后，各私有 IPv4 地址使用相同端口提供下表中的推理和模型查询接口。只接受来自私有 IPv4 地址的连接。打开 `tailscale` 后也监听本机的 Tailscale 地址，只接受 Tailscale 地址的连接；打开 `ipv6` 后也监听 `fd` 开头的私有 IPv6 地址，只接受同一 /64 网段的连接。两项默认关闭，不在允许范围内的来源返回 403。请求须通过 Bearer 或 `x-api-key` 提交独立共享密钥。浏览器跨源访问还需在 `cors_origins` 中允许相应来源。共享入口不提供网页、静态资源或管理接口。

共享设备仅能使用已授权的网关模型 ID，不解析上游别名。支持常用推理字段，不接受引擎选择、程序路径、启动参数或服务端工具执行选项。缺少或错误密钥返回 401，不支持的参数返回 400（Ollama `options` 里只在 Ollama 自己加载模型时才有意义的字段，如 `num_ctx`、`num_gpu`、`num_thread`、`num_batch`、`use_mmap`，会被忽略，不再整单拒绝），不可见的模型和未提供的接口返回 404。切换会打断在途请求时先等一会儿，仍不空闲就返回 409、`error.type = "model_busy"` 和 `Retry-After`；要换掉的模型被钉住时返回 409 和 `model_pinned`，见[驻留时间](#驻留时间)。引擎启动或连接失败返回 503。自动加载时内存预算放不下也返回 503，同时带 `error.code = "not_enough_memory"`，说明只用固定文字。桌面程序正要重启安装更新时，新的推理请求返回 503 和 `error.code = "updating"`，带 `Retry-After: 30`，本机接口也一样（Ollama 接口只返回文字）。这期间也不接受加载模型、测速、自动调参和引擎测试，已经在回答的请求不受影响。引擎的其他错误只返回通用说明，提示超出上下文长度时例外：返回 400，`error.type` 为 `exceed_context_size_error`，`error.code` 为 `context_length_exceeded`，引擎提供时附上 `n_prompt_tokens` 和 `n_ctx`，便于客户端压缩对话后重试。

### 配对

`POST /pair` 是共享入口里唯一不需要密钥的接口，把配对码换成一台设备的密钥。请求体 `{"code":"12345678"}`，最大 1 KiB，不接受带 `Origin` 的请求（包括 `cors_origins` 里的来源）。

- 成功返回 200 和 `{"key":"…","lmm_api":2}`，禁止缓存。这个密钥和「添加设备」生成的一样，只能使用共享端为它选的模型
- 没有等待中的配对码、配对码不对、已过期或已用过，都返回 403 和 `error.code = "pairing_rejected"`，不区分原因
- 配对码对但没能添加设备（例如名称刚被占用）返回 409 和 `pairing_unavailable`，配对码同样作废

配对码是 8 位数字，5 分钟内有效，只能用一次，输错 5 次作废，只保存在共享端的内存里。同一时间只有一个。关闭共享或修改共享的模型会取消它。1.1 及以前的共享端没有这个接口，返回 404。

## 接口版本

`GET /lmm/status` 的 `api_version`、事件流 `connected` 的 `data.api_version` 和共享入口 `/v1/models` 顶层的 `lmm_api` 是同一个整数，表示客户端和其他管理器依赖的接口约定，和程序版本、配置文件的 schema 版本分开编号。1.1 及以前没有这个字段，按 1 算；1.2 为 2。

同一个版本内只做增量修改：新增字段、新增接口、放宽限制。读取方忽略不认识的字段。需要删字段或改含义时才会出新的大版本，同时保留旧行为一段时间。接收端管理器读取共享端的 `lmm_api`，在 `GET /lmm/remotes` 的 `servers[].api_version` 和 `compatibility` 中报告：`same`、`older`（共享端较旧，照常使用，它没有的新字段按缺省处理）或 `newer`（共享端较新，只用认识的字段，界面提示两边都更新）。

本机 `GET /lmm/status` 返回 `legacy_bind` 迁移标志和 `config_issues` 列表。每项包含文件名 `name`、原因 `reason`（invalid 或 unreadable）及是否有可恢复的 `backup`。

## 客户端接口

按请求里的 `model` 字段转给对应的引擎进程。模型 id 就是界面上显示的 id（仅本机可以用引擎报告的上游名字）。

### 模型 ID 保持不变

模型 ID 由文件名或文件夹名生成。一个 ID 被共享给家庭设备、写进 OpenCode 或 Open WebUI 的同步配置、或者保存过参数、启动脚本之后，就固定在这个文件上（记录在配置目录的 `model-ids.json`）：

- 增减模型目录、扫描顺序变化时，已固定的文件保留原 ID，重名的其他文件改用别的后缀
- 文件改名或挪到别的目录后，新名字成为 ID，旧 ID 作为别名继续可用。识别同一个文件靠文件大小加上文件名，或 GGUF 里的模型名和量化方式。同时有两份一样的文件时不猜。找不到原文件时（例如外接硬盘拔掉了），它的 ID 保留 30 天，期间别的文件不会占用，原文件回来后照常使用
- `config.toml` 里的自定义模型按配置里的 `id` 固定，后来出现的同名文件改用别的后缀
- 推理接口、`/v1/models/{id}`、`/api/show` 接受别名，模型列表只列当前 ID。别名和当前 ID 重名时当前 ID 优先
- 用旧 ID 保存的参数和启动脚本对新 ID 继续生效，旧记录保留，降级到旧版本时不受影响
- 家庭共享仍然按文件核对授权：挪动过的共享模型需要在「连接客户端」里重新勾选，之后设备用旧 ID 也能访问
- `GET /lmm/models` 的每一行带 `aliases`，列出还指向它的旧 ID。产生别名时发出事件 `model_id_aliased`
本机 `auto_load = true` 时，请求没加载的模型会先加载再回答。推理接口的请求体上限为 64 MiB，超过时返回 413。

- 自动加载时内存预算放不下，返回 503，`error.type` 为 `lmm_error`，`error.code` 为 `not_enough_memory`（Ollama 风格接口只返回字符串说明）。状态码和以前一样，旧客户端不受影响。手动加载接口 `/lmm/models/{id}/load` 仍返回 409
- 请求转给引擎后不再有总时长上限。引擎开始回答前（读长提示，或不流式请求的整段回答）最多等 3600 秒，和以前的总时长一样；开始回答后，连续 `stream_idle_timeout_secs` 秒（默认 600）没有新输出时，网关断开连接，监控里记为失败。流式回答不会被当成完整的回答结束
- 浏览器跨源访问：来源在 `cors_origins` 里时，预检请求原样允许它在 `Access-Control-Request-Headers` 里列出的请求头（OpenAI、Anthropic 浏览器 SDK 会带 `x-stainless-*`、`anthropic-beta` 等），并返回 `Access-Control-Max-Age: 600` 和 `Vary: Origin`。密钥错误的 401 也带 CORS 头，网页能看到真正的原因。管理接口 `/lmm` 不提供 CORS

### 驻留时间

模型空闲多久后自动卸载，由下面几条按顺序决定。空闲从最后一个请求结束（或加载完成）时算起，每次自动卸载都发一条带原因的 `model_unloaded` 事件。

1. **钉住的模型**不会被计时器卸载，也不会被客户端的请求换掉（返回 409 `model_pinned`，响应头 `x-should-retry: false`，本机请求的 `error.details.models` 列出是哪些；Ollama 接口只返回文字和响应头）。用户仍可手动卸载。钉住只影响已加载的模型，程序启动时不会自动加载它
2. **用户手动加载的模型**只看它自己保存的 `idle_unload_minutes`，没设或设为 0 就一直留着。换模型时仍会被替换，和以前一样。本机的 Ollama 客户端也可以明确请求卸载它（见 [Ollama 风格](#ollama-风格)）
3. **客户端请求触发加载的模型**先看模型自己的 `idle_unload_minutes`，没设时用全局的 `residency.idle_unload_minutes`（默认 0，不自动卸载）。模型自己设为 0 表示一直留着，全局设置和请求里的时间都不影响它，只有明确请求卸载才会卸载
4. **请求里的 `keep_alive` 或 `ttl`** 只对客户端触发加载的模型有效，最后一个带这个字段的请求算数。本机客户端可以比全局时间长或短，但不能超过模型自己保存的时间，模型设为 0 时忽略

`keep_alive` 按 Ollama 的写法：秒数、`"5m"`、`"1h30m"`，0 表示回答完就卸载，负数表示不自动卸载。`ttl` 是 LM Studio 的写法，单位为秒。两个字段在 `/v1` 和 `/api` 的推理接口上都能用，不会转给本机引擎；转发到外部服务时，`/v1` 接口原样带上。写法无效时忽略，不报错。

家庭设备的权限更小：

| 家庭设备的请求 | 结果 |
| --- | --- |
| 自己触发加载、且没有别人用过的模型，带较短的 `keep_alive` | 生效 |
| 同上，带更长的时间或负数 | 截断到这台电脑上设置的时间；没设置时按请求的时间，负数等于没带 |
| 别人加载的、或本机和其他设备也用过的模型 | 忽略。用 `keep_alive: 0` 请求卸载时返回 403 |
| 钉住、取消钉住 | 不提供 |

使用同一个通用密钥的设备按 IP 地址区分，单独授权的设备按设备区分。

需要不到 1.5 GiB 的嵌入模型单独占一个位置，和聊天模型同时驻留，不计入 `max_loaded_models`，规则见[嵌入模型的位置](#嵌入模型的位置)。

换模型时，如果当前模型还在回答，请求最多等 `residency.switch_wait_secs` 秒（默认 10，0 表示不等）。等到就继续加载，超时返回 409 `model_busy` 和 `Retry-After: 5`。不排队，也不保证先来先得。界面上的手动加载不等，直接提示。

### OpenAI 兼容

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/v1/models` | 本机列出已加载和加载中的模型。开启 auto_load 时也列出可加载的模型。共享入口只列出仍有授权的模型，并在顶层返回 `lmm_catalog: 1` |
| GET | `/v1/models/{id}` | 返回与列表中对应项相同的模型对象，包含 `name` 和已知的 `context_length`。不可见或不存在时返回 404 |
| GET | `/v1/model/info` | LiteLLM 风格的能力查询。可见范围与同一入口的 `/v1/models` 一致，返回 `data[].model_name` 和 `data[].model_info` |
| POST | `/v1/chat/completions` | 支持流式；没传的采样参数用这个模型保存的默认值补上 |
| POST | `/v1/completions` | 同上 |
| POST | `/v1/responses` | 原样转发，引擎要支持 |
| POST | `/v1/embeddings` | 原样转发 |

### OpenCode 免插件直连（仅家庭共享）

OpenCode 的 LiteLLM 服务商填写共享地址加 `/opencode`。`/opencode/v1` 和[按档位选模型](#按档位选模型)的 `/variants/v1` 共用一套路由。OpenCode 2.5.1 只根据 `supports_reasoning` 生成通用三档，因此从 `/opencode/v1/model/info` 读取带档位的模型 ID，再向 `/opencode/v1/chat/completions` 发送选中的 ID。旧列表不授予调用权，撤销共享后默认和各档均返回 404，轮换后旧密钥返回 401。

在 `providers.litellm.settings.baseURL` 中预设地址时，OpenCode 会直接在地址后追加 `/chat/completions`。因此 `POST /opencode/chat/completions` 也接受相同请求，使用相同的共享密钥和授权检查。

### 共享模型能力

普通入口提供以下两种查询方式。两个列表均禁止缓存，查询不会启动推理。

| 客户端 | 查询入口 | 模型 ID | 能力字段所在位置 |
| --- | --- | --- | --- |
| OpenCode 直连插件 | `GET /v1/model/info` | `data[].model_name` | `data[].model_info` |
| OpenAI 兼容客户端、接收端管理器 | `GET /v1/models` | `data[].id` | `data[]` 本身 |

共享端在 `/v1/models` 顶层返回整数 `lmm_catalog: 1`，便于接收端识别支持自动刷新的目录，以及接口版本 `lmm_api`。接收端本机管理接口中的同名字段是布尔值。下面是 `/v1/model/info` 的一条 `data[]` 记录。

```json
{
  "model_name": "example",
  "model_info": {
    "mode": "chat",
    "context_length": 81920,
    "max_input_tokens": 81920,
    "supports_function_calling": true,
    "supports_vision": true,
    "supports_reasoning": true,
    "supported_reasoning_efforts": ["off", "low", "high", "xhigh"],
    "lmm": {
      "name": "Example",
      "reasoning": {"toggle": true, "levels": ["off", "low", "high", "xhigh"], "default": "high"}
    }
  }
}
```

- `supports_function_calling` 只有确认不支持时才是 `false`：GGUF 的聊天模板里没有工具相关内容，且引擎没有通用的工具调用格式（llama.cpp 有，所以它总是 `true`）。没有模板、外部服务和 MLX 模型无法判断，报告 `true`，和以前一样。`/api/show` 的 `capabilities` 按同样规则决定是否包含 `tools`。接收端读到 1.1 版共享端的 `true` 时照常使用
- `max_input_tokens` 为当前实例上下文或启动计划容量，未知时省略。`context_length` 和 `max_input_tokens` 相同，不扣任何压缩余量，什么时候压缩由客户端决定。模型的默认采样参数里填了 `max_tokens` 时返回 `max_output_tokens`，不超过上下文，没填时省略。`supports_vision` 表示内置引擎的启动命令启用了视觉投影。
- 模板只提供开关时，`reasoning` 包含 `toggle: true` 和空的 `levels`，可选 ID 为 `off`、`on`。读不到模板的模型按引擎描述文件里的 `[[reasoning]]` 给出档位（见 [ENGINES.md](ENGINES.md#推理强度)）。无可调选项时 `reasoning` 为 `null`，可选 ID 为空。只有能从启动参数确定时才提供 `default`。
- 共享入口的 `/v1/chat/completions` 接受模型列出的 `reasoning_effort`，支持开关的模型也接受 `chat_template_kwargs` 中唯一的布尔字段 `enable_thinking`。例如关闭思考可传 `{"chat_template_kwargs":{"enable_thinking":false}}`。不传时保持引擎默认设置。档位无效、两个选项矛盾或包含额外模板参数时，网关在加载前返回 400。

#### 按档位选模型

本机和家庭共享入口都提供 `/variants/v1`。只读取 ID 的 OpenAI 兼容客户端可直接使用以下接口，鉴权与 `/v1` 相同。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/variants/v1/models` | 返回原始 ID 和每个可选档位的 `模型ID:档位`。未识别出档位时只有原始 ID |
| GET | `/variants/v1/models/{id}` | 查询单个条目。模型或档位不在当前目录中时返回 404 |
| GET | `/variants/v1/model/info` | 同一列表的 LiteLLM 格式 |
| POST | `/variants/v1/chat/completions` | 支持流式。示例：`{"model":"example:high","messages":[{"role":"user","content":"你好"}]}` |

带后缀时不要同时指定 `reasoning_effort`、`chat_template_kwargs`、`reasoning` 或 `thinking`。冲突或档位无效返回 400，模型未授权返回 404。管理器用基础 ID 检查授权和复用实例，加载前按当前模板将档位转换为引擎参数。普通 `/v1` 目录和聊天接口只用原始 ID。

此列表通过 ID 表达档位，`supports_reasoning: false` 表示无需再生成推理菜单。`context_length` 和 `max_input_tokens` 都是实际上下文容量。

#### 从目录生成聊天请求

下表给出 `POST /v1/chat/completions` 中与档位相关的字段，调用时还需提供网关的 `model` 和 `messages`。客户端应先读取所选模型的 `lmm.reasoning`，再生成参数。

| 模型提供的控制方式 | 用户选择 | 请求体字段 |
| --- | --- | --- |
| 上例的四档强度和开关 | 高 | `{"reasoning_effort":"high","chat_template_kwargs":{"enable_thinking":true}}` |
| 上例的四档强度和开关 | 关闭 | `{"reasoning_effort":"off","chat_template_kwargs":{"enable_thinking":false}}` |
| 只有开关 | 开启 | `{"chat_template_kwargs":{"enable_thinking":true}}` |
| 只有强度列表 | 低，且列表含 `low` | `{"reasoning_effort":"low"}` |
| 任意模型 | 引擎默认值 | 省略这两个字段 |

共享端支持更简单的用法：将 `supported_reasoning_efforts` 中选定的值直接作为 `reasoning_effort` 发送。管理器会补齐模板开关，只有开关时也会把 `off`、`on` 转换成布尔值。无可调选项时应隐藏档位选择器。

### Anthropic Messages

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/v1/messages` | 引擎描述文件的 `api` 里有 `anthropic` 时原生转发（llama-server 和 splash 都有）；仅支持 OpenAI 的引擎（如 `mlx-lm`、KoboldCpp 或外部 Ollama / LM Studio）由网关自动桥接到 `/v1/chat/completions`（含流式 SSE、思考块、图片和工具调用）。`thinking` 和 `output_config.effort` 先换成模板参数，见下文 |
| POST | `/v1/messages/count_tokens` | 目标模型已就绪且原生支持 Anthropic 时转发给引擎（引擎不支持该接口时自动降级为网关估算）；模型未加载或引擎无原生 Anthropic 接口时直接由网关本地估算，不会为此唤醒或切换模型 |

这两个接口的错误是 Anthropic 的形式 `{"type":"error","error":{"type":"…","message":"…"}}`，`error` 里的内容和其他接口一样。桥接的流式回答中途出错或被引擎提前断开时，最后发一个 `error` 事件，不发 `message_stop`。

模型对应的引擎既没有 `anthropic` 也没有 `openai` 时，接口在加载前返回 400，不会为此卸载别的模型。共享设备请求未授权的模型仍返回 404。

此外，`/v1/responses`（Codex CLI、Open WebUI 等）也会按同一套 `lmm.reasoning` 规则把 `reasoning.effort` 映射成 `chat_template_kwargs` 与引擎可接受的档位，并放行 `prompt_cache_key`、`prompt_cache_retention`、`safety_identifier`、`verbosity` 和 `cache_control` 等现代客户端请求字段；对内置 `llama.cpp` / `splash` 的 OpenAI 流式聊天请求，客户端未显式指定 `stream_options` 时网关会自动补齐 `include_usage: true` 以精确统计 token 与缓存命中，引擎因此多发的用量块（`choices` 为空）只留给监控，不会发给没有要求它的客户端。

Claude Code 发送的 `context_management`（让服务端清理旧的思考内容）引擎不支持，网关直接去掉，不转发也不拒绝。

Anthropic 客户端用 `thinking.type`（`enabled`、`adaptive` 为开，`disabled` 为关）和 `output_config.effort` 选择推理。管理器按模型的 `lmm.reasoning` 检查后写入 `chat_template_kwargs`（`enable_thinking` 和 `reasoning_effort`），和 OpenAI 接口一样作用于聊天模板。llama.cpp 的 Anthropic 接口只转发 `chat_template_kwargs`，不按 `thinking.type` 开关思考，所以转给 llama-server 时去掉 `output_config.effort`；其他引擎保留该字段，值为模板档位。关闭思考（`off`、`none`）时所有引擎都去掉该字段，只靠模板参数，因为 splash 不接受这两个值。

- 有档位列表的模型：`effort` 必须是列表里的值，`off`、`none` 关闭思考。
- 只有开关的模型：目录里列出的 `on`，以及 `low`、`medium`、`high`、`xhigh`、`max` 等任一档位都表示开启，`off`、`none` 表示关闭。
- 模板无法表达的开关保持引擎默认，不报错；`thinking` 的 `budget_tokens` 原样交给引擎。
- 共享入口在加载前对无效档位、开关与档位矛盾（例如 `disabled` 加 `high`）或无可调选项的模型上带 `effort` 返回 400。`output_config` 只接受 `effort` 和 `format`。顶层 `reasoning_effort` 不是 Anthropic 字段，会被去掉。本机入口识别不了时原样转发。
- 图片按 Anthropic 内容块原样转发，引擎需要加载视觉投影（mmproj）才能读图。

### Ollama 风格

给只支持 Ollama 的工具用，内部转换成 OpenAI 请求。

| 方法 | 路径 |
| --- | --- |
| GET | `/api/version`、`/api/tags`、`/api/ps` |
| POST | `/api/show`、`/api/chat`、`/api/generate`、`/api/embed`、`/api/embeddings` |

支持流式（NDJSON）、`options` 里的常用采样参数（`temperature`、`top_p`、`top_k`、`min_p`、`seed`、`stop`、`num_predict`、`repeat_penalty`、`presence_penalty`、`frequency_penalty`；`num_ctx` 等加载参数被忽略，上下文由模型的加载参数决定）、`images`、`tools`、`format`。不支持 `/api/pull`、`/api/create` 等管理模型文件的接口。出错时按 Ollama 的格式返回字符串 `{"error":"…"}`。流式回答中途断开时，最后一行是 `{"error":"inference request failed"}`，不会以 `done: true` 结束。

`/api/embed` 接受 `input`（一段文字或一组文字）和 `dimensions`，返回 `embeddings`；旧的 `/api/embeddings` 接受一个 `prompt`，返回 `embedding`。两者都转给引擎的 `/v1/embeddings`，引擎要支持嵌入（llama.cpp 需要用 `--embeddings` 启动，可写在额外命令行参数里）。`truncate` 被忽略，文字太长时返回引擎的错误。

不带内容的请求按 Ollama 的约定处理：`/api/generate` 没有 `prompt`、`/api/chat` 没有 `messages`、`/api/embed` 没有 `input` 时只加载模型，返回 `done_reason: "load"`（嵌入接口返回空列表）。前两个接口再带上 `keep_alive: 0` 时卸载模型，返回 `done_reason: "unload"`；模型正在回答时返回 409，钉住或在外部服务里运行时返回 403。本机的 `/api/ps` 带 `expires_at`，不会自动卸载的模型给出约 100 年后的时间。

`/api/tags` 返回可供缓存的元数据摘要。`/api/show` 返回相同的 `details`、有效的 `model_info.general.context_length` 和 `capabilities`。可调思考的模型包含 `thinking` 能力。默认值可确定时返回 `thinking.values` 和 `thinking.default`。[聊天](https://docs.ollama.com/api/chat)和[生成](https://docs.ollama.com/api/generate)均可传 `think` 选择布尔开关或模型支持的强度字符串。`null` 和省略该字段都会使用引擎默认值。引擎返回的思考内容分别放在 `message.thinking` 和 `thinking`。

## 管理接口 `/lmm`

全部管理接口仅限本机。`{client}` 支持 `opencode`、`open-webui` 和 `cindy`。返回 `state` 和 `auto_sync`，能确定目标文件时还返回 `path`。OpenCode 2 额外返回管理器生成的 `config.providers.lmm`。可识别推理档位的模型在 `models.<id>.variants` 中列出档位 `id` 及对应的请求体字段 `body`。未选择档位时沿用引擎默认值。网关密钥通过环境变量 `LMM_API_KEY` 提供。Open WebUI 返回目标地址 `url`，启用网关鉴权时首次连接会将密钥写入本机数据库。Cindy 返回 `url` 和管理器生成的 `config.providers.lmm`（`custom_providers` 表里 ID 为 `lmm` 的一行），启用网关鉴权时 `auth_required` 为 true，密钥不写入数据库，由用户在 Cindy 里填写。接口不会返回客户端的密钥。

`current` 表示配置一致，未探测模型推理。其余状态包括 `not_detected`（未检测到本机安装）、`missing`（待添加）、`outdated`（可更新）、`empty`（暂无可用模型）、`manual`（需用户处理）、`modified`（检测到外部改动，暂停写入）、`not_found`（未找到数据库）、`multiple`（多个实例）、`disabled`（已停用）和 `unavailable`（无法读取）。手动冲突暂停期间仍可关闭同步。本机配置文件损坏时需先修复。

Open WebUI 和 Cindy 的 `database_selected` 表示界面是否覆盖默认位置；`multiple` 返回各实例数据库绝对路径 `candidates`，Cindy 另有同样顺序的 `candidate_info`（`path`、`kind`：`account` 登录账号或 `local` 离线访客、最近写入时间 `modified_ms`）。正被占用、暂时读不了的 Cindy 数据库也列在里面。Cindy 里已有别的 ID 为 `lmm` 的服务商时返回 `manual`，`reason` 为 `provider_conflict`，并附 `existing_models`；Cindy 不支持 `takeover`。能确定数据库时，Cindy 还返回 `removable`（里面的 `lmm` 是管理器写的，可以移除）、`edited`（用户在 Cindy 里改过它）和 `kept`（最近一份备份的 `kept_ms`、`name` 和模型数 `models`，没有时为 null）。OpenCode 的 `manual` 通过 `reason` 区分 `multiple_configs`、`symlink`、`invalid_utf8`、`invalid_json`（含 `line`、`column`）、`invalid_root`、`invalid_providers`、`legacy_provider`、`duplicate_key` 和 `provider_conflict`。最后一种返回现有模型 ID `existing_models` 及与文件、路径和新配置绑定的 `takeover` 确认值。

预览和加载使用相同的参数格式。例如 `{"params":{"ctx_size":32768,"mmproj_cpu":true}}` 让支持该选项的 llama.cpp 使用 32,768 上下文，并将已选用的视觉投影放到 CPU。单次加载不改配置。投影文件仍占用内存，图片处理可能明显变慢。`memory_pressure_risk` 只提示风险，不改变预算限制。非流式响应的 `gen_tps` 只取引擎报告的值（响应里的 `timings`，或 llama.cpp 日志），都没有时为 null。

所有 POST 和 PUT 都要带 `Content-Type: application/json`。浏览器只能从本程序自己的页面调用。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/lmm/sharing` | 返回 `enabled`、地址列表 `addresses`（局域网、Tailscale、IPv6 的顺序）、同样顺序的 `listening`（每项有 `url` 和 `network`：`lan`、`tailscale`、`ipv6`）、两个开关 `tailscale` 和 `ipv6`、可选 ID `available`、有效共享 ID `models`、失效数量 `unavailable_count`、密钥状态 `key_ready` 和 `errors`（`no_tailscale`、`no_ipv6` 表示开关打开了但没找到对应的地址，不影响其他地址）。`firewall` 是 Windows 防火墙的状态：`allowed`、`not_allowed`（没有放行本程序，或当前网络是公用网络）、`unknown`（查不到），收到过局域网里其他设备的请求时为 `allowed`，其他系统为 null。`capabilities` 按可选 ID 返回 `name`、`context`、`vision` 和 `efforts` |
| GET | `/lmm/sharing/recent` | 本机内存中最新 50 次共享访问，倒序返回 `started_ms`、`address`、`api`、`inference`、已核对的 `model` 和 `effort`、HTTP `status`、`result`（pending/running/done/stopped/failed）。关闭共享时清空 |
| POST | `/lmm/sharing/devices` | `{"name":"书房","models":["model-a"]}`，开启共享后创建。名称唯一、最多 48 字符，最多 64 台。返回 `id` 和仅此一次可见的 `key`。`GET /lmm/sharing` 的 `devices` 只含 `id`、`name`、`models`；最近访问的 `device` 为请求时的设备名称 |
| PUT | `/lmm/sharing/devices/{id}` | 同创建时的请求体，替换名称和允许的模型，保留原凭据。至少选择一个有效的共享模型。名称或范围冲突返回 409 |
| DELETE | `/lmm/sharing/devices/{id}` | 撤销设备密钥。后续请求返回 401，已认证但未授权的模型返回 404 |
| POST | `/lmm/sharing/pairing` | 请求体同创建设备，返回 `id`、只显示这一次的 `code`、`expires_in_secs`、`tries_left`。新的配对码会取代旧的。名称或范围冲突返回 409 |
| GET | `/lmm/sharing/pairing` | `{"pairing":null}`，或当前配对的 `id`、`name`、`state`（`waiting`、`done`、`expired`、`blocked` 输错太多次、`failed` 没能添加设备）、`expires_in_secs`、`tries_left`。不返回配对码 |
| DELETE | `/lmm/sharing/pairing` | `{"id":"…"}` 取消这一次配对，`{}` 取消当前的 |
| POST | `/lmm/models/{id}/test` | `{"prompt":"你好","effort":"off"}`。使用模型详情的 `efforts`，可省略档位。显式按需加载，最多输入 1024 字符、生成 128 token。返回 Chat Completions 流，`x-lmm-load-ms` 为等待就绪时间，`x-lmm-test-id` 对应监控记录的 `test_id` |
| PUT | `/lmm/sharing` | `{"enabled":true,"models":["model-a"]}` 覆盖共享选择。首次开启需要选择模型。`{"enabled":false}` 关闭共享并保留选择和密钥。可以同时带 `tailscale` 和 `ipv6`（布尔值），省略时不变 |
| POST | `/lmm/sharing/key/reveal` | `{}` 在开启时返回 `{"key":"…"}`，响应禁止缓存 |
| POST | `/lmm/sharing/key/rotate` | `{}` 生成并返回新密钥，响应禁止缓存，旧密钥立即失效 |
| POST | `/lmm/config/recover` | `{"name":"settings.json","action":"restore"}` 恢复已验证的备份，`reset` 重置。仅接受问题列表中的文件，成功返回状态 |
| POST | `/lmm/config/open` | `{}` 打开管理器配置目录，不接受路径参数 |
| POST | `/lmm/updates/check` | `{}` 查询公开仓库的 GitHub Releases。只返回比当前版本新的最高版本：`{"update":{"version":"…","url":"…","in_app":true}}`，`in_app` 表示附有应用内更新包（桌面程序自己下载安装，管理接口不提供安装）；没有更新时为 `{"update":null}`。正式版只检查正式更新，测试版也检查预发布版本。查询失败或超时返回 502 和 `error.code = "update_check_failed"` |
| GET | `/lmm/memory` | 整机当前已用物理内存 `used_bytes` 和物理内存总量 `total_bytes`，单位为字节。读数不可用时 `used_bytes` 为 `null`。模型占用和预算见 `/lmm/status` |
| GET | `/lmm/status` | 硬件、网关地址、内存使用（`memory.measured_bytes` 是引擎进程实测占用，`measured_mapped_bytes` 是其中映射进内存的模型文件，`in_use_bytes` 是估算，`other_programs` 是别的程序里的模型，每项有 `name` 和大约占用 `memory_bytes`，`other_programs_counted` 表示加载时是否从预算里扣除）、`max_loaded_models`、`auto_load`、`warnings`（`system_memory_low`；`stray_engine`：没人管的引擎进程，带 `pid`、`model_id`（引擎名）、`bytes`（占的内存）、`detail`（模型文件名）；`stale_engines_stopped`：启动时停掉了上次运行留下的引擎，`detail` 是模型名，显示 10 分钟；`model_paged_out`：模型文件驻留量大幅下降，或生成停顿且引擎持续大量读盘，`bytes` 是还在内存里的，`limit_bytes` 是最多时；`vram_spilled`：Windows 引擎连续占用至少 1 GiB 共享显存，而且剩下的专用显存放不下这部分，回落到 768 MiB 以下时解除，`bytes` 是共享显存，`limit_bytes` 是专用显存）、引擎检测结果、已在运行的外部服务 |
| GET | `/lmm/events` | 事件流（SSE），见[事件流](#事件流)。`/lmm/events/recent` 返回最近保留的事件 |
| GET | `/lmm/usage` | 用量合计，见[请求记录](#请求记录) |
| GET | `/lmm/requests` | 请求明细，见[请求记录](#请求记录) |
| PUT | `/lmm/requests` | `{"days": 90}` 设置请求记录保留的天数（0 到 3650，0 表示退出时清空）。改短时立即删除更早的记录。返回 `retention`；记录文件打不开时返回 500 |
| DELETE | `/lmm/requests` | `{}`；清空请求记录，测速和调参历史保留 |
| PUT | `/lmm/settings` | `{"max_loaded_models": 1, "auto_load": true, "residency": {"idle_unload_minutes": 30, "switch_wait_secs": 10}}`，都可省略；`residency` 见[驻留时间](#驻留时间)，`idle_unload_minutes` 最大 43200，`switch_wait_secs` 最大 300，改动后已加载模型的空闲时间重新计算；`/lmm/status` 的 `residency` 是当前值；`max_loaded_models` 1 表示一次一个模型，0 表示不限；`auto_load` 在客户端里列出所有模型、选中时自动加载（默认开）。`{"ui":{"theme":"dark","lan_migrated":true}}` 保存界面偏好，`theme` 为 `system`、`light` 或 `dark`；`onboarding` 是首次使用引导的状态，`pending` 或 `done`，其他值返回 400，没有这个字段表示引导出现之前就装好的，不会自动弹出。`{"desktop":{"notify_failures":true,"notify_tuning":false}}` 是桌面程序的系统通知：模型加载失败或出错（默认开）、测速和自动调参完成（默认关），可以只传一个。保存到 settings.json，返回新的 status。status 的 `ui` 和 `desktop` 是当前偏好，`config_schema` 是配置格式版本 `version` 和 `newer`（配置被更新版本的管理器写过） |
| POST | `/lmm/clients/opencode/export-plugin` | `{}` 将内置的 `lmm-remote.js` 导出到下载目录下的版本文件夹，返回 `path`。同内容可重复导出。已存在不同内容的同名文件或写入失败时返回 409 |
| GET | `/lmm/clients/{client}` | 预览连接和自动同步状态（`client` 为 `opencode`、`open-webui` 或 `cindy`） |
| PUT | `/lmm/clients/{client}` | `{}` 立即应用并保留同步开关，`{"auto_sync":true}` 立即应用并开启同步，均可附带预览的 `target` 绝对路径以核对目标。`{"auto_sync":false}` 关闭同步并保留客户端配置。OpenCode 使用 `{"takeover":"预览确认值"}` 单独接管冲突的 `providers.lmm`，返回原文件的 `backup` 路径。目标变化、确认值失效、无法安全合并或首次连接无可用模型时，写入请求返回 409 |
| PUT | `/lmm/clients/open-webui/database` | `{"path":"数据库绝对路径"}` 只读验证后保存到管理器设置，空字符串清除覆盖。成功返回 `{"ok":true}`，同步开启中、数据库无效或无法保存返回 409 |
| PUT | `/lmm/clients/cindy/database` | `{"path":"数据库绝对路径"}` 只读验证 Cindy 本地数据库（`cindy-*.db`，含 `custom_providers` 表）后保存到管理器设置，空字符串清除覆盖。成功返回 `{"ok":true}`，同步开启中、数据库无效或无法保存返回 409 |
| POST | `/lmm/clients/cindy/remove` | `{"target":"预览里的 path"}` 从 Cindy 删除管理器写的 `lmm` 服务商并关闭自动同步，用户改过的会先备份。返回新的预览。拒绝时返回 409，`error.code` 为 `client_changed`（数据库和确认的不同）、`not_ours`（不是管理器写的）、`no_entry` 或 `client_busy`（Cindy 正在写，可重试） |
| POST | `/lmm/clients/cindy/restore` | `{"target":"预览里的 path"}` 把最近一份备份写回 Cindy 并关闭自动同步。被换下的如果也改过，同样先备份。错误同上，没有备份时为 `nothing_kept` |
| POST | `/lmm/clients/opencode/open` | `{}` 打开 OpenCode 全局配置目录，目录不存在返回 404 |
| POST | `/lmm/rescan` | 重新检测引擎、模型和外部服务 |
| GET | `/lmm/model-dirs` | 返回最近一次扫描的 `folders`，每项含 `path`、`source`、`state` 和去重后的主模型数 `models`、草稿数 `drafts` |
| POST | `/lmm/model-dirs` | `{"action":"add","path":"~/Models"}` 添加目录并返回最新扫描结果。对来源为 `app` 的目录可用 `remove`，对 `folder` 可用 `pause` 或 `resume`，路径取自查询结果 |
| GET | `/lmm/library` | 模型库：这台电脑上的全部模型和草稿，大小、能不能装下、上次使用时间，见[模型库](#模型库) |
| POST | `/lmm/models/{id}/reveal` | `{}` 在访达、资源管理器或文件管理器里打开模型文件所在的文件夹，macOS 和 Windows 上会选中文件。只能打开目录里已有的模型，不接受路径。`error.code`：`unknown_model`（404）、`file_missing`（404，文件不在了）、`no_local_file`（409，没有本机文件）、`cannot_open`（500） |
| GET | `/lmm/models` | 全部模型及其运行状态。`pinned` 表示是否钉住，`embedding` 表示文件里写明是嵌入模型，`instance.beside` 表示它占着[嵌入模型的位置](#嵌入模型的位置)。本程序启动的模型带 `residency`：`loaded_by`（`user`、`client` 或 `remote`）、`idle_limit`（`secs` 和来源 `source`：`model`、`default`、`request`；不会自动卸载时为 null）、`unload_at`（没人再用时的卸载时间，Unix 秒；加载中、回答中或没有时限时为 null）。来自另一台管理器的模型带有 `remote_capabilities`，包含 `context`、`efforts`、`vision`。未提供能力的外部模型该字段为 `null` |
| GET | `/lmm/models/{id}` | 单个模型，包括保存的参数、可用引擎的参数表、`effective`（下次加载实际会传的参数，`sources` 标出每项是 `saved`、`script`（来自记住的启动脚本）还是 `auto`；`script_path` 是记住的脚本；`context_source` 是上下文长度的来源：`set` 你设的、`script` 启动脚本、`fit` 按内存自动、`auto` 固定默认、`engine` 没传由引擎决定）和 `running`（正在运行的进程用的参数，没运行时是 null） |
| POST | `/lmm/models/{id}/load` | `{"params": {...}, "make_room": false, "force": false, "replace_pinned": false}`；params 可省略，省略时用保存的参数。要换掉钉住的模型时返回 409 `model_pinned`，用户确认后带 `replace_pinned: true` 重试。对已加载的模型调用等于由用户接手，客户端的时限不再生效。返回实例信息，`unloaded` 列出为它卸载的模型，`warnings` 列出 `over_budget`、`memory_capped`、`memory_pressure_risk` 等提示 |
| POST | `/lmm/models/{id}/unload` | `{}` 仅卸载空闲模型，忙时返回 409。用户确认后传 `{"force":true}` 中断请求并卸载 |
| PUT | `/lmm/models/{id}/pin` | `{"pinned": true}` 钉住，`false` 取消。保存到 settings.json，重启和重新加载后仍有效。返回 `{"id": "…", "pinned": true}`。模型不需要已加载；外部服务的模型返回 409 |
| GET | `/lmm/models/{id}/logs` | 引擎进程最后 500 行输出 |
| GET/PUT | `/lmm/models/{id}/profile` | 保存的加载参数、默认采样参数、闲置卸载时间。llama.cpp 的 `load.ctx_checkpoints` 控制每槽检查点个数，`load.cache_ram` 指定额外提示缓存上限（MiB，0 关闭），`load.mmproj` 可传投影文件路径或 `auto` |
| POST | `/lmm/models/{id}/preview` | 返回启动命令、内存估计和预算，不启动。`context` 为会用的上下文长度，引擎自己决定时为 null。`est_memory_bytes` 为占用估算，`required_bytes` 为启动所需预算，`budget_bytes` 为本次预算，`pressure_limited` 表示系统内存压力是否降低了上限。`other_programs` 列出别的程序里的模型（`name`、`memory_bytes`），`other_programs_bytes` 是已经从 `budget_bytes` 里扣掉的部分。`kv_bytes` 为 KV 缓存估算（未知时为 null），`prompt_cache` 为已计入估算的提示缓存：`bytes`、`limit_mib`（-1 为不限）、`source`（`set` 用户、脚本或模型默认值给的，`engine` 引擎默认值，`auto` 默认值放不下、由管理器调小）和 `engine_default_mib`，引擎没有这种缓存时为 null。`unloads` 列出加载时会先卸载的模型，`embedding` 表示会按嵌入方式启动，`embedding_slot` 见[嵌入模型的位置](#嵌入模型的位置)。`projector_bytes` 为选中的视觉投影文件大小。`memory_warning` 在 Apple 芯片上预估占用超过系统当前可用值（加上为了不超过 `max_loaded_models` 会先停掉的模型腾出的内存）且引擎未设内存上限时返回 `memory_pressure_risk`，其余情况为 null。加载时这个检查在停掉旧模型之后进行 |
| POST | `/lmm/models/{id}/import` | `{"command": "启动命令或整个启动脚本"}`、`{"path": "~/bin/start-model"}`（读这台电脑上的脚本，能解析 `$0` 和引入的配置文件）或 `{"scan": true}`（在正在运行的进程里找用这个模型的）；返回读出的 `engine`、`values`、`draft_model`、`extra_args`，`read`（读出的项数，和界面提示里的数一致）、`matched`（认出的参数个数，也算上值读不出的，用来判断是哪个引擎），以及 `unresolved`（用了读不出的变量的参数）。参数本身不保存；按 `path` 读成功时会记住这个脚本（`remembered: true`），以后加载时没保存的参数从它读 |
| DELETE | `/lmm/models/{id}/script` | `{}`；不再从记住的启动脚本读参数 |
| GET | `/lmm/models/{id}/monitor?logs_since=N&recent=N` | 实时监控：`active`、`live`（进行中的请求：`phase` 是 `prompt` 读提示或 `generating` 生成中，`elapsed_ms`、`tokens`、`ttft_ms`、`gen_tps`（首字以来的平均）、`current_tps`（最近 5 秒，停住时为 0）、`prompt_estimate`、`anatomy`（输入构成估算：`system_tokens`、`tools_tokens`、`tool_count`、`history_tokens`、`message_count`、`image_count`，不保存正文），最早一个请求还带 llama.cpp 日志里的 `prompt_done`/`prompt_total`）、`paged_out`（`in_memory_bytes`、`peak_bytes`，模型文件被挤出内存时才有）、`vram_spilled`（`shared_bytes`、`dedicated_bytes`，Windows 引擎持续溢入共享显存时才有）、`diagnostics`（按实测信号生成的运行诊断列表，包含 `vram_spilled`、`heavy_tools`、`cache_miss`、`context_near_full`；后三项只看这次加载以来的请求，不看嵌入请求，`cache_miss` 只和同一设备、同一接口的上一个长请求比）、`slots`、`queued`、`totals`、`last`、`recent`（这个模型最近的请求，含以前加载时的，字段同 `/lmm/requests`；`totals` 和 `last` 只算这次加载）、`process`（最近一次采样）、`resources`（每 2 秒一个点，保留最近 150 个点，字段见下文）、`context`（`size`、`source`、`set`、`engine_reported`、`model_max`、`last_tokens`）、`logs`（`lines`，`next` 传回 `logs_since` 只拿新行） |
| POST | `/lmm/models/{id}/bench` | 对已加载的模型测速，返回任务 id。可传 `{"repeats": 3}`，见[测速和自动调参](#测速和自动调参) |
| POST | `/lmm/models/{id}/autotune` | `{"goal": "speed", "max_trials": 10, "repeats": 3}`，模型要先卸载，返回任务 id。见[测速和自动调参](#测速和自动调参) |
| GET | `/lmm/models/{id}/tune-history` | `records`：这个模型（含它以前的 ID）的测速和调参记录，新的在前，每个模型最多保留 30 条 |
| GET | `/lmm/jobs` | `jobs`：本次运行的全部任务，新的在前，每项含 `id`、`kind`、`model_id`、`status`、`started_at` |
| GET | `/lmm/jobs/{id}` | 任务进度和结果。`status` 是 `running`、`done`、`failed` 或 `cancelled` |
| POST | `/lmm/jobs/{id}/cancel` | `{}`；取消测速或调参。引擎停止后任务变成 `cancelled`。已经结束返回 409 `job_not_running`，引擎测试不能取消，返回 409 `job_not_cancellable` |
| GET | `/lmm/strays` | 没人管的引擎进程（父进程已经不在了）：`pid`、`engine_id`、`engine_name`、`memory_bytes`、`command_line`、`model_file` |
| POST | `/lmm/strays/{pid}/stop` | `{}`；先重新确认它还是没人管的引擎，再停止（Ctrl+C，3 秒后 SIGTERM，10 秒后强制结束；Windows 上直接结束它和它启动的进程）。不是的话返回 409 |
| GET | `/lmm/engines` | `status` 和 `installed` 保留已配置引擎的状态和完整描述。与 `/lmm/status` 一样，`discovered` 单独列出启动或重新检测时发现的其他程序，每项包含 `id`、`name`、`path`、向导预设 `preset`、建议地址 `base_url`（本机预设为 null）。`cli_only` 表示仅找到配套命令行工具。`service_status` 是默认地址的自动探测结果，取值为 `unchecked`、`unreachable`、`auth_required`、`invalid_response` 或 `online`，本机预设为 null。有效的空列表也算在线。服务类型不再按端口推断 |
| POST | `/lmm/engines/check-updates` | `{}` 到 GitHub 查已安装的引擎有没有新版本，只在用户点「检查引擎更新」时调用。只查描述文件里写了 [`[releases]`](ENGINES.md#新版本提示) 的引擎，不下载也不安装。返回 `{"engines":[…],"checked_at_ms":…}`，见[引擎更新检查](#引擎更新检查) |
| POST | `/lmm/engines/validate` | `{"toml": "..."}` 检查描述文件 |
| POST | `/lmm/engines` | `{"toml": "..."}` 或 `{"manifest": {...}}`，可带 `program_path`（填路径设置程序，空字符串清除，不带则不变）和 `replaces`（修改时原来的 id）。保存到配置目录并重新检测 |
| GET | `/lmm/engines/presets` | 向导第一步的类型：`llamacpp-custom`、`mlx-lm`、`koboldcpp`、`remote`、`custom`，各带说明、`supported_here` 和一份可改的描述 |
| POST | `/lmm/engines/compose` | `{"manifest": {...}}` 或 `{"toml": "..."}`，可带 `program_path`；返回 `toml`、`manifest`、`notices`（`no_model_placeholder`、`no_formats`、`no_program`、`program_missing`、`unsupported_here`、`replaces_builtin`）和 `program_found`，不保存 |
| POST | `/lmm/engines/test` | 同上，可带 `model_id`；试启动一次（找程序、读版本，有模型时启动、问一句、停掉），返回任务 id。任务结果有 `version`、`ready_secs`、`reply`（去掉了思考内容）、`thinking_only`（只来得及思考、没给出答案）、`gen_tps`、`command_line`、`log_tail` |
| PUT | `/lmm/engines/{id}/path` | 仅适用于本机支持的内置引擎。`{"path":"~/bin/llama-server"}` 保存程序路径后重新检测，空字符串清除界面设置。成功返回 `{"ok":true}` |
| GET | `/lmm/engines/{id}/manifest` | 一个引擎的描述文件原文、`user_file`、`overrides_builtin`、`program_path`、`in_use` |
| DELETE | `/lmm/engines/{id}` | `{}`；只删自己加的（或对内置引擎的修改），正在运行模型时返回 409 |
| GET | `/lmm/remotes` | 外部服务的 `name`、`base_url`、`has_key`、`source`（`app` 或 `config`）、`models`、`service_status` 和 `lmm_catalog`。识别到另一台管理器时 `lmm_catalog` 为 true。系统约每 10 秒刷新其目录。`found` 为自动探测到的服务 |
| POST | `/lmm/remotes/test` | `{"base_url": "...", "api_key": "..."}` 测试连接，返回规范化的地址、模型列表和布尔值 `lmm_catalog`。本机的网关地址和共享地址会被拒绝 |
| POST | `/lmm/remotes` | `{"name": "...", "base_url": "...", "api_key": "..."}` 通过检测后按名称添加或替换 `settings.json` 中的连接，返回 `ok`、`name`、`base_url`、`models`、`lmm_catalog`。更换凭据时需提交新密钥 |
| POST | `/lmm/remotes/pair` | `{"name":"书房","address":"192.168.1.5","code":"1234 5678"}` 用另一台管理器的配对码建立连接，按名称添加或替换。`address` 可以是 IP、主机名或完整地址，省略端口时用 11500。返回 `ok`、`name`、`base_url`、`models`，不返回密钥。失败时 `error.code` 为 `invalid_name`、`invalid_address`、`invalid_code`、`own_address`、`not_writable`（以上都没有用掉配对码）、`unreachable`、`no_answer`、`refused`、`unsupported`、`rejected`、`unavailable` 或 `save_failed` |
| DELETE | `/lmm/remotes/{name}` | `{}`；只能删界面里加的 |

接收端只对已识别的管理器定时刷新。共享端不可达、凭据失效或响应无效时，该连接暂时没有可用模型。`GET /lmm/remotes` 的 `servers[].service_status` 分别为 `unreachable`、`auth_required` 或 `invalid_response`。有效的空目录仍为 `online`。恢复后接收端重新同步，已删除的连接停止刷新。

模型监控的 `process` 和 `resources[]` 都统计引擎及其子进程的 `cpu_percent`、`memory_bytes`、`vram_bytes` 和（Windows 独有的）`shared_vram_bytes`。
`mapped_bytes` 是 `memory_bytes` 中映射进内存的文件部分，macOS 活动监视器的“内存”列不计入这部分。
Windows 的 `vram_bytes` 为各显卡的专用显存占用之和，`shared_vram_bytes` 为 Windows WDDM 共享显存占用之和。实测为零时返回 0，无法读取或平台不支持时返回 null（或省略）。
`/lmm/status` 的 `hardware.gpu` 为启动时选定的参考显卡（`name`、`total_bytes`、`budget_bytes`）。`/lmm/models/{id}/preview` 的 `gpu` 包含重新查询的 `adapter`、`estimated_bytes`、`over_budget`、`layers`、`suggested_layers`，以及（在可读到实时适配器占用时）扣除其他程序专用显存后的 `other_used_bytes`、`available_bytes`，超预算时还会在适用场景下给出 `suggested_cache_type`（如 `q8_0`，可在不缩上下文也不拆层的前提下放进显存）和 `suggested_ctx`。在 Windows 独显上，当模型权重装得下专用显存且未手动指定部分 GPU 层数时，自动上下文也会同时受专用显存预算约束。缺少 DXGI 预算、GGUF 层数或引擎 GPU 层数选项时 `gpu` 为 null。
Apple 芯片的 Mac 在 `/lmm/status` 中返回 `hardware.unified_memory = true`，CPU 和 GPU 共享内存，`vram_bytes` 为 null。

加载时的内存处理：

- `max_loaded_models` 默认是 1：加载新模型时，先卸载别的模型，再加载。顺序是加载失败的、最久没用的，最后才轮到钉住的（要先确认，见 `model_pinned`）
- 允许多个模型时，内存预算放不下会返回 409，`error.type` 是 `not_enough_memory`，`error.details` 里有 `needed_bytes`、`in_use_bytes`、`budget_bytes` 和 `would_unload`（卸载哪些模型就放得下；为空表示卸载全部也放不下）、`reserved_bytes`（`in_use_bytes` 里正在调参或试启动的引擎占的部分；大于 0 表示等它结束或取消它就放得下），以及 `other_programs`（已从 `budget_bytes` 里扣除的别的程序，没有时为空）
- 带 `"make_room": true` 重试会先卸载 `would_unload` 里的模型，其中有钉住的时返回 409 `model_pinned`，确认后再加 `replace_pinned: true`；带 `"force": true` 会不管预算直接加载，实例带 `over_budget` 警告
- splash 这类按 `--max-memory` 运行的引擎，分到的上限少于它想要的一半时，也算放不下
- 别的程序（Ollama、LM Studio、手动启动的 llama-server 等）里的模型会从预算里扣除，只算占 1 GiB 以上的进程，`config.toml` 里 `count_other_programs = false` 可以关掉。管理器只读取占用，不会让它们卸载。程序名和占用只出现在本机的 `/lmm` 接口和本机客户端的错误说明里，家庭设备只收到 `not_enough_memory` 和固定文字
- 没人管的引擎（`stray_engine`）占的内存也算在已用里：它们映射的模型文件在系统看来是“可用”的缓存，不算进去就会以为放得下

#### 引擎更新检查

`POST /lmm/engines/check-updates` 的 `engines` 按引擎各一项，没写 `[releases]` 的不列出：

```json
{"id": "llamacpp", "version": "version: 13005 (0a069810e)", "installed": "b13005", "latest": "b13120",
 "newer": true, "url": "https://github.com/ggml-org/llama.cpp/releases/tag/b13120", "code": null}
```

- `version` 是引擎输出的原文，`installed` 和 `latest` 是从里面和标签里读出的版本，读不出时 `installed` 为 null，`latest` 为标签原文
- `newer` 为 `false` 表示已是最新，或者装的比最新发布的还新。为 null 表示说不准，原因在 `code`：`not_comparable`（查到了最新版本，但两边没法比较）、`no_release`（没有正式版本或没有这个仓库）、`rate_limited`（GitHub 限制了查询次数，未登录时每小时 60 次）、`network`、`timeout`、`http_error`、`bad_response`、`bad_repository`（描述文件里的仓库写法不对，没有发出请求）
- `url` 是最新版本的发布页，标签里有特殊字符时为 null
- 一个引擎查询失败不影响其他引擎，请求本身仍返回 200。整个查询最长约 15 秒。不发事件

#### 嵌入模型的位置

`max_loaded_models` 大于 0 时，一个总共需要不到 1.5 GiB 的嵌入模型可以和聊天模型同时驻留，不计入这个数。用另一个小嵌入模型时替换前一个。`config.toml` 的 `[residency]` 里 `embedding_slot = false` 关掉它。

- 聊天模型优先：它拿到的上下文和内存上限不会因为嵌入模型变小。做不到时，加载聊天模型会先卸载嵌入模型，`model_unloaded` 的原因是 `make_room`。嵌入模型正在回答时按换模型处理，先等再返回 `model_busy`
- 电脑上有小嵌入模型时，聊天模型没设上限的提示缓存会给它留出位置
- 钉住的嵌入模型没加载时也留着位置，聊天模型自动选的上下文可以因此变短。自动调参也按留出位置后的内存试，这样调出来的参数能和它放在一起；起始参数本来就放不下时不留。它已加载而两个仍放不下时返回 `model_pinned`
- 嵌入模型放不进剩下的内存时，和以前一样替换聊天模型

预览里的 `embedding_slot` 没有相关内容时为 null，否则有 `state`、嵌入模型的 `model_id`、`bytes` 和 `pinned`：

| `state` | 预览的是 | 含义 |
| --- | --- | --- |
| `beside` | 嵌入模型 | 和已加载的聊天模型同时驻留 |
| `no_room` | 嵌入模型 | 够小，但剩下的内存放不下，会替换 `unloads` 里的模型 |
| `too_large` | 嵌入模型 | 需要 1.5 GiB 以上，按普通模型处理 |
| `stays` | 聊天模型 | 已加载的嵌入模型留下 |
| `leaves` | 聊天模型 | 先卸载嵌入模型 |
| `reserved` | 聊天模型 | 给钉住、没加载的嵌入模型留了位置 |
| `no_room` | 聊天模型 | 这台电脑上的嵌入模型放不进来，用到时会互相替换 |

`leaves` 和 `no_room` 带 `reason`：`memory` 是放不下，`performance` 是放得下但聊天模型的上下文或内存上限会变小。`context_alone` 只在钉住的嵌入模型让自动选的上下文变短时出现，是单独加载时的上下文。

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

### 模型库

`GET /lmm/library` 仅限本机，只读，不启动引擎，不占加载锁，也不发事件。返回 `models` 和 `total_bytes`（同一个文件只算一次）。外部服务上的模型不在里面。每个模型的字段：

| 字段 | 说明 |
| --- | --- |
| `id`、`display_name`、`format`、`quant`、`size_bytes`、`source` | 和 `GET /lmm/models` 相同 |
| `repo`、`path` | Hugging Face 仓库名和本机上的文件或文件夹，没有时为 null |
| `is_draft`、`embedding`、`vision`、`arch` | 是否草稿、是否嵌入模型、有没有视觉投影、模型架构 |
| `engines`、`runnable` | 能运行它的引擎；其中至少有一个已安装时 `runnable` 为 true，草稿总是 false |
| `fit` | 能不能装下，草稿为 null |
| `last_used_ms` | 最近一次请求的时间，含改名以前的，来自[请求记录](#请求记录)；测速和调参不算；没有记录时为 null |

`fit` 用加载时的同一套计算和已保存的参数，按只运行这一个模型来估：上限是内存预算减去别的程序里的模型（`count_other_programs` 打开时）和没人管的引擎，本程序已加载的模型不扣，因为加载时可以换下来。`level` 只有 `fits` 和 `uncertain` 两种。估算偏保守，所以不会说一定装不下。`needed_bytes`、`limit_bytes` 和 `ctx_size`（估算用的上下文长度，由引擎决定时为 null）在估不出来时为 null。`code` 是原因，有好几个时取表里靠前的：

| `code` | 含义 |
| --- | --- |
| `no_engine` | 没有已安装的引擎能运行它，或者保存的设置指定的引擎不在了 |
| `remote_reference` | 只有名称，文件由引擎自己管理 |
| `file_missing` | 文件不在了，例如外接磁盘没连上 |
| `estimate_failed` | 按保存的参数拼不出启动命令，例如参数无效、草稿或视觉投影不见了 |
| `over_budget` | 需要的内存超过上限 |
| `no_metadata` | 读不到模型结构，`needed_bytes` 只含文件大小和固定开销 |
| `memory_capped` | 引擎的内存上限低于模型想要的，`limit_bytes` 是这个上限 |
| `context_unknown` | 上下文长度由引擎决定，也没有内存上限 |
| `tight` | 放得下，但离上限不到 1 GiB |
| `gpu_partial` | Windows 独显的显存放不下全部，`needed_bytes` 和 `limit_bytes` 是显存 |
| `fits` | 装得下，只有这时 `level` 是 `fits` |

### 测速和自动调参

同一时间只运行一个测速或调参任务，再开一个返回 409 `tune_busy`，`error.details` 给出正在运行的 `job`、`kind`、`model_id`。请求体可以省略，所有字段都有默认值；格式不对返回 400 `invalid_request`。任务不存在时，查询和取消返回 404 `unknown_job`。嵌入模型不生成文字，测速和调参返回 409 `embedding_model`。

| 字段 | 说明 |
| --- | --- |
| `goal` | 调参目标：`speed` 生成速度（默认）、`ttft` 首个 token 的等待时间、`balanced` 两者各占一半（相对变化的几何平均）、`context` 能加载的最长上下文 |
| `max_trials` | 最多尝试几组参数，1 到 40，默认 10 |
| `repeats` | 每组最多测几次，1 到 5，默认 3。前两次的生成速度相差不超过 3%、首个 token 不超过 5% 时不测第三次。`context` 只测一次 |
| `base` | 起始参数，默认是下次加载会用的参数 |

每组先发一个不计入结果的短请求预热，再用固定的提示词测速，取各次的中位数。提示词开头每次不同，避免命中引擎的提示缓存。一组参数要比目前最好的一组好 2% 以上，并且超过测量本身的波动，才会被选中。启动命令和已测过的完全相同的组合会跳过。调参只给建议，不改保存的参数；要采用时由客户端把最好那组的 `changed` 合并进 `PUT /lmm/models/{id}/profile` 的 `load`。起始参数没有固定上下文时，后面各组都用第一组自动得到的长度，保证可比。`context` 从现在的长度开始往上试，现在的长度加载不了才往下试。

运行时 `GET /lmm/jobs/{id}` 的 `detail` 是当前状态：`phase`（`loading`、`warmup`、`measuring`、`stopping`）、`trial`（第几组，测速为 0）、`planned`（最多几组）、`run`（第几次）、`repeats`、`changed`（这一组改了什么）、`trials`（已测完的各组）、`best_index`，以及 `goal` 和 `engine`。

调参的 `result` 和历史记录是同一个结构，另外带 `best_trial`（`trials` 里最好的那组）：

| 字段 | 说明 |
| --- | --- |
| `id`、`kind`、`model_id`、`at`、`status`、`app_version` | 记录 ID、`bench` 或 `autotune`、测量时的模型 ID、结束时间（秒）、`done`、`cancelled` 或 `interrupted`（提前结束，任务本身的状态仍是 `done`；`interrupted_by` 是 `loaded`，中途有客户端加载了这个模型，或 `memory`，开始时有的内存被别的模型或程序占了）、管理器版本 |
| `engine` | `id`、`name`、`version`（引擎没报告版本时为 null） |
| `goal`、`base`、`best`、`best_index`、`gain` | 目标、起始参数、最好的一组参数、它在 `trials` 里的位置、按目标算比起始参数好多少（1.12 是好 12%） |
| `complete` | 还有没试的值时为 false（到了 `max_trials`、被取消或被打断） |
| `base_context` | 目标是 `context` 时，起始参数的上下文长度 |
| `trials` | 每组的 `changed`、`values`、`draft_model`、`context`、`ok`、`error`、`est_memory_bytes`、`load_secs`、`gain` 和 `bench`。第一组是起始参数（`context` 除外） |
| `params`、`bench` | 只有测速记录有：模型当时的加载参数和测量结果 |

一次测量（`bench`；测速任务的 `result` 是同样的内容，另外带 `record_id` 和 `engine`）含中位数 `decode_tps`、`ttft_ms`、`total_ms`、`prefill_tps`、`prompt_tokens`、`completion_tokens`、`draft_acceptance`，各次的原始值 `runs`，波动 `decode_noise`、`ttft_noise`（占中位数的比例），以及引擎进程树的峰值内存 `peak_memory_bytes`（和监控的算法一致，每秒采样一次；Windows 另有 `peak_vram_bytes` 和 `peak_shared_vram_bytes`）。取消测速时没有结果，也不留记录。

### 请求记录

用量和监控共用一张表，测速和调参的每组结果也各写一行。只记来源设备、模型、token 数、速度和状态码，不记对话内容，只有本机管理接口能读。

`GET /lmm/usage?since_ms=&until_ms=&utc_offset_min=540` 返回一段时间的合计，参数都可省略。`since_ms` 含、`until_ms` 不含；`utc_offset_min` 是和 UTC 相差的分钟数，用来按本地日期分天。

| 字段 | 说明 |
| --- | --- |
| `totals` | 合计 |
| `by_day[]` | 每天的合计，带 `day`（`2026-12-25`），从早到晚，没有请求的日子不列 |
| `by_model[]` | 每个模型的合计，带 `model_id`。改过名的模型，旧 ID 的请求算在新 ID 下 |
| `by_device[]` | 每台设备的合计，带 `origin`（`local` 本机、`lan` 家庭设备）、`device_id`、`device`。`lan` 且没有 `device_id` 的是用通用密钥的设备 |
| `retention` | `days`、`max_rows`、现有行数 `rows`、最早一条 `oldest_ms`、`saved`（false 表示文件不可用，只存在内存里） |

每个合计都有 `requests`、`failed`、`stopped`、`prompt_tokens`、`cached_tokens`、`completion_tokens`、`gen_tps`（输出 token 总数除以生成总时间，只算知道速度的请求）、`ttft_ms`（流式请求的平均首字时间）和 `last_ms`。

`GET /lmm/requests` 返回 `requests`（新的在前）和 `next`（下一页传给 `before`，没有更多时为 null）。可用 `model`、`origin`、`device_id`、`result`、`kind`、`run_id`、`since_ms`、`until_ms`、`before`、`limit`（默认 50，最多 500）筛选。

| 字段 | 说明 |
| --- | --- |
| `id` | 递增的编号 |
| `kind`、`run_id` | `request`（客户端请求）、`test`（测试对话，`run_id` 即 `test_id`）、`bench`（测速）、`tune`（调参试跑）；后两种的 `run_id` 是[历史记录](#测速和自动调参)的 `id`。不传 `kind` 和 `run_id` 时只返回前两种 |
| `model_id`、`engine_id` | 请求时的模型 ID 和引擎。网关自己拒绝的请求没有引擎，为空字符串 |
| `origin`、`device_id`、`device` | 来源，设备名称是请求时的 |
| `result`、`status` | `done`、`failed` 或 `stopped`（客户端中途停止）；HTTP 状态码，0 表示引擎没有响应 |
| `started_ms`、`duration_ms`、`ttft_ms` | 开始时间、耗时、首字时间（不流式时为 null）。都不含等模型加载的时间，网关拒绝的请求除外 |
| `prompt_tokens`、`cached_tokens`、`completion_tokens` | `prompt_tokens` 含缓存命中的部分。`approx_prompt`、`approx_tokens` 为 true 时是估算 |
| `prompt_tps`、`gen_tps` | 读提示和生成速度，不知道时为 null |
| `error` | 出错说明。引擎的原文只在内存里保留最近 200 条，之后是 `HTTP 400` 这样的通用说明 |

### 事件流

`GET /lmm/events` 返回 `text/event-stream`（SSE），仅限本机，家庭共享入口不提供。管理器替用户做了什么、为什么，都从这里推送。每条消息的 `id:` 和 `data:` 里的 `id` 相同，`data:` 是一个 JSON 对象：

| 字段 | 说明 |
| --- | --- |
| `id` | `{启动标识}-{序号}`。同一次运行内序号每条加 1，管理器重启后启动标识会变 |
| `at_ms` | 毫秒时间戳 |
| `code` | 稳定的事件类型，客户端按它判断 |
| `message` | 英文说明，只用于显示和日志 |
| `model_id`、`job_id` | 相关的模型和后台任务，没有时省略 |
| `reason` | 同一种事件可能有不同原因时给出，见下表 |
| `data` | 附加内容，各类型不同 |

| `code` | 何时发出 | `reason` 和 `data` |
| --- | --- | --- |
| `connected` | 每次连上时的第一条，不保存 | `data.boot`、`data.version`；`id` 是连上时最新的事件 id |
| `resync` | 无法补发漏掉的事件（id 来自上一次运行、太旧或格式不对），或客户端读得太慢被挤掉。不保存 | 收到后应重新读取完整状态。读得太慢时它的 `id` 是当时最新的，后面可能还跟着几条序号更小的事件，可以忽略 |
| `model_loading` | 开始加载 | `request`（本机）或 `remote_request`（家庭设备触发）；`data.engine_id`、`data.estimated_bytes`、`data.prompt_cache`（同预览接口）、`data.unloaded`（为它卸载的模型） |
| `model_ready` | 加载完成 | |
| `model_failed` | 加载失败或运行中出错；加载到一半被卸载不算失败 | `load`（加载失败）、`fatal_log`（日志里出现致命错误）、`exited`（引擎退出） |
| `model_unloading` | 开始停止引擎（最多约 15 秒），之后是 `model_unloaded` | 同 `model_unloaded` |
| `model_unloaded` | 模型卸载 | `user`（手动或点“清除”）、`cleared`（重新加载前清掉了失败的实例）、`replaced`（达到 `max_loaded_models`，给别的模型让位）、`make_room`（为别的模型腾内存）、`idle`（超过你设置的闲置时间）、`keep_alive`（超过客户端请求的时间）、`client_request`（Ollama 客户端请求卸载）、`quit`（程序退出）。`idle` 和 `keep_alive` 带 `data.idle_limit`（`secs`、`source`）和 `data.loaded_by` |
| `model_pinned`、`model_unpinned` | 钉住、取消钉住 | |
| `residency_changed` | 客户端的 `keep_alive` 或 `ttl` 改变了模型的驻留时间 | 新的时限从 `GET /lmm/models` 读取 |
| `switch_refused` | 客户端要换模型但被拒绝 | `busy`（等到超时当前模型仍在回答）、`pinned`（当前模型钉住了）；`model_id` 是客户端要的模型，`data.remote`、`data.waited_ms` |
| `model_id_aliased` | 改名或挪动的模型换了 ID，旧 ID 成为别名 | `model_id` 是新 ID，`data.alias` 是旧 ID |
| `models_changed` | 模型列表可能变了 | `rescan`（重新检测）、`folders`（模型目录变更）、`remote`（已连接服务的模型列表变了） |
| `profile_changed` | 保存了某个模型的设置 | |
| `settings_changed` | `PUT /lmm/settings` 之后 | `data.auto_load`、`data.max_loaded_models`、`data.residency` |
| `strays_changed` | 没人管的引擎进程有增减 | `data.count` |
| `job_started`、`job_progress`、`job_finished` | 测速、自动调参、引擎测试 | `bench`、`autotune`、`engine_test`；`job_progress` 的 `message` 是进度行，测速和调参进入下一步时带 `data.phase`、`trial`、`planned`、`run`、`repeats`；`job_finished` 的 `data.status` 是 `done`、`failed` 或 `cancelled`，结果仍从 `GET /lmm/jobs/{id}` 读取 |

管理器在内存里保留最近 512 条。断线重连时用 `Last-Event-ID` 请求头（浏览器的 `EventSource` 会自动带上）或 `?last_id=` 参数传回最后收到的 id，先收到 `connected`，再收到漏掉的事件，之后是新事件。漏掉的超过 512 条或管理器重启过时，收到一条 `resync`。新连接不补发旧事件。连接空闲时每 15 秒发一行注释保持连接。程序退出时管理器会先关闭所有事件流。

`GET /lmm/events/recent` 返回 `{"last_id":"…","events":[…]}`，即保留的事件，从旧到新。

例子：

```bash
curl -N http://127.0.0.1:11500/lmm/events
curl -N -H 'Last-Event-ID: 3f9a1c2b-41' http://127.0.0.1:11500/lmm/events
```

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
