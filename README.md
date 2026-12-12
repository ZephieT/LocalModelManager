<p align="center"><img src="app/src-tauri/icons/128x128.png" width="96" alt="图标"></p>

# 本地模型管理器（Local Model Manager）

为个人电脑和家庭局域网设计的本地大模型桌面管理器。它在启动时检测本机的推理引擎和模型文件，可以一键加载或卸载模型，
并把已加载的模型通过同一个地址提供给 Open WebUI、OpenCode 和其他客户端。

- 一个网关地址 `http://127.0.0.1:11500`，同时提供 OpenAI、Anthropic、Ollama 三种接口
- 同时管理多个推理引擎，例如 splash（Mac）和 llama.cpp 的 llama-server（Mac 和 Windows）
- 推理引擎用 TOML 描述文件接入，加新引擎不需要改代码
- 每个模型有自己的调参页面，带测速和自动调参，能从已有的启动脚本导入参数
- 桌面外壳用 Tauri 2，macOS 用系统毛玻璃（vibrancy），Windows 用 Mica；外观可选明、暗、跟随系统

## 安装与升级

首发支持 **Apple Silicon Mac**。安装包只包含管理器，推理引擎和模型权重需自行准备。家庭设备只需能调用兼容接口的客户端。Windows 已作为家庭客户端验证，暂不提供 Windows 桌面安装包。

