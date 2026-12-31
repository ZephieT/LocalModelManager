# 开发说明（给接手的人和 Claude Code）

先读 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 了解代码结构，[docs/ROADMAP.md](docs/ROADMAP.md) 了解已知问题和后续计划，[docs/ENGINES.md](docs/ENGINES.md) 了解引擎描述文件。

## 仓库

这个仓库是公开的，日常开发、分支、PR 和发版都在这里进行。提交、文档、截图和日志里写的内容任何人都能看到，所以：

- 不提交个人姓名、私人邮箱、本机用户名、主机名、本机路径、设备序列号、真实 IP 和任何密钥或 token
- 提交前确认 git 的作者信息不带本机用户名或主机名（例如 `user@机器名.local` 这类默认邮箱）
- 示例地址用 `192.168.1.x`、`<模型目录>` 这类占位写法
- 真机测试的原始记录、交接笔记等内部材料放在仓库外面，不提交进来

## 常用命令

```bash
cargo test --workspace                       # 工作区单元测试，含客户端请求回放（crates/modeld/tests/replay，要 python3）
cargo clippy --all-targets -- -D warnings    # CI 要求零警告
cargo fmt                                    # 格式见 rustfmt.toml（行宽 140）
for f in ui/js/*.js; do node --check $f; done # 界面脚本语法检查
(cd tools/ui-test && npm ci && npm test)     # 界面回归测试，先 cargo build -p modeld
cargo check -p local-model-manager-app       # 桌面外壳；Linux 上要 webkit2gtk，macOS/Windows 直接可用
cargo run -p modeld                          # 无界面运行，浏览器开 http://127.0.0.1:11500/
cd app/src-tauri && cargo tauri build --bundles app,dmg   # 打包（只能在 Mac 上）
```

改了应用内更新或桌面外壳的退出流程就跑 `tools/smoke/updater.py`：它在 Linux 上用临时密钥把真的桌面程序更新一遍，约 1 分钟。

改了托盘、系统通知、登录启动或退出流程就跑 `tools/smoke/desktop.py`：它在 Linux 的虚拟屏幕上运行真的桌面程序，约半分钟，先 `cargo build -p local-model-manager-app`。

改了配置文件格式就跑 `tools/smoke/upgrade.sh`：它用真的 v1.1.1 modeld 检查升级再降级后配置还能用（第一次会构建旧版本，之后有缓存）。

不用真模型也能测加载流程：`tools/smoke/run.sh` 用一个假引擎（Python 写的，模拟 OpenAI 和 Anthropic 接口）和一个 4 KB 的小 GGUF，在临时配置目录里启动 modeld（端口 11599），脚本开头有 `curl` 示例。不要用开发机上的真实配置目录做实验。

界面回归测试在 `tools/ui-test/`：每个测试文件用同一个假引擎在临时配置目录里起一个 modeld，用 jsdom 打开它提供的页面，点按钮、读 DOM，页面上有任何脚本错误就算失败。改了界面就跑一遍，新功能顺手加一个用例。测试只看页面上显示的内容和接口返回，不依赖脚本怎么分文件。

## 约定

- **引擎不写死在代码里。** 新引擎、新参数优先改 `engines/*.toml`；只有描述文件表达不了的才改 Rust，并在 [docs/ENGINES.md](docs/ENGINES.md) 记下新字段
- **不硬编码任何人的路径。** 用户的模型目录、启动脚本位置都靠检测、`config.toml` 或导入，代码和文档里不出现某台电脑上的具体路径或文件夹名
- **界面文字用简体中文**，口语、完整句子；接口返回的 `message` 用英文，稳定的 `code` 给客户端判断
- **内存一律按 GiB（1024³）算和显示**，和系统活动监视器一致
- **默认一次只加载一个模型**（`max_loaded_models = 1`），不到 1.5 GiB 的嵌入模型另有一个位置。多模型模式能用但有已知问题，见 ROADMAP
- **导入参数只填表单，不保存。** 保存永远由用户在界面上点
- 改了管理接口就更新 [docs/API.md](docs/API.md)；用户能看到的变化写进 [CHANGELOG.md](CHANGELOG.md)
- 提交信息用英文，一行概括，正文写为什么

## CI

- `CI`（`.github/workflows/ci.yml`）在推送到 `main` 和每个 PR 上运行
- `Windows x64`（`.github/workflows/windows.yml`）只能手动触发，用来打 Windows 安装包和独立程序
- 改动尽量攒在一个分支、一个 PR 里，少触发构建。会触发构建的推送或手动运行，先告诉用户会跑几次

## 在真机上测试

云端环境没有 Apple 芯片，也没有用户的推理引擎和模型。真机测试的做法：

1. 在 PR 说明里写清改了什么、要测什么、要记录哪些数字
2. 由 Mac 或 Windows 上的 Claude Code 会话拉对应分支、打包、按清单测，结果写在它自己的测试报告目录里（不进仓库）
   - 大部分项目由 `tools/smoke/device_test.py` 自动测：编译后运行一次，约 15 分钟，结果是一页 `~/lmm-device-test/result.md`。它在配置副本和单独的端口上跑，测完核对原件没变并恢复已装的 app。新功能需要真机验证时，优先往里加一项
3. 测试时**不要点“保存”、不要改用户的启动脚本**，只读取和核对

macOS 的屏幕录制和辅助功能权限没开时，窗口拖动、窗口磨砂背景随主题变化这两项只能由人手动试。

## 发版

只在用户明确要求时发版（包括预发行版）。

1. 改 `Cargo.toml` 的 `workspace.package.version` 和 `app/src-tauri/tauri.conf.json` 的 `version`，再更新 `Cargo.lock`
2. 在 CHANGELOG 里写这一版
3. 在 Mac 上 `RUSTFLAGS="--remap-path-prefix=$HOME=/build" cargo tauri build --bundles app,dmg`（去掉程序里带用户名的路径），dmg 在 `target/release/bundle/dmg/`；Windows 安装包和独立程序用 `Windows x64` workflow 打
4. 要开放应用内更新时，在存有签名私钥的 Mac 上跑 `tools/release/update_manifest.py`，生成更新包和 `latest.json`。私钥不离开那台 Mac，见 [docs/RELEASE.md](docs/RELEASE.md)
5. 发布前检查安装包、二进制文件、截图和说明里没有个人信息（见上面“仓库”一节）
6. 建 Release（tag `vX.Y.Z`，预发行版勾选 Pre-release），附上每个安装包和它的 `.sha256`，以及第 4 步的文件。现在只有 ad-hoc 签名，说明里要写第一次打开的方法
