# 引擎描述文件（engine manifest）

本程序不把任何推理引擎写死在代码里。每个引擎由一个 TOML 文件描述：怎么找到程序、能跑什么格式、
怎么拼启动命令、有哪些可调参数。内置的 `engines/llamacpp.toml` 和 `engines/splash.toml` 就是这样写的。

## 放在哪里

- 内置引擎使用 `engines/llamacpp.toml` 和 `engines/splash.toml`，编译进程序
- `engines/discovery.toml` 单独列出可发现的程序。每条 `[[program]]` 规则用 `commands` 匹配命令，可指定应用内程序路径 `mac_app`、`windows_app` 或额外目录 `search_dirs`。无 `port` 时使用同 ID 的添加引擎预设和平台限制。有 `port` 时只为外部服务向导提供建议地址，不追加探测端口。规则随编译生效，发现的程序不参与自动选引擎
- 自己加的：`<配置目录>/engines/*.toml`。`id` 和内置的相同时会覆盖内置的，所以不用重新编译就能改 splash 或 llama.cpp 的参数
- 也可以在界面“推理引擎”页点“添加引擎”：选类型（另一份 llama.cpp、MLX LM、KoboldCpp、已经在运行的服务、自定义）→ 填写 → 试启动 → 保存。表单下的“高级”里能直接改 TOML。现成的类型在 `engines/presets/`
- 自己加的引擎可以在列表里“修改”或“删除”；修改内置引擎会在配置目录写一份同 id 的文件，删除它就恢复内置的
- 或调用 `POST /lmm/engines`

改完后点“重新检测”或调用 `POST /lmm/rescan`。

## 引擎要满足的条件

1. 是一个可以从命令行启动的程序
2. 能用参数指定监听端口
3. 提供 OpenAI 兼容的 `/v1/chat/completions`（`/v1/messages` 可选）
4. 有一个准备好后返回 200 的地址（`/health` 或 `/v1/models`）

只要满足这四条就能接入，比如 mlx_lm.server、vLLM、SGLang、ik_llama.cpp、KoboldCpp。

## 字段

