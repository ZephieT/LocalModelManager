<p align="center"><img src="app/src-tauri/icons/128x128.png" width="96" alt="图标"></p>

# 本地模型管理器（Local Model Manager）

为个人电脑和家庭局域网设计的本地大模型桌面管理器。它在启动时检测本机的推理引擎和模型文件，可以一键加载或卸载模型，
并通过同一个网关为 Open WebUI、OpenCode 和其他客户端提供模型。默认在首次请求时加载所选模型。

- 一个网关地址 `http://127.0.0.1:11500`，同时提供 OpenAI、Anthropic、Ollama 三种接口
- 同时管理多个推理引擎，例如 splash（Mac）和 llama.cpp 的 llama-server（Mac 和 Windows）
- 推理引擎用 TOML 描述文件接入，加新引擎不需要改代码
- 每个模型有自己的调参页面，带测速和自动调参，能从已有的启动脚本导入参数
- 「用量」页按天、模型和设备统计请求数、token 数和速度，数据只存在本机
- 桌面外壳用 Tauri 2，macOS 用系统毛玻璃（vibrancy），Windows 用 Mica，界面按苹果的 Liquid Glass 规范设计；外观可选明、暗、跟随系统

从 v1.1.0-alpha.4 起，另一台电脑上的 OpenCode 可[通过内置 LiteLLM 直连](#在另一台电脑使用-opencode)，无需传输插件。需要同时向 OpenCode 和 Open WebUI 同步配置时，可让[接收端也运行管理器](#接收端也运行管理器)。推理引擎只在共享端运行。

## 安装与升级

当前[稳定版 v1.1.1](https://github.com/ZephieT/LocalModelManager/releases/tag/v1.1.1) 适用于 Apple Silicon Mac，同一发布页附带 [Windows x64](#windows-x64-预发布版) 预发布安装包。1.2 目前是预发布版，想先试用可以在[发布页](https://github.com/ZephieT/LocalModelManager/releases)下载，稳定版不会提示更新到它。运行模型的电脑需自行准备推理引擎和模型权重。

1. Mac 用户从所选版本的发布页下载 `.dmg` 和同名的 `.sha256` 文件。把两个文件放在同一目录，在该目录运行下方的校验命令。
2. 如果已安装旧版，等生成结束后，点菜单栏图标，选择“卸载全部模型并退出”。关闭窗口只会隐藏程序。升级前可复制 `~/Library/Application Support/local-model-manager/` 作为备份。备份可能包含密钥，请妥善保管。
3. 校验通过后，打开 DMG，将应用拖到“应用程序”文件夹。升级时替换旧版，再从“应用程序”启动。

```bash
shasum -a 256 -c Local.Model.Manager_1.1.1_aarch64.dmg.sha256
```

**Mac 安装包使用 ad-hoc 签名，未经 Apple 公证。** 校验文件用于检查下载完整性，无法验证开发者身份。如果 macOS 无法验证开发者，仅在确认来源可信后，参考 [Apple 的说明](https://support.apple.com/zh-cn/102445) 在“系统设置 → 隐私与安全性”中选择“仍要打开”。第一次打开时如果弹出无法验证的提示，请点“完成”，不要点“移到废纸篓”，否则应用会从“应用程序”中被移到废纸篓。若系统明确提示恶意软件或校验失败，请停止安装。

### 在应用里更新

从 1.2 起，在「本机状态」点「检查更新」。新版本附带更新包时，可以直接下载，校验签名后重启完成更新。重启前会先等正在进行的回答结束（最多 2 分钟），期间不接新请求，已加载的模型会卸载。程序不会自己下载或安装，每一步都要你点。

正式版只会找到正式版，预发布版也会找到更新的预发布版。没有更新包的版本、Windows 独立程序，以及没拖进“应用程序”、直接从 DMG 打开的应用，仍要到发布页下载。

### 从 1.0 升级

原来的 `bind = "0.0.0.0"` 会收回为仅本机管理。家庭设备需使用“连接客户端”中生成的共享密钥。本机推理的 `api_key` 继续生效。默认按需加载模型，若只想列出已经加载的模型，请在“连接客户端”中关闭“列出所有模型，首次请求时自动加载”。

### 从 1.1 升级到 1.2

1.2 换了应用标识。模型设置、密钥、家庭共享和主题都会保留，直接用新版替换旧版即可。有几处系统会当成新应用：

- macOS 可能会再问一次“本地网络”“文件与文件夹”之类的权限，照旧允许即可。防火墙也可能再问一次
- 固定在 Windows 任务栏上的图标如果打不开新版，取消固定后重新固定
- 旧标识留下的缓存不会自动删除。确认新版正常、不打算退回 1.1 之后可以手动删：Mac 上是 `~/Library/WebKit/dev.localmodelmanager.app` 和 `~/Library/Caches/dev.localmodelmanager.app`，Windows 上是 `%LOCALAPPDATA%\dev.localmodelmanager.app`

## 首次使用

1. 在“模型目录”中选择存放 GGUF 的文件夹，或直接选择含权重的 MLX 目录。浏览器中可以粘贴绝对路径或以 `~/` 开头的路径。扫描只读取本机文件。
2. 如果模型提示缺少兼容引擎，在“推理引擎”里找到已安装的 llama.cpp 或 splash，点“设置路径”，指定可信的程序文件。保存时会运行程序检测版本。留空保存可恢复默认查找方式。
3. 回到“模型”点“加载”。加载失败时，按卡片上的提示检查文件、内存和参数，展开日志可查看引擎的原始报错。v1.1 可以点「监控 → 测试对话」验证回复，或直接从「调参 → 测试对话」按需加载。
4. 在“连接客户端”中复制本机地址。要让家里的其他设备使用，另行开启家庭局域网共享并选择允许调用的模型。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 代码结构、一次加载的流程、改什么去哪里 |
| [docs/ENGINES.md](docs/ENGINES.md) | 引擎描述文件的格式，怎么接入新的推理程序 |
| [docs/API.md](docs/API.md) | 网关和 `/lmm` 管理接口 |
| [docs/ROADMAP.md](docs/ROADMAP.md) | 已知问题、待验证的事、后续计划 |
| [docs/RELEASE.md](docs/RELEASE.md) | 发版、更新签名和应用标识 |
| [CHANGELOG.md](CHANGELOG.md) | 稳定版和预发布版的版本变化 |

## 目录结构

| 路径 | 内容 |
| --- | --- |
| `crates/lmm-core` | 核心库：检测、进程管理、网关、管理接口、自动调参 |
| `crates/modeld` | 无界面的后台程序，适合测试和服务器 |
| `app/src-tauri` | 桌面程序外壳（Tauri 2） |
| `ui/` | 界面（纯 HTML/CSS/JS，由后台程序直接提供，不需要 Node） |
| `engines/` | 内置的引擎描述文件（llama.cpp、splash） |
| `docs/` | 架构、引擎格式、接口、计划 |
| `tools/opencode/lmm-remote.js` | 内置的 OpenCode 远程插件，可在共享端导出 |
| `tools/smoke/` | 测试引擎、小型 GGUF、网关和真实 OpenCode 联调用例 |
| `tools/ui-test/` | 界面回归测试：用 jsdom 打开页面，连到用测试引擎运行的后台程序（需要 Node，只用于开发） |
| `.github/workflows/` | Linux 检查、Windows 原生联调和安装包测试 |

## 在 macOS 上编译和运行

需要 Xcode 命令行工具和当前稳定版 Rust。Apple 芯片的 Mac 才能用 splash。

```bash
xcode-select --install            # 已装过可以跳过
curl https://sh.rustup.rs -sSf | sh   # 已装过可以跳过
git clone https://github.com/ZephieT/LocalModelManager.git
cd LocalModelManager

cargo test                        # 单元测试
cargo run -p modeld --release     # 无界面运行，然后用浏览器打开 http://127.0.0.1:11500/
```

桌面程序：

```bash
cargo run -p local-model-manager-app --release
# 打包成 .app / .dmg（可选）：
cargo install tauri-cli --version "^2" --locked
cd app/src-tauri && cargo tauri build --bundles app,dmg
```

dmg 在 `target/release/bundle/dmg/` 里。在自己编译的这台 Mac 上可以直接打开；拷到别的 Mac 上或从网上下载的，第一次打开的方法见上面“安装与升级”。

如果生成 dmg 那一步失败（它会用 AppleScript 让访达排版窗口），可以只打包 app 再手动做 dmg：

```bash
cargo tauri build --bundles app
hdiutil create -volname "Local Model Manager" -srcfolder "../../target/release/bundle/macos/Local Model Manager.app" -ov -format UDZO "../../target/release/Local-Model-Manager.dmg"
```

## 加载参数与启动脚本

在调参页顶部展开“运行参数”，可查看进程正在使用的参数。模型未加载时，展开“下次加载参数”可查看保存的参数和自动算出的值。如果你以前用自己的启动脚本调过参数，可以点“从启动脚本导入”，填脚本在这台电脑上的路径（推荐）或粘贴脚本内容，或点“从进程读取”，读出的值会填进表单，确认后点“保存”。脚本里的 `NAME=value` 变量、`${NAME:-默认值}`、`$(cd "$(dirname "$0")/.." && pwd)`、用 `.` 或 `source` 引入的配置文件、换行续行都能识别（后两者需要填路径）；读不出的变量会列出来，不会填进表单。本程序不认识的参数放进“额外命令行参数”，它自己会传的参数（模型路径、端口等）会去掉。引擎描述文件里参数的 `aliases` 写这个参数的其他写法（比如 `--ctx-size`），`import_ignore` 写导入时要去掉的参数。

Gemma4 GGUF 默认上下文为 50K（51,200 token）。llama.cpp 自动模式会根据内存预算下调。单次加载、已保存的值和启动脚本中的数值依次优先。连接客户端时同步的是实际加载的上下文容量，什么时候压缩由客户端自己决定。

在 Apple 芯片上，llama.cpp 加载 Gemma4 时默认启用 Flash Attention 和 Q8 KV 缓存，批大小和物理批大小均为 1,120，每槽保留一个上下文检查点，关闭额外的提示缓存。调参页可以选择兼容的视觉投影文件，填写 `auto` 可使用模型目录中的投影。内存计算方法见[架构说明](docs/ARCHITECTURE.md#内存估算)。

需要试参数时，在调参页点“仅本次加载”。使用 llama.cpp 处理长文本时，如果出现频繁换页，可以尝试勾选“视觉投影用 CPU”。这会保留图片输入能力，但可能明显增加图片处理时间。

左下角可以切换外观：明、暗、跟随系统。

后台程序和桌面程序用同一个端口。桌面程序只会复用版本和配置目录一致的 modeld。升级前请完全退出旧版和独立运行的 modeld。
关掉窗口不会停止模型，从菜单栏图标选“卸载全部模型并退出”才会全部停止。

## Windows x64 预发布版

如果只在 Windows 上使用另一台电脑的模型，可在 [OpenCode 里直连](#在另一台电脑使用-opencode)。使用双管理器方案时，安装接收端管理器后直接[添加外部服务](#接收端也运行管理器)。这两种用法都无需在接收端下载模型或引擎。

Windows 桌面版的测试目标为 Windows 11 x64，界面依赖 WebView2。安装包只为当前用户安装，也可直接运行独立程序 `local-model-manager.exe`。两种方式默认使用同一份用户配置，请勿同时启动。测试包未签名，运行前请确认来源，并在 PowerShell 中用 `Get-FileHash -Algorithm SHA256` 核对随包提供的校验值。

1. 在 Windows 本机运行模型时，准备适合本机硬件的 llama.cpp Windows x64 版本，保留 `llama-server.exe` 旁的 DLL 文件。splash 仅适用于 Mac。
2. 在“推理引擎”中为 llama.cpp 指定 `llama-server.exe`。在“模型目录”中添加含有 GGUF 文件的文件夹，再到“模型”页加载。
3. 本机默认使用 `http://127.0.0.1:11500`。家庭共享默认关闭。通用密钥由 Windows DPAPI 按当前用户保护。迁移后若无法读取密钥，请在本机重新生成并更新使用该密钥的设备。
4. 关闭窗口后程序仍在运行。要停止模型和退出应用，请从系统托盘菜单选择“卸载全部模型并退出”。

在「本机状态」查看专用显存。调参页按参考显卡的预算估算可放入 GPU 的层数，点击「填入建议层数」后可单次加载验证。多卡和分层大小差异会影响准确度，请在监控页核对实际峰值。

从源码构建需要 Rust MSVC 工具链、Visual Studio C++ 生成工具、Windows SDK 和 Node.js。在仓库根目录运行以下命令，安装包位于 `target\release\bundle\nsis`。

```powershell
Set-Location app\src-tauri
npx --yes @tauri-apps/cli@2.13.0 build --ci --bundles nsis -- --locked
```

## 配置文件

第一次运行会生成 `config.toml`：

- macOS：`~/Library/Application Support/local-model-manager/`
- Windows：`%APPDATA%\local-model-manager\`
- Linux：`~/.config/local-model-manager/`
- 也可以用环境变量 `LMM_CONFIG_DIR` 指定

```toml
bind = "127.0.0.1"          # 旧版兼容字段。0.3.0 起在“连接客户端”里开启家庭共享
gateway_port = 11500
api_key = ""                # 只影响本机推理客户端，可用 Bearer 或 x-api-key
# 自动加载默认开启。请在“连接客户端”中设置，管理器会把选择保存在 settings.json。
model_dirs = ["/Volumes/SSD/models"]   # 额外的模型目录
backend_port_start = 18100  # 引擎进程从这个端口开始分配
memory_budget_fraction = 0.85
count_other_programs = true # 加载前从预算里扣掉 Ollama、LM Studio 等程序里模型占的内存；false 表示只显示、不扣除
max_loaded_models = 1       # 同时加载几个模型：1 表示加载新模型时先卸载当前的；0 表示不限。小嵌入模型不算在内，见 embedding_slot
probe_ports = [8000, 8080, 1234, 11434, 10000]  # 启动时探测已在运行的服务
cors_origins = []           # 浏览器里的网页客户端要直接调用网关时，填它的来源
stream_idle_timeout_secs = 600  # 引擎开始回答后，这么多秒没有新输出就断开；一直在出字的长回答不受限

[residency]
idle_unload_minutes = 0     # 客户端触发加载的模型空闲几分钟后卸载，0 表示不自动卸载
switch_wait_secs = 10       # 换模型时，最多等当前模型回答完几秒，0 表示不等
embedding_slot = true       # 需要不到 1.5 GiB 的嵌入模型和聊天模型同时驻留；false 表示和别的模型一样互相替换

[engine_paths]              # 找不到程序时手动指定：可以写程序本身，也可以写运行时文件夹
llamacpp = "/opt/homebrew/bin/llama-server"
splash = "/path/to/splash-1.7.7-arm64-macos26"   # 含 python/bin/python3 和 install/launcher.py 的文件夹

[[remote_servers]]          # 把任何 OpenAI 兼容的服务接进来
name = "lan-box"
base_url = "http://192.168.1.20:8080/v1"
api_key = ""

[[custom_models]]           # splash 直接从 Hugging Face 拉的模型
id = "qwen4-splash"
engine = "splash"
model_ref = "OWNER/REPO:VARIANT"  # 也可以写本机 GGUF 的绝对路径，管理器会读取文件大小和元数据来估算内存
```

app 里“本机状态”页的“允许同时加载多个模型”开关写在同一目录的 `settings.json`，它优先于 config.toml 里的 `max_loaded_models`。同一页的“闲置自动卸载”和“换模型时等待”也写在那里，优先于 `[residency]`。

如果预计内存不够，app 会提示降低上下文或选择仍然加载。多模型模式下也可以选择先卸载其他空闲模型。仍然加载的模型会显示警告；电脑可用内存（总内存减去已用，和侧栏一致）低于 5% 时，模型页顶部也会提示；Apple 芯片上还要系统同时报告内存压力。

每个模型保存的参数在同目录的 `profiles.json`，测速和调参的历史在 `tune-history.json`。「用量」页和监控读的请求记录在 `requests.db`：只记设备、模型、token 数、速度和状态码，不记对话内容，默认保留 90 天、最多 100,000 条，可以在「用量」页改保留时间或清空。修改设置或模型参数时，管理器会保留上一次可读的 `.json.bak`。文件损坏后，管理器会暂停共享和自动同步。在“本机状态”中可以打开目录、恢复备份或重置指定文件。修复前的原件会另存为 `.json.damaged-…`。修复后请检查设置并重新启用家庭共享。

## 默认会扫描的模型目录

Hugging Face 缓存（`HF_HUB_CACHE`、`HF_HOME`、`~/.cache/huggingface/hub`）、llama.cpp 缓存（`LLAMA_CACHE`）、
LM Studio 的模型目录（`~/.lmstudio/models`、`~/.cache/lm-studio/models`），以及 `model_dirs` 和界面添加的目录。
支持 GGUF（含分片）和 MLX 文件夹；名字里带 dflash、eagle、draft 的会当作草稿模型，自动配到同系列的主模型上。

“模型目录”按首次发现的位置统计模型。多个目录指向相同文件时只计一次。可以暂停配置文件里的目录，或移除界面添加的目录。两种操作都保留磁盘文件和已保存的参数。如果操作会移除或替换正在使用的模型，请先卸载对应模型。外接磁盘重新连接后，点“重新检测”即可更新列表。

## 客户端怎么连

| 客户端 | 连接方式 |
| --- | --- |
| 其他电脑上的 OpenAI 兼容客户端 | [直接读取模型能力，或按档位选模型](#其他-openai-兼容客户端) |
| 另一台电脑的 OpenCode | [连接 LiteLLM](#在另一台电脑使用-opencode)，选择 `litellm/<模型 ID>` 或 `litellm/<模型 ID>:<档位>` |
| 接收端的多个客户端 | [添加另一台管理器](#接收端也运行管理器)，在接收端分别开启自动同步 |
| 本机 Open WebUI | 在“连接客户端”的 Open WebUI 卡片中点击“连接”，然后刷新 Open WebUI |
| 本机 Cindy | 在“连接客户端”的 [Cindy](#cindy) 卡片中点击“连接”，然后重启 Cindy |
| 本机 OpenCode 2 | 在“连接客户端”的 OpenCode 卡片中点击“连接”，写入后在 OpenCode 的模型列表选择 Local Model Manager 下的模型 |
| 只支持 Ollama 的工具 | `http://127.0.0.1:11500`（`/api/tags`、`/api/chat`、`/api/generate`、`/api/embed`） |
| Anthropic 格式的工具 | `http://127.0.0.1:11500`（`/v1/messages`，引擎本身要支持） |
| 脚本或其他推理客户端 | 用 `/v1/models` 列出模型，或用 `/v1/model/info` 查询[模型能力](docs/API.md#共享模型能力) |
| 本机管理工具 | 从回环地址调用 [管理接口](docs/API.md#管理接口-lmm) |

在“连接客户端”中，本机 OpenCode 和 Open WebUI 可以分别选择一次性写入，或直接开启“自动同步”。开启时立即应用，之后管理器在启动和重新检测时同步。关闭开关会保留已有连接。“已连接”表示本地配置与管理器一致。同步不启动推理模型。“未检测到本机安装”表示在常见位置没有找到程序或配置。仅用浏览器访问另一台电脑上的 Open WebUI 时，请在运行 Open WebUI 的电脑上配置连接。

### 推理强度

连接 OpenCode 2 或本机 Open WebUI 0.13 时，管理器会读取 llama.cpp 和 splash 本地 GGUF 的聊天模板。模板列出支持的推理强度时，客户端可以逐档选择。例如 Qwen4 提供 `off / low / high / xhigh`，只有 `enable_thinking` 开关的 Gemma 4 提供 `off / on`。不选档时沿用引擎默认值。已读取 GGUF 元数据但未识别出可调档位时，管理器写入空列表，避免 OpenCode 自动添加通用三档。另一台管理器共享的模型使用共享端识别出的档位。其他外部服务和自定义模板沿用客户端原有行为。

本机连接可在“连接客户端”展开 OpenCode 的模型列表，核对管理器识别的档位。升级后，已开启自动同步的连接会在启动时更新。一次性连接请点击“更新配置”。执行 `opencode reload` 或重启 OpenCode 后，选择 `lmm/<模型 ID>`。也可以用 `opencode run --model "lmm/<模型 ID>#high" "你好"` 指定该模型支持的档位。

Open WebUI 刷新后生效。管理器只为来源明确的基础模型补充菜单，保留手工配置的思考开关、推理强度和其他选项。新建基础模型记录需要单用户管理员。

### 家庭局域网

本机管理页面和管理 API 固定在回环地址。升级后即使原有 `config.toml` 写着 `bind = "0.0.0.0"`，也只提供本机访问。旧版进程仍会沿用原来的监听设置，请先退出它。

1. 在“连接客户端”打开“家庭局域网”，勾选允许家人使用的模型，点击“开启共享”。
2. 复制对应协议的地址和设备密钥或通用密钥，在家庭设备的客户端中填写。OpenAI 地址包含 `/v1`。客户端须能发送 Bearer 或 `x-api-key` 请求头。
3. 共享会监听本机所有私有 IPv4 地址，端口与本机网关相同。地址选择器仅切换显示的地址。只在可信家庭网络开启，HTTP 不加密，请勿将端口转发到互联网。
4. 取消勾选并保存后，设备无法再请求该模型。要停止全部共享，请关闭开关。重新开启时保留密钥。重新生成通用密钥后，使用该密钥的客户端需要重新连接。

只想让某台设备使用部分模型时，点「添加设备」，命名、勾选模型，把只显示一次的设备密钥填入客户端。通用密钥仍能使用所有共享模型，曾经分发过通用密钥时可重新生成。按设备撤销只影响对应密钥。模型从共享列表移除后，即使重新共享，也要重新分配给设备。恢复损坏的共享配置后需要重新创建设备密钥。

「最近访问」按请求显示来源、接口、档位和排障提示，设备名称对应使用的密钥。记录仅在内存中保留最近 50 条，关闭共享时清空。要先在本机验证推理，可从模型详情打开「测试对话」。

#### 出门在外：通过 Tailscale 访问

两台设备都装好 [Tailscale](https://tailscale.com/) 并登录后，在“家庭局域网”卡片打开“允许通过 Tailscale 访问”，默认关闭。地址选择器里会多出 `Tailscale · http://100.x.y.z:11500` 这样的地址，也可以用设备在 Tailscale 里的主机名。

- 密钥、设备和可用的模型与在家里相同，传输由 Tailscale 加密。能在 Tailscale 里连到这台电脑的设备都能访问这个端口，包括别人通过 Tailscale 共享进来的设备，但没有密钥用不了
- 只监听 Tailscale 网卡上的地址。运营商或其他 VPN 分配的同段地址（100.64.0.0/10）不会开放
- 请不要用 `tailscale serve`、Funnel 或 Tailscale 的用户态网络模式转发本机端口，那样请求会被当成来自本机，管理页面也会暴露出去

“允许通过 IPv6 局域网访问”同样默认关闭，只使用 `fd` 开头的私有 IPv6 地址，只接受同一网段的设备。很多家用网络只有公网 IPv6 地址，这时会提示没有找到可用的地址，继续用 IPv4 即可。

家庭设备只能按网关模型 ID 请求明确共享的本地模型，按需加载与本机自动加载开关相互独立。支持内置 llama.cpp 和可离线启动的 splash，排除草稿模型、外部服务、自定义引擎和需要下载的模型。更换模型文件位置或引擎后请重新确认共享。

正在生成时，其他请求若需要卸载该模型，会先等它回答完，默认最多 10 秒，仍未结束就收到 `409 model_busy` 和 `Retry-After`。钉住的模型不会被其他请求换掉。只有本机用户可以确认强制卸载。关闭共享或更换密钥会拒绝后续请求，已开始的生成可继续完成。

### 其他 OpenAI 兼容客户端

在客户端填写“家庭局域网”里的地址和访问密钥。按客户端能识别的选项选择地址：

- **OpenAI**（`/v1`）：`GET /v1/models` 返回每个模型的上下文、图片和工具支持、可选推理档位。也可以用 `GET /v1/models/{id}` 单独查询。能传聊天参数的客户端可直接发送 `reasoning_effort`，例如 `"high"`，由管理器按模板补齐思考开关。
- **按档位选模型**（`/variants/v1`）：适用于只有模型选择器的 Chat Completions 客户端。刷新模型列表后，选择 `模型ID:high` 等条目，或者选原始 ID 使用引擎默认值。只有思考开关的模型会提供 `:off` 和 `:on`。这些条目共用同一份模型。

客户端自行决定读取哪些扩展字段、何时刷新列表和压缩对话。字段定义和请求示例见[共享模型能力](docs/API.md#共享模型能力)。

### 在另一台电脑使用 OpenCode

先在共享端[开启家庭局域网共享](#家庭局域网)。如果卡片中有以 `/opencode` 结尾的 **OpenCode 地址**，接收端可以直接使用 [OpenCode 内置的 LiteLLM 服务商](https://opencode.ai/docs/providers/#litellm)。无需安装 LiteLLM 服务、管理器或插件。

1. 在接收端打开 OpenCode 的 `/connect`，选 **LiteLLM → LiteLLM API key**。OpenCode 2.5.1 正式构建需要先启用这个选项，见下方配置。
2. 将 **OpenCode 地址** 填入 `LiteLLM proxy URL`，将**设备密钥或通用密钥**填入 API key。若没有地址输入框，请确认 `providers.litellm.settings.baseURL` 或 `LITELLM_BASE_URL` 指向同一地址。地址末尾用 `/opencode` 或 `/opencode/v1` 均可。
3. 在 `/models` 选择 `litellm/模型ID` 使用引擎默认值，或选择带后缀的条目，例如 `litellm/模型ID:xhigh`、`litellm/模型ID:off`。同一模型的各档共用一个实例。工具和图片输入能力随列表一起获取。

**找不到 LiteLLM 时**，在接收端的[全局配置](https://opencode.ai/docs/config/#locations) `~/.config/opencode/opencode.json`（Windows 为 `%USERPROFILE%\.config\opencode\opencode.json`）中合并以下设置。已有 `experimental` 时只添加其中的 `litellm` 字段。保存后可执行 `/reload`。

```json
{
  "$schema": "https://opencode.ai/config.json",
  "experimental": { "litellm": true }
}
```

OpenCode 约每 10 分钟更新一次 LiteLLM 列表。断线或密钥失效时可能仍显示旧条目，撤销授权会立即阻止新请求。更换地址或密钥后请重新连接。列表里的上下文是共享端实际加载的容量。

#### 可选：在原生推理菜单里切换档位

如果需要独立的推理菜单、更快的刷新，或共享端还在用 1.1.0-alpha.3，可使用 [OpenCode 插件](https://opencode.ai/docs/build/plugins/server/)。

1. 从仓库下载 [lmm-remote.js](tools/opencode/lmm-remote.js)。如果共享端运行的是 1.1.0-alpha.3 发布版，也可以从该版本的家庭局域网面板导出插件。文件不含共享地址或密钥。
2. 把文件复制到接收端的[插件目录](https://opencode.ai/docs/plugins/)，没有目录时先创建。Windows 用 `%USERPROFILE%\.config\opencode\plugins\`，macOS 和 Linux 用 `~/.config/opencode/plugins/`。自定义了 `XDG_CONFIG_HOME` 时用该目录下的 `opencode/plugins/`。
3. 在 OpenCode 执行 `/reload`。连接服务商时选 **Local Model Manager (LAN)**，或使用下方命令行。填写共享端显示的 OpenAI 地址和访问密钥。密钥由 OpenCode 保存。
4. 在模型列表选择 `lmm-remote/<模型 ID>`。插件约每 10 秒更新共享列表、名称、上下文、图片输入能力和推理档位。撤销共享后对应模型会从列表中移除。断网或密钥失效时该服务商的列表会清空，插件继续定时重试。地址或密钥变更时重新连接。

使用命令行时，将示例地址换成共享卡片上的 OpenAI 地址，在 OpenCode 提示时输入共享密钥。登录后等待约 10 秒，再用第二条命令查询模型。输出中应有 `lmm-remote/` 开头的条目。

```sh
opencode auth login lmm-remote --answer baseURL=http://192.168.1.10:11500/v1
opencode models
```

**从手工配置迁移时**，可以保留旧服务商。插件单独注册 `lmm-remote`，不会改写 `providers.lmm`、默认模型或旧会话的选择。切换到新服务商下的模型后，再核对推理档位。插件和双管理器方案选一种即可。

### 接收端也运行管理器

共享端先[开启家庭局域网共享](#家庭局域网)，然后用下面任一种方式连接。

**用配对码**（两台都是 1.2 或更高版本）：

1. 共享端点「添加设备」，填写名称、勾选模型，点「生成配对码」。窗口会显示 8 位配对码和本机地址，保持窗口打开。
2. 接收端打开“推理引擎 → 添加引擎 → 外部服务”，选「用配对码连接」，填写名称、对方地址和配对码。

配对码 5 分钟内有效，只能用一次，输错 5 次作废，关闭窗口就取消。配对后共享端多出一台普通设备，可以随时改模型或撤销。

**用密钥**（两台都是 1.1.0-alpha.3 或更高版本）：接收端在“推理引擎 → 添加引擎 → 外部服务”填写名称、共享端的 OpenAI 地址和访问密钥，测试连接后保存。

访问密钥按外部服务的方式保存在接收端的 `settings.json`，请保护好该文件。

接收端识别出另一台管理器后，约每 10 秒刷新共享模型。共享密钥用于两台管理器之间的连接，接收端的客户端继续使用本机网关及其鉴权设置。到“连接客户端”开启需要的自动同步。OpenCode 选择 `lmm/<模型 ID>`，如有旧缓存可执行 `opencode reload`。Open WebUI 刷新后可查看新的思考选项。更换共享密钥后在“推理引擎”重新连接。接收端不能将这些模型再次共享。

### 上下文容量与压缩

管理器只把模型实际加载的上下文容量告诉客户端，不替客户端决定什么时候压缩对话。容量来自引擎报告的上下文长度，没有加载时用下次加载的计划值，可能比模型标称的最大上下文小。

- OpenCode 的本机同步和插件写入 `limit.context`。模型的默认采样参数里填了“最大输出 token”时，同时写入 `limit.output`，不超过实际上下文。没填时不写，OpenCode 按它自己的默认值。什么时候压缩由 OpenCode 自己按[压缩规则](https://opencode.ai/docs/compaction/)计算，想提前或推后压缩，请在 OpenCode 配置里调 `compaction.buffer`。
- Open WebUI 的压缩阈值在 Open WebUI 的模型设置或全局设置里调整。

1.1.1 及更早版本可以在“连接客户端”里按模型填写压缩阈值，这个功能已经去掉。升级后，OpenCode 里由管理器换算出的 `limit.input` 会在下一次同步时删除。Open WebUI 里管理器写入、之后没人改过的 `compact_token_threshold` 也会删除，恢复为 Open WebUI 自己的设置。你在 Open WebUI 里改过的值保持不变。

### Open WebUI

管理器自动查找本机 Open WebUI 0.13 的 SQLite 数据库，支持已初始化且开启持久化配置的实例。Windows 会检查 `%APPDATA%` 和 `%LOCALAPPDATA%` 下的常见目录。桌面版优先读取 `config.json` 的 `dataDir`，其次是 `installDir` 下的 `data` 目录。

发现多个实例时，点击对应的数据库路径。也可以在桌面端点击“选择数据库…”选取 `webui.db`，或在浏览器中输入绝对路径。管理器只读验证并记住位置。更换数据库前请关闭自动同步。“恢复默认位置”会清除界面选择，重新使用 `config.toml` 顶层的 `open_webui_db` 绝对路径或自动查找。

点击“连接”或开启自动同步前会显示目标路径。首次连接会添加本机网关，启用网关鉴权时会将密钥保存到 Open WebUI 的连接设置。其他连接、聊天、记忆和模型设置保持原样。

自动同步维护网关地址和可识别的推理档位。模型列表由 Open WebUI 自行获取，新增模型后刷新网页即可。若手动删除连接、停用连接或密钥不匹配，管理器会暂停自动写入。使用 Docker、远程部署或不支持的数据库时，请在 Open WebUI 的外部连接中手动添加 OpenAI 兼容地址。本机默认地址为 `http://127.0.0.1:11500/v1`。Docker 或其他设备通过家庭网络访问时，使用共享卡片上的 OpenAI 地址和共享密钥。

Open WebUI 可安装[会话模式过滤器](tools/open-webui/README.md)，按管理器连接自动覆盖当前和以后新增的模型。默认纯对话保留已启用的记忆功能。使用工具模式前需要连接机器并选择工作目录。若变更网关地址，还需调整过滤器的 `MANAGER_URLS`。

### Cindy

管理器自动查找本机 Cindy 的数据库（`cindy-*.db`），在它的自定义服务商里添加或更新一项“Local Model Manager”，供 Pi、Codex 和 Claude Code 三种运行时使用。同步内容是网关地址、模型列表、实际的上下文容量、你设置过的输出上限、图片和工具能力，以及推理档位。其他服务商和对话保持原样。Cindy 重启后读取新的列表。

每个 Cindy 账号有自己的数据库，离线使用时另有一个。找到多个时请选择要连接的一个。以后登录别的账号会多出一个数据库，这时自动同步会暂停，请先关闭自动同步再重新选择，或在 `config.toml` 顶层用 `cindy_db` 写明绝对路径。

启用网关鉴权时，管理器不会把密钥写进 Cindy，请在 Cindy 的服务商设置里填写。如果你在 Cindy 里修改或删除了这一项，自动同步会暂停，不会改回去。关闭自动同步只是停止更新，要彻底断开，请在卡片上点“从 Cindy 移除”：只删除管理器写的这一项，并关闭自动同步。更新或移除你在 Cindy 里改过的那一项之前，管理器会先备份，每个数据库留最近 5 份，点“恢复改过的配置”可以换回最近一份。

### OpenCode 2

以下设置适用于与管理器运行在同一台电脑上的 OpenCode。管理器按当前网关地址、`/v1/models` 可用列表和已知上下文容量生成 [OpenCode 自定义服务商](https://opencode.ai/docs/providers/)。在 OpenCode 卡片中点击“连接”并确认后，写入[全局配置](https://opencode.ai/docs/config/) `~/.config/opencode/opencode.json` 的 `providers.lmm`。设置了绝对路径 `XDG_CONFIG_HOME` 时使用该目录。其他服务商和默认模型保持不变。在 OpenCode 的模型列表中或使用 `/models` 选择 `lmm/<模型 ID>`。

开启自动同步后，管理器会在模型列表、推理档位、容量或网关地址变化时更新配置。纯本机列表暂时为空时保留上一次的配置。上一次同步包含来自另一台管理器的模型时，撤销最后一个共享模型也会更新列表。手动编辑过 `providers.lmm` 时，管理器暂停自动写入。未开启同步时可以点击“更新配置”。如果 OpenCode 仍显示旧列表，执行 `opencode reload` 或重启 OpenCode。管理器启用密钥时，请给 OpenCode 设置环境变量 `LMM_API_KEY`。配置中不会写入真实密钥。

已有单份 `opencode.json` 或 `opencode.jsonc` 时，管理器会保留 `providers.lmm` 以外的内容和注释。两份文件同时存在、遇到旧版字段、符号链接或解析错误时，卡片会显示原因。可以打开配置目录处理后重新检测，或复制配置手动合并。

如果已有手动配置的 `providers.lmm`，点击“预览并接管…”查看新增、移除和重新配置的模型。确认后先将原文件完整备份到同目录的 `opencode-lmm-*.bak`，再替换整个 `providers.lmm`，包括原有的密钥、参数和条目内注释。接管后可单独开启自动同步。要移除连接，先关闭自动同步，再从 OpenCode 配置中删除 `providers.lmm` 并重新加载配置。

## 接入新的推理引擎或 harness

### 自动发现本机程序（v1.1 预发布版）

启动管理器或点击“重新检测”后，在“推理引擎”页查看“本机发现的其他程序”。管理器会检查常用安装位置、`PATH` 和常见的 Python 虚拟环境目录。每种程序显示一个匹配路径。仅发现程序时不会运行它、改写配置或改变家庭共享范围。

- **MLX LM（Apple 芯片 Mac）、KoboldCpp** 可点“添加引擎”。向导会填入程序路径，请核对来源和启动参数再测试、保存。
- **Ollama、LM Studio、vLLM、SGLang** 通过外部服务接入。只找到 `lms` 时会标明“仅发现命令行工具”。先通过 LM Studio 或 llmster 开启本地服务，再点“重新检测”。若服务监听其他端口，点“使用其他地址”手动填写。默认端口要求认证时，确认服务身份后再填写密钥。
- 管理器会校验服务返回的模型列表。列表为空时显示“已连接，暂无模型”。同一地址已手动配置时，优先使用保存的连接，避免重复列出模型。
- 安装位置不在搜索范围内时，仍可从“添加引擎”手动指定路径或服务地址。检测到程序不代表服务已经启动。自动探测的端口仍由 `probe_ports` 决定。

### 手动接入

1. **新的推理程序**（比如 mlx_lm.server、vLLM、ik_llama.cpp）：写一个 TOML 描述文件放进配置目录的
   `engines/` 文件夹，或在界面“推理引擎”页粘贴保存。格式见 [docs/ENGINES.md](docs/ENGINES.md)。
2. **已经在别处运行的服务**可在“推理引擎 → 添加引擎 → 外部服务”中配置，也可写进 `remote_servers`。配置项 `probe_ports` 只探测本机端口。
3. **想控制加载卸载的工具或 agent**：调用管理接口 `/lmm/...`。

## 遇到问题时

| 现象 | 处理方法 |
| --- | --- |
| 启动提示端口已占用 | 检查菜单栏里是否还有旧版管理器，或有独立运行的 `modeld`。退出旧实例后重试 |
| 看得到模型却无法加载 | 在“推理引擎”确认程序路径。检查磁盘是否已连接、模型是否有读取权限。在调参页查看预计内存和启动命令 |
| 家庭设备无法连接 | 确认设备在同一可信网络，使用共享卡片当前显示的地址。检查防火墙是否允许应用接收入站连接。Windows 上共享卡片会提示防火墙有没有放行，并给出步骤 |
| 配对码连不上 | 确认共享端的配对窗口还开着、没有过期，地址用窗口里列出的。提示“没有支持配对码的 Local Model Manager”时，核对地址和端口，共享端需要 1.2 或更高版本 |
| 打开了 Tailscale 却没有地址 | 确认 Tailscale 已连接。macOS 上需要 Tailscale 分配了 IPv6 地址（默认会分配） |
| 在 Mac 上连不上本机自己的 Tailscale IPv6 地址（`fd7a:` 开头） | 这是 macOS 上 Tailscale 的已知问题，不是共享没打开。本机请用 `127.0.0.1`，其他设备优先用 `100.` 开头的 Tailscale 地址 |
| 找不到 Local Model Manager (LAN) | 直连请选 LiteLLM。使用可选插件时，确认接收端插件目录下的文件名是 `lmm-remote.js`，执行 `/reload` |
| OpenCode 仍显示通用三档 | LiteLLM 请使用以 `/opencode` 结尾的地址，在模型列表里选档。插件选 `lmm-remote/` 下的模型。双管理器选 `lmm/` 下的模型，检查接收端自动同步状态并执行 `/reload` |
| 远程列表为空 | 检查共享端版本与勾选的模型。插件仅支持共享卡片上的 HTTP 地址（私有 IPv4、Tailscale、私有 IPv6）。若更换了地址或密钥，请重新连接并等待一次刷新 |
| 返回 401 或 404 | 401 请检查共享密钥。404 请确认已保存共享选择，并使用网关返回的模型 ID |
| 返回 409 或 503 | 409 `model_busy` 表示等了一会儿（默认最多 10 秒）当前模型仍在回答，请稍后重试；`model_pinned` 表示当前模型被钉住，请在本机取消钉住或手动卸载。503 请在本机检查引擎日志和内存状态 |
| 配置损坏 | 在“本机状态”恢复备份，或打开配置目录检查原件。确认重置后会另存损坏文件。修复后重新确认共享和同步设置 |

本机管理页面无需登录。请只在可信电脑运行，避免通过反向代理或端口转发对外公开本机管理入口。导入脚本、添加引擎和设置外部服务前，请确认来源和目标地址可信。选择外部服务时，请求会转发给该服务。提交问题时请隐去密钥、个人路径和对话内容。

## 开发

```bash
cargo test                                   # 单元测试
cargo clippy --all-targets -- -D warnings    # 零警告
cargo fmt
tools/smoke/run.sh                           # 用假引擎试一遍加载、对话、卸载
```

运行 `cargo build --locked -p modeld` 后，可用 `python3 tools/smoke/gateway.py` 在临时目录验证网关。加上 `--lan` 会短暂启动带密钥的家庭共享，再加 `--pair` 会启动第二个管理器验证配对码和断线重连，请仅在可信网络使用。如需验证真实 OpenCode 客户端的模型发现和推理档位，可再加 `--opencode <OpenCode-2.5.1-可执行文件路径>`。

许可证：MIT