1. 从 [GitHub Releases](https://github.com/ZephieT/LocalModelManager/releases/latest) 下载 `Local.Model.Manager_1.0.0_aarch64.dmg` 和同名的 `.sha256` 文件。把两个文件放在同一目录，在该目录运行下方的校验命令。
2. 如果已安装旧版，等生成结束后，点菜单栏图标，选择“卸载全部模型并退出”。关闭窗口只会隐藏程序。升级前可复制 `~/Library/Application Support/local-model-manager/` 作为备份。备份可能包含密钥，请妥善保管。
3. 校验通过后，打开 DMG，将应用拖到“应用程序”文件夹。升级时替换旧版，再从“应用程序”启动。

```bash
shasum -a 256 -c Local.Model.Manager_1.0.0_aarch64.dmg.sha256
```

**v1.0.0 使用 ad-hoc 签名，未经 Apple 公证。** 校验文件用于检查下载完整性，无法验证开发者身份。如果 macOS 无法验证开发者，仅在确认来源可信后，参考 [Apple 的说明](https://support.apple.com/zh-cn/102445) 在“系统设置 → 隐私与安全性”中选择“仍要打开”。若系统明确提示恶意软件或校验失败，请停止安装。

从早期版本升级时，原来的 `bind = "0.0.0.0"` 会收回为仅本机管理。家庭设备需使用“连接客户端”中生成的共享密钥。本机推理的 `api_key` 继续生效。默认按需加载模型，若只想列出已经加载的模型，请在“连接客户端”中关闭“列出所有模型，首次请求时自动加载”。

## 首次使用

1. 在“模型目录”中选择存放 GGUF 的文件夹，或直接选择含权重的 MLX 目录。浏览器中可以粘贴绝对路径或以 `~/` 开头的路径。扫描只读取本机文件。
2. 如果模型提示缺少兼容引擎，在“推理引擎”里找到已安装的 llama.cpp 或 splash，点“设置路径”，指定可信的程序文件。保存时会运行程序检测版本。留空保存可恢复默认查找方式。
3. 回到“模型”点“加载”。加载失败时，按卡片上的提示检查文件、内存和参数，展开日志可查看引擎的原始报错。
4. 在“连接客户端”中复制本机地址。要让家里的其他设备使用，另行开启家庭局域网共享并选择允许调用的模型。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 代码结构、一次加载的流程、改什么去哪里 |
| [docs/ENGINES.md](docs/ENGINES.md) | 引擎描述文件的格式，怎么接入新的推理程序 |
| [docs/API.md](docs/API.md) | 网关和 `/lmm` 管理接口 |
| [docs/ROADMAP.md](docs/ROADMAP.md) | 已知问题、待验证的事、后续计划 |
| [CHANGELOG.md](CHANGELOG.md) | 版本变化和已知限制 |

## 目录结构

| 路径 | 内容 |
| --- | --- |
| `crates/lmm-core` | 核心库：检测、进程管理、网关、管理接口、自动调参 |
| `crates/modeld` | 无界面的后台程序，适合测试和服务器 |
| `app/src-tauri` | 桌面程序外壳（Tauri 2） |
| `ui/` | 界面（纯 HTML/CSS/JS，由后台程序直接提供，不需要 Node） |
| `engines/` | 内置的引擎描述文件（llama.cpp、splash） |
| `docs/` | 架构、引擎格式、接口、计划 |
| `tools/smoke/` | 假引擎和小模型文件，不用真模型就能试加载流程 |
| `.github/workflows/` | CI：格式、clippy、测试 |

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

Gemma4 GGUF 默认上下文为 50K（51,200 token）。llama.cpp 自动模式会根据内存预算下调。单次加载、已保存的值和启动脚本中的数值依次优先。可在“连接客户端”里按模型设置上下文压缩阈值。客户端负责执行压缩。

在 Apple 芯片上，llama.cpp 加载 Gemma4 时默认启用 Flash Attention 和 Q8 KV 缓存，批大小和物理批大小均为 1,120，每槽保留一个上下文检查点，关闭额外的提示缓存。调参页可以选择兼容的视觉投影文件，填写 `auto` 可使用模型目录中的投影。内存计算方法见[架构说明](docs/ARCHITECTURE.md#内存估算)。

需要试参数时，在调参页点“仅本次加载”。使用 llama.cpp 处理长文本时，如果出现频繁换页，可以尝试勾选“视觉投影用 CPU”。这会保留图片输入能力，但可能明显增加图片处理时间。

左下角可以切换外观：明、暗、跟随系统。

后台程序和桌面程序用同一个端口。桌面程序只会复用版本和配置目录一致的 modeld。升级前请完全退出旧版和独立运行的 modeld。
关掉窗口不会停止模型，从菜单栏图标选“卸载全部模型并退出”才会全部停止。

## 在 Windows 上编译

需要：Rust（MSVC 工具链）、Visual Studio 生成工具、WebView2（Windows 11 自带）。命令和上面一样。
Windows 上只能用 llama.cpp；把 `llama-server.exe` 放进 PATH，或者在配置文件 `engine_paths` 里写上路径。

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
max_loaded_models = 1       # 同时加载几个模型：1 表示加载新模型时先卸载当前的；0 表示不限
probe_ports = [8000, 8080, 1234, 11434, 10000]  # 启动时探测已在运行的服务
cors_origins = []           # 浏览器里的网页客户端要直接调用网关时，填它的来源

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
model_ref = "OWNER/REPO:VARIANT"
```

app 里“本机状态”页的“允许同时加载多个模型”开关写在同一目录的 `settings.json`，它优先于 config.toml 里的 `max_loaded_models`。

如果预计内存不够，app 会提示降低上下文或选择仍然加载。多模型模式下也可以选择先卸载其他空闲模型。仍然加载的模型会显示警告；电脑可用内存低于 5% 时，模型页顶部也会提示。

每个模型的调参结果保存在同目录的 `profiles.json`。修改设置或模型参数时，管理器会保留上一次可读的 `.json.bak`。文件损坏后，管理器会暂停共享和自动同步。在“本机状态”中可以打开目录、恢复备份或重置指定文件。修复前的原件会另存为 `.json.damaged-…`。修复后请检查设置并重新启用家庭共享。

## 默认会扫描的模型目录

Hugging Face 缓存（`HF_HUB_CACHE`、`HF_HOME`、`~/.cache/huggingface/hub`）、llama.cpp 缓存（`LLAMA_CACHE`）、
LM Studio 的模型目录（`~/.lmstudio/models`、`~/.cache/lm-studio/models`），以及 `model_dirs` 和界面添加的目录。
支持 GGUF（含分片）和 MLX 文件夹；名字里带 dflash、eagle、draft 的会当作草稿模型，自动配到同系列的主模型上。

“模型目录”按首次发现的位置统计模型。多个目录指向相同文件时只计一次。可以暂停配置文件里的目录，或移除界面添加的目录。两种操作都保留磁盘文件和已保存的参数。如果操作会移除或替换正在使用的模型，请先卸载对应模型。外接磁盘重新连接后，点“重新检测”即可更新列表。

## 客户端怎么连

| 客户端 | 连接方式 |
| --- | --- |
| Open WebUI | 在“连接客户端”的 Open WebUI 卡片中点击“连接”，然后刷新 Open WebUI |
| OpenCode 2 | 在“连接客户端”的 OpenCode 卡片中点击“连接”，写入后在 OpenCode 的模型列表选择 Local Model Manager 下的模型 |
| 只支持 Ollama 的工具 | `http://127.0.0.1:11500`（`/api/tags`、`/api/chat`、`/api/generate`） |
| Anthropic 格式的工具 | `http://127.0.0.1:11500`（`/v1/messages`，引擎本身要支持） |
| 脚本、别的 harness | 管理接口 `/lmm/...`，见 [docs/API.md](docs/API.md) |

在“连接客户端”中，每个客户端都可以选择一次性写入，或直接开启“自动同步”。开启时立即应用，之后管理器在启动和重新检测时同步。关闭开关会保留已有连接。“已配置”表示本地配置与管理器一致。同步不启动推理模型。

### 家庭局域网

本机管理页面和管理 API 固定在回环地址。升级后即使原有 `config.toml` 写着 `bind = "0.0.0.0"`，也只提供本机访问。旧版进程仍会沿用原来的监听设置，请先退出它。

1. 在“连接客户端”打开“家庭局域网”，勾选允许家人使用的模型，点击“开启共享”。
2. 复制对应协议的地址和共享密钥，在家庭设备的客户端中填写。OpenAI 地址包含 `/v1`。客户端须能发送 Bearer 或 `x-api-key` 请求头。
3. 共享会监听本机所有私有 IPv4 地址，端口与本机网关相同。地址选择器仅切换显示的地址。只在可信家庭网络开启，HTTP 不加密，请勿将端口转发到互联网。
4. 取消勾选并保存后，设备无法再请求该模型。要停止全部共享，请关闭开关。重新开启时保留密钥。重新生成后，所有设备都需更新密钥。

家庭设备只能按网关模型 ID 请求明确共享的本地模型，按需加载与本机自动加载开关相互独立。支持内置 llama.cpp 和可离线启动的 splash，排除草稿模型、外部服务、自定义引擎和需要下载的模型。更换模型文件位置或引擎后请重新确认共享。

正在生成时，其他请求若需要卸载该模型，会收到 `409 model_busy`。请在生成结束后重试。只有本机用户可以确认强制卸载。关闭共享或更换密钥会拒绝后续请求，已开始的生成可继续完成。

### 上下文压缩阈值

在“连接客户端”中找到模型，填写开始压缩时的 token 数并点“保存”。管理器会同步到已开启自动同步的客户端。关闭自动加载后，列表仅显示已加载的模型。保存和同步无需启动推理，也不会改变引擎的上下文容量。

- Open WebUI 0.13 使用模型的 `compact_token_threshold`，并受全局压缩开关和上限约束。管理器保留全局设置和其他模型参数，变更时创建模型配置版本。已有的阈值会显示在输入框旁，保存后才纳入管理。缺少模型记录时，只有单用户管理员和来源明确的实例会自动创建基础模型记录。
- [OpenCode 的压缩规则](https://opencode.ai/docs/compaction/)使用输入窗口扣除预留量。管理器按 OpenCode 2.5 的规则换算每个模型的 `limit.input`，保留 `limit.context` 和全局 `compaction`。例如容量 51,200、目标 32,000 时，默认预留 16,000，OpenCode 输入窗口为 48,000。项目配置若覆盖预留量或关闭自动压缩，会改变实际行为。

界面显示当前可同步的上限。清空后保存可停止管理该模型的阈值。已开启同步的 OpenCode 会恢复默认输入窗口，Open WebUI 保留最后的值。两个客户端计算 token 的方式不同，触发压缩的轮次可能不同。

### Open WebUI

管理器自动查找本机 Open WebUI 0.13 的 SQLite 数据库，支持已初始化且开启持久化配置的实例。发现多个实例或使用自定义位置时，在 `config.toml` 顶层设置 `open_webui_db` 为 `webui.db` 的绝对路径，重启管理器。写入前会显示目标路径。首次连接会添加本机网关，启用网关鉴权时会将密钥保存到 Open WebUI 的连接设置。其他连接、聊天、记忆和模型设置保持原样。

自动同步维护网关地址和选定模型的压缩阈值。模型列表由 Open WebUI 自行获取，新增模型后刷新网页即可。若手动删除连接、停用连接或密钥不匹配，管理器会暂停自动写入。使用 Docker、远程部署或不支持的数据库时，请在 Open WebUI 的外部连接中手动添加 OpenAI 兼容地址。本机默认地址为 `http://127.0.0.1:11500/v1`。Docker 或其他设备通过家庭网络访问时，使用共享卡片上的 OpenAI 地址和共享密钥。

Open WebUI 可安装[会话模式过滤器](tools/open-webui/README.md)，按管理器连接自动覆盖当前和以后新增的模型。默认纯对话保留已启用的记忆功能。使用工具模式前需要连接机器并选择工作目录。若变更网关地址，还需调整过滤器的 `MANAGER_URLS`。

### OpenCode 2

管理器按当前网关地址、`/v1/models` 可用列表和已知上下文容量生成 [OpenCode 自定义服务商](https://opencode.ai/docs/providers/)。在 OpenCode 卡片中点击“连接”并确认后，写入[全局配置](https://opencode.ai/docs/config/) `~/.config/opencode/opencode.json` 的 `providers.lmm`。设置了绝对路径 `XDG_CONFIG_HOME` 时使用该目录。其他服务商和默认模型保持不变。在 OpenCode 的模型列表中或使用 `/models` 选择 `lmm/<模型 ID>`。

开启自动同步后，管理器会在模型列表、容量、压缩阈值或网关地址变化时更新配置。列表为空时保留上一次的配置。手动编辑过 `providers.lmm` 时，管理器暂停自动写入。未开启同步时可以点击“更新配置”。如果 OpenCode 仍显示旧列表，执行 `opencode reload` 或重启 OpenCode。管理器启用密钥时，请给 OpenCode 设置环境变量 `LMM_API_KEY`。配置中不会写入真实密钥。

遇到 JSONC、旧版配置、符号链接或已有其他同名服务商时，管理器会保留原文件。可以展开“查看配置”并复制需要的字段手动合并。要移除连接，先关闭自动同步，再从 OpenCode 配置中删除 `providers.lmm` 并重新加载配置。

## 接入新的推理引擎或 harness

三种方式，按需要选：

1. **新的推理程序**（比如 mlx_lm.server、vLLM、ik_llama.cpp）：写一个 TOML 描述文件放进配置目录的
   `engines/` 文件夹，或在界面“推理引擎”页粘贴保存。格式见 [docs/ENGINES.md](docs/ENGINES.md)。
2. **已经在别处运行的服务**：写进 `remote_servers`，或者让它监听 `probe_ports` 里的端口，会作为外部模型出现在网关里。
3. **想控制加载卸载的工具或 agent**：调用管理接口 `/lmm/...`。

## 遇到问题时

| 现象 | 处理方法 |
| --- | --- |
| 启动提示端口已占用 | 检查菜单栏里是否还有旧版管理器，或有独立运行的 `modeld`。退出旧实例后重试 |
| 看得到模型却无法加载 | 在“推理引擎”确认程序路径。检查磁盘是否已连接、模型是否有读取权限。在调参页查看预计内存和启动命令 |
| 家庭设备无法连接 | 确认设备在同一可信网络，使用共享卡片当前显示的私有 IPv4 地址。检查防火墙是否允许应用接收入站连接 |
| 返回 401 或 404 | 401 请检查共享密钥。404 请确认已保存共享选择，并使用网关返回的模型 ID |
| 返回 409 或 503 | 409 表示目标切换会中断生成，请稍后重试。503 请在本机检查引擎日志和内存状态 |
| 配置损坏 | 在“本机状态”恢复备份，或打开配置目录检查原件。确认重置后会另存损坏文件。修复后重新确认共享和同步设置 |

本机管理页面无需登录。请只在可信电脑运行，避免通过反向代理或端口转发对外公开本机管理入口。导入脚本、添加引擎和设置外部服务前，请确认来源和目标地址可信。选择外部服务时，请求会转发给该服务。提交问题时请隐去密钥、个人路径和对话内容。

## 开发

```bash
cargo test                                   # 单元测试
cargo clippy --all-targets -- -D warnings    # 零警告
cargo fmt
tools/smoke/run.sh                           # 用假引擎试一遍加载、对话、卸载
```

运行 `cargo build --locked -p modeld` 后，可用 `python3 tools/smoke/gateway.py` 在临时目录验证网关。加上 `--lan` 会短暂启动带密钥的家庭共享，请仅在可信网络使用。

许可证：MIT