```toml
id = "mlx-lm"                 # 小写字母、数字、- 和 _
name = "MLX LM"               # 界面上显示的名字
executable = "mlx_lm.server"  # 在 PATH、search_dirs 和常见目录里找；也可以在 config.toml 的 engine_paths 里写全路径
platforms = ["macos"]         # macos / windows / linux，不写表示都支持
arch = ["aarch64"]            # 可选，aarch64 / x86_64
formats = ["mlx"]             # gguf / mlx / remote（remote 指按名称交给引擎的模型：Hugging Face 引用，比如 splash 的 OWNER/REPO:VARIANT，或 config.toml 里 [[custom_models]] 的 model_ref。和网络、外部服务无关，界面显示为“按名称引用”）
priority = 3                  # 同一个模型有多个引擎可用时，数字大的优先
health_path = "/v1/models"    # 必须以 / 开头
version_args = ["--version"]  # 默认 ["--version"]
help_args = ["--help"]        # 默认 ["--help"]；输出用来判断支持哪些参数（见 requires）
api = ["openai"]              # 加上 "anthropic" 表示引擎自己支持 /v1/messages
search_dirs = ["~/venvs/mlx/bin"]
# 可选：加载中或健康检查通过后出现这些日志时，把模型标成失败并停止进程（例如预热时显存不足）。行首是 warning 的不算
fatal_logs = ["Insufficient Memory"]
# 可选：引擎把模型文件映射进内存而不是读进来（llama.cpp 默认如此）。设为 true 后，监控会把模型文件在内存里的页
# 算作这个模型的内存；命令行里出现 no_mmap_flags 中的参数时不算
maps_model_file = true
no_mmap_flags = ["--no-mmap"]

# 可选，只在 Windows 上用：停止时先向引擎自己的端口发 POST，请它自己退出，最多等 8 秒，然后强制结束。
# Windows 上 Ctrl+C 送不到没有控制台的引擎，不写就直接强制结束。macOS 和 Linux 用 Ctrl+C，不受影响，也不会加上 args
[http_stop]
path = "/api/extra/shutdown"      # 必须以 / 开头，返回 2xx 算接受
args = ["--singleinstance"]       # 可选：打开这个接口要加的启动参数
requires = "--singleinstance"     # 可选：help 输出里没有这个参数时不用这个接口，也不加 args

# 可选：别的程序自带的运行时文件夹。PATH 里找不到 executable 时按这里找，几处都有时用版本号最大的
[[runtimes]]
glob = "~/Library/Application Support/*/runtime/splash/splash-*"  # * 只匹配一层文件夹名
program = "python/bin/python3"                    # 相对运行时文件夹
prefix_args = ["{runtime}/install/launcher.py"]   # 放在每条命令最前面
model_dirs = ["{runtime}/.."]                     # 额外扫描的模型目录（只看第一层），比如放在旁边的草稿模型

# 启动参数，必须包含 {port}
args = ["--model", "{model_path}", "--host", "{host}", "--port", "{port}"]
# 只有模型是本地文件时才追加
path_args = []

[draft]                       # 可选：支持草稿模型（投机解码）
args = ["--draft-model", "{draft}"]
requires = "--draft-model"    # 可选：help 输出里没有这个参数时改用 fallback_args
fallback_args = ["-md", "{draft}"]
local_args = ["--offline"]    # 可选：主模型和草稿都在本机时追加
accepts_dir = true            # 可选：草稿可以是文件夹（splash 的 DFlash2 草稿就是文件夹）
auto = true                   # 可选：草稿选“自动”时，用扫描到的同系列草稿；有这种草稿的模型会优先用这个引擎

[[params]]                    # 可调参数，调参页面按这里自动生成
key = "ctx_size"
label = "上下文长度"
type = "int"                  # int / float / string / bool / choice / mmproj
args = ["-c", "{value}"]      # bool 类型为 true 时原样追加 args
min = 512
max = 262144
default = 8192                # 用户没设置时也会传
requires = "-c"               # 可选：引擎版本不支持时自动跳过
needs_draft = false           # true：只有用了草稿模型时才传
tune = [8192, 32768, 131072]  # 自动调参会尝试的值，和默认值相同的会自动跳过
tune_role = "context"         # 标记为“上下文长度”，供“最长上下文”目标使用
help = "越大越占内存"
[params.auto]                 # 可选：值为空或 "auto" 时由本程序决定
max_ram_gb = 48               # 内存超过这个数时不传，交给引擎自己决定
ram_fraction = 0.375          # 按总内存的比例，写成 MiB，例如 24 GB 机器得到 9216M
free_fraction = 0.5           # 按加载时剩余内存预算的比例；和 ram_fraction 同时写时取较小的
# min_bytes = 2152726528      # 可选，专家缓存池下限（2053 MiB），按 MiB 向上取整
# value = "128M"              # 或者固定值
# value_above = 32768         # 内存超过 max_ram_gb 时改用这个值（不写就不传）
# memory_limit = true         # 写在 [[params]] 里：这个值是引擎的内存上限，本程序按它计算这个模型占的内存
# prompt_cache = true         # 写在 [[params]] 里：这个值是引擎在模型之外的提示缓存上限（MiB），见下文“提示缓存”
```

### 推理强度

```toml
[[reasoning]]
model = "glimmer 1.5"                       # 可选：模型 id、名称或引用里含有它才算，不分大小写，忽略标点和空格
levels = ["low", "medium", "high", "xhigh"] # 引擎在 reasoning_effort 里接受的值，从弱到强
```

GGUF 模型能选哪几档，从它自带的聊天模板里读。别的格式读不到模板，就按引擎描述文件里的 `[[reasoning]]`，从上往下取第一条对得上的。客户端（包括 Open WebUI）会看到这些档位，选中的值原样放进 `reasoning_effort` 交给引擎。

