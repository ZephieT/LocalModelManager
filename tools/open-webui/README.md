# Open WebUI 会话模式

Open WebUI 列出模型时，根据模型所属的 OpenAI 兼容连接添加会话模式。默认匹配管理器的 `http://127.0.0.1:11500/v1` 和 `http://localhost:11500/v1`。同一连接新增的模型刷新列表后自动生效，其他连接和直连管理器的客户端沿用原有行为。

## 使用

在输入框下方点击模型名称旁的调节按钮，打开“会话模式”。选择会按模型保存，下一次聊天仍会沿用。选择“默认”会恢复纯对话。

- **纯对话**移除记住的终端连接。未主动选择其他工具、技能、联网搜索、媒体生成或代码执行时，只保留 Open WebUI 已授权的内置记忆工具。记忆开关、自动召回和后台整理继续由 Open WebUI 管理。
- **工具模式**要求连接机器并在“工作目录”中选择文件夹。新会话可以使用明确配置的项目文件夹。续聊会核对会话保存的机器、目录和终端实际目录。重连后目录已变化时，需要重新选择。临时会话没有持久化的目录可供核对，建议用保存的会话操作文件。

工作目录决定相对路径的起点。终端仍按原有权限处理绝对路径和上级目录。过滤器不改变全局工具输出上限，历史记录中的大段工具结果仍可能占满上下文。

## 安装与更新

会话模式过滤器已在 Open WebUI 0.13.5 验证，需单独安装。仅需同步模型推理选项和压缩阈值时，可直接使用[管理器的本机同步](../../README.md#open-webui)。使用[双管理器连接](../../README.md#接收端也运行管理器)时，Open WebUI 连接接收端的本机网关。

1. 在 Open WebUI 的函数管理中创建或更新 ID 为 `lmm_chat_mode` 的过滤器，粘贴 [chat_mode.py](chat_mode.py) 并启用。保持全局开关关闭。若使用其他管理器地址，调整脚本顶部的 `MANAGER_URLS`。
2. 如果曾按模型手动安装，从这些模型的 `meta.filterIds` 中移除 `lmm_chat_mode`，从 `params.model_controls` 中移除 `lmm_mode`，保留其他字段。连接匹配时会自动补上这两项。
3. 在 Open WebUI 的 Python 环境中，从仓库根目录应用[模型列表补丁](models.patch)。先确认预检成功，再应用。

```sh
webui_dir="$(python -c 'import importlib.util; print(next(iter(importlib.util.find_spec("open_webui").submodule_search_locations)))')"
patch --dry-run -d "$webui_dir" -p1 < tools/open-webui/models.patch
patch -d "$webui_dir" -p1 < tools/open-webui/models.patch
```

4. 重启 Open WebUI 并刷新页面。检查管理器模型的会话模式和工具模式的工作目录提示。升级 Open WebUI 可能覆盖补丁，升级后需要核对这两项。

停用过滤器后刷新模型列表即可停止自动应用。要撤销补丁，在相同环境中运行 `patch -R -d "$webui_dir" -p1 < tools/open-webui/models.patch` 并重启 Open WebUI。