- 只写引擎自己的文档里有的档位，不要猜。可用的值是 `off`、`none`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max`，引擎不能关闭思考就不要写 `off`
- 描述文件没写时，按程序名（`executable`）查仓库里的 `engines/reasoning.toml`。现在有 Meta 的 muse-inference：Muse Glimmer 1.5 四档，1.0 三档，都不能关

### 新版本提示

```toml
[releases]
github = "ggml-org/llama.cpp"   # GitHub 上的 owner/repo，不能写网址
build_tag = "b"                 # 可选，只能是字母：项目给每次构建也打标签时，标签里数字前面的字母（b13005）
```

写了 `[releases]` 的引擎，装好后可以在“推理引擎”页点“检查引擎更新”，看项目有没有发布更新的版本。不写就不查，其他功能不受影响。旧版本的管理器会忽略这一段。

- 只访问 `https://api.github.com/repos/<owner>/<repo>/releases`。地址和“查看发布页”的链接都由程序自己拼，不用返回内容里的链接，也不跟随跳到别的服务器的重定向
- 已安装的版本从 `version_args` 的输出里读，最新版本从标签里读，都取第一个像版本号的数字：`Splash 1.7.7`、`v1.123.1`、`version: 1.2.0 (build 13005, …)`。`-rc.1`、`-beta` 这类后缀算预发布版。写法认不出来（`0.32.0rc1`、提交号）时显示“无法比较版本”，不会猜
- 默认和项目标为 Latest 的正式版比。llama.cpp 的正式版标签是 `v1.2.0`，每次构建另有一个标为预发布的 `b13005`。写了 `build_tag`，并且程序只报得出构建号（`version: 13005 (…)`）时，改和最近 10 个发布里最大的构建号比。程序报的是 `1.2.0` 这种版本时仍和正式版比
- 自己编译的分支（比如 ik_llama.cpp）编号和原项目不同，不要写原项目的仓库。向导里“另一份 llama.cpp”因此不带这一段
- `mlx_lm.server` 没有输出版本的参数，只能显示项目最新的版本

### 占位符

| 占位符 | 含义 |
| --- | --- |
| `{port}` | 本程序分配的端口 |
| `{host}` | 固定 127.0.0.1 |
| `{model_path}` | 模型文件的完整路径；分片模型是第一个分片；名字像 `x.gguf` 的文件夹会解析成里面的模型文件（Hugging Face 引用的模型没有，用到会报错） |
| `{model_dir_or_file}` | 分片 GGUF 是所在文件夹，其他情况同 `{model_path}` |
| `{model_name}` | Hugging Face 引用（如有），否则是模型 id |
| `{model_repo}` | Hugging Face 引用（如有），否则是 `local/<模型 id>` |
| `{model_id}` | 本程序给模型起的 id，也是客户端看到的名字 |
| `{draft}` | 草稿模型的路径或引用 |
| `{value}` | 参数值，只在 `[[params]]` 里用 |
| `{runtime}` | 运行时文件夹，只在 `[[runtimes]]` 里用 |

## 接入一个新 harness 的完整例子

假设要接入 vLLM（Linux 上的 GPU 服务器）：

```toml
id = "vllm"
name = "vLLM"
executable = "vllm"
platforms = ["linux"]
formats = ["mlx", "gguf"]     # 按实际能跑的格式填
health_path = "/health"
api = ["openai"]
args = ["serve", "{model_path}", "--host", "{host}", "--port", "{port}", "--served-model-name", "{model_id}"]

[[params]]
key = "max_model_len"
label = "上下文长度"
type = "int"
args = ["--max-model-len", "{value}"]
tune = [8192, 32768, 65536]
tune_role = "context"

[[params]]
key = "gpu_memory_utilization"
label = "显存占用比例"
type = "float"
args = ["--gpu-memory-utilization", "{value}"]
tune = [0.8, 0.9]
```

保存到 `<配置目录>/engines/vllm.toml`，重新检测后，能用这个引擎的模型在调参页面就多一个引擎选项，
测速和自动调参也会按 `tune` 列表工作。

## 不用描述文件的情况

- 服务已经在别处运行：写进 `config.toml` 的 `[[remote_servers]]`，或让它监听 `probe_ports` 里的端口
- 不想让本程序启动进程，只想远程控制：用管理接口，见 [API.md](API.md)

## 上下文长度的自动值

`[params.auto]` 里写 `fit = true` 的上下文参数（`tune_role = "context"`），留空或填 auto 时会在 `tune` 列出的档位里，
取主模型、草稿、实际使用的视觉投影、KV 缓存和运行开销都装得进剩余预算（另留 1 GiB）的最大一档，不超过模型自身的最大上下文。读不到模型结构
（不是 GGUF）或预算未知时，用同一段里的 `value` / `value_above`。内置 llama.cpp 用的就是这个规则。

设置了进程内存上限时，自动计算的内存池和上下文先取该上限与剩余预算中的较小值。`min_bytes` 适用于按比例分配的内存池。显式设置低于下限或达到整个可分配预算时，加载前会提示调整。

上下文参数可以在 `[params.auto]` 中用 `context_by_arch = { gemma4 = 51200 }` 按 GGUF 的 `general.architecture` 指定默认容量。
启用 `fit` 时，管理器把这个默认容量加入候选档位，并排除比它大的档位。模型声明的上限仍然有效。没有对应条目的模型继续用原规则。

优先级从高到低依次为单次加载参数、已保存的模型配置、记住的启动脚本、自动值。显式填写的数值可以高于架构默认容量。管理器只把实际加载的容量同步给客户端，什么时候压缩、怎么压缩由客户端决定。

### 提示缓存

llama-server 会把之前对话的状态存在内存里，换回旧对话时不用重新读提示。这块内存在权重和 KV 缓存之外，随着使用涨到 `--cache-ram` 的上限。标了 `prompt_cache = true` 的 `[[params]]` 就是这个上限，单位 MiB，管理器把它单独计入估算：

```toml
[[params]]
key = "cache_ram"
type = "int"
args = ["--cache-ram", "{value}"]
requires = "--cache-ram"
prompt_cache = true
engine_default = 8192         # 不传时引擎自己用多少。引擎的 --help 里写了 default 就以它为准
unused_with = ["--embeddings"] # 额外参数里有其中一个时，引擎用不到这个缓存，按 0 算
```

- 用户、启动脚本或 `model_defaults` 给了值：照传，按这个值计入估算。自动上下文会先给它留出位置。`0` 是关闭，`-1` 是不限大小：llama.cpp 这时仍按上下文长度限制缓存的 token 总数，约等于再占一份 KV 缓存，就按一份 KV 缓存算
- 留空或填 `auto`：引擎默认值放得下就什么都不传，按默认值计入。放不下时，传一个较小的值，等于预算（Apple 芯片上还要看系统当前可用内存）减去其他部分和 1 GiB 之后剩下的，按 256 MiB 取整，不足 512 MiB 就传 `0`。所以计入提示缓存不会让原来能加载的模型变成放不下，自动选的上下文也不变
- 同时加载多个模型时，已加载模型的默认缓存按实际涨到多少计入，用户自己设的按上限计入。新模型的默认缓存则按前面的模型缓存都用满来留位置

llama.cpp 的默认值 8192 MiB 按构建 13005（`0a069810e`）的源码核对过。

### 嵌入模型

GGUF 的 `<架构>.pooling_type` 是 1 到 3 时，这个文件是嵌入模型（4 是重排模型，不算）。引擎描述文件用 `[embedding]` 说明怎么启动它：

```toml
[embedding]
args = ["--embeddings"]                    # 加到启动命令里
requires = "--embeddings"                  # 可选：help 输出里没有这个参数时，按普通模型启动
flags = ["--embedding", "--embeddings"]    # 用户在额外参数里写了其中一个，就算他自己配置好了：照样按嵌入方式启动，不再加 args 和 values
[embedding.values]                         # 用户没设时用的参数值，不超过模型自己的上下文上限
ctx_size = 2048
batch_size = 2048
ubatch_size = 2048
```

没有 `[embedding]` 的引擎照普通模型启动。llama.cpp 里，除了用最后一个 token 池化的模型，一段文字要放进一个物理批，所以批大小和上下文一样长。

### 按模型架构指定加载参数

引擎描述文件可以给某种 GGUF 架构设置默认参数。下面的参数适用于 Apple 芯片上的 llama.cpp。

```toml
[model_defaults.gemma4]
os = "macos"
arch = "aarch64"
[model_defaults.gemma4.values]
flash_attn = "on"
cache_type = "q8_0"
batch_size = 1120
ubatch_size = 1120
ctx_checkpoints = 1
cache_ram = 0
```

`gemma4` 匹配文件头的 `general.architecture`。`os` 和 `arch` 分别匹配系统与 CPU 架构，省略时不限。只有引擎描述文件里已定义且可用的参数才生效。管理器在估算 KV 和选择上下文档位前应用这些值，保持命令行和预览一致。关闭 Flash Attention 时不自动启用量化 KV。

视觉投影文件与具体模型配套。可以在调参页填写单独的量化投影文件路径，或填 `auto` 选用模型目录中的原投影。管理器不会自动转换或覆盖模型文件。
