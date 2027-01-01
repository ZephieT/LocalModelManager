# 架构

本文给接手开发的人（或 Claude Code 会话）一张地图：每块代码负责什么、请求怎么走、改某个功能该去哪里。

## 总体

```
 Open WebUI / OpenCode / 脚本
                │  OpenAI、Anthropic、Ollama 接口
                ▼
 ┌──────────── lmm-core（一个进程）─────────────┐
 │ server.rs   网关 + /lmm 管理接口 + 内置界面  │
 │ manager.rs  模型目录、运行实例、加载/卸载    │
 │ events.rs   事件流：做了什么、为什么         │
 │ drain.rs    更新重启前：拒新请求、等旧回答   │
 │ requests.rs 请求记录表：用量、监控、测速     │
 │ sharing.rs  家庭共享授权和局域网监听         │
 │ network.rs  哪些地址能监听、能接受谁         │
 │ pairing.rs  配对码：生成、兑换、向对方兑换   │
 │ remote.rs   接收端外部服务目录和自动刷新     │
 │ clients.rs  模型能力和本机客户端同步         │
 │ engine.rs   引擎描述文件、拼命令、导入参数   │
 │ engine_updates.rs  引擎有没有新版本（联网）  │
 │ prompt_cache.rs  引擎提示缓存占的内存        │
 │ other_programs.rs  别的程序里的模型占多少    │
 │ process.rs  启动/健康检查/停止引擎进程       │
 │ job.rs      Windows：每个引擎一个作业对象    │
 │ tune.rs     测速、自动调参和历史（tune/）    │
 │ jobs.rs     测速和调参任务：进度、取消       │
 │ library.rs  模型库：能不能装下、上次使用     │
 │ detect/     硬件、模型文件、已运行的服务     │
 └───────────────┬──────────────────────────────┘
                 │ 本地模型按实例启动子进程，外部模型转发到已配置的服务
                 ▼
     llama-server / splash / 其他引擎（127.0.0.1:181xx）
```

- 外壳有两个，核心相同：
  - `crates/modeld`：无界面后台程序，`lmm_core::run()`，用浏览器打开 `http://127.0.0.1:11500/`
  - `app/src-tauri`：Tauri 2 桌面程序。启动时在进程内跑同一个核心；端口被占用时只复用版本及配置目录匹配的 modeld。窗口加载的是 `http://127.0.0.1:{port}/?shell=tauri`，所以界面只有一份（`ui/`）
- 界面是纯 HTML/CSS/JS，没有构建步骤，用 `include_str!` / `include_bytes!` 编进二进制

## 界面脚本

`ui/js/` 下是几个普通脚本（不是 ES 模块），`index.html` 按顺序加载，共用一个全局作用域：后加载的文件可以直接用前面文件里的函数和变量。加新文件时，要同时改 `index.html` 的 `<script>` 和 `server.rs` 的 `UI_SCRIPTS`，单元测试会检查两边顺序一致。

| 文件 | 内容 |
| --- | --- |
| `core.js` | `$`、`esc`、`gb` 和各种格式化、键盘和读屏支持（见“无障碍”）、页内对话框 `ask`、`api`、`toast`、主题、窗口拖动、共享状态 `status` / `models` / `current` |
| `motion.js` | 动效 `Motion`：按下的反馈、滑动的选中块、对话框从按钮里展开、卡片移动、运行条展开和收起、玻璃边缘的折射，读取 macOS 的「降低透明度」 |
| `events.js` | 事件流客户端：`connectEvents` 用 `fetch` 读 `/lmm/events`，断线后 1 秒起、最长 10 秒重连并带上 `Last-Event-ID`；`onEvent` 注册处理函数，`nextEvent` 等下一条符合条件的事件 |
| `models.js` | 路由 `route`、侧栏内存、`refreshStatus` 和顶部警告、`renderModels`、加载和卸载、搜索、重新检测 |
| `residency.js` | 卡片上的倒计时和钉住按钮，「本机状态」里的闲置卸载和等待时间 |
| `workbench.js` | 「模型」页的内容：正在运行的大卡片、其他已加载的、最近在用的卡片、全部模型的表格，以及它们要用的估算和速度 `facts` |
| `runbar.js` | 正在运行的模型的实时数字（`pollLive`），和底部的玻璃运行条 |
| `folders.js` | 「模型目录」 |
| `library.js` | 「模型库」：汇总、搜索、筛选和排序，能不能装下的说明，打开所在文件夹 |
| `drawer.js` | 模型抽屉：测试对话、调参表单和启动命令预览、日志 |
| `tune.js` | 抽屉里的「自动调参」：测速、调参进度和取消、结果对比表、历史 |
| `monitor.js` | 抽屉里的实时监控：统计块和图表，请求表格 `requestTable`（用量页也用） |
| `usage.js` | 「用量」：按天、模型和设备的合计，请求明细，记录保留多久和清空 |
| `connect.js` | 「连接客户端」：家庭共享、设备和访问记录、Open WebUI、OpenCode、Cindy |
| `engines.js` | 「推理引擎」、检查引擎更新、外部服务和添加引擎向导 |
| `desktop.js` | 「本机状态」里的「桌面应用」卡片：登录时自动启动、系统通知的开关，只在桌面程序里显示 |
| `update.js` | 「本机状态」的第一张卡片：检查更新，在桌面程序里下载、重启安装 |
| `system.js` | 「本机状态」：系统信息、多模型开关、配置修复 |
| `onboarding.js` | 首次使用引导：引擎、模型、试一下、连接客户端四步。只调用前面文件里的函数和已有接口，`tick` 每次刷新后调 `syncOnboarding` |
| `main.js` | 启动、按事件刷新和兜底轮询 `tick`，最后加载 |

只在文件顶层直接执行的代码（注册事件、`setInterval`、`route()`）才受加载顺序影响，它只能用当前文件和前面文件里定义的东西。函数体里的引用在运行时才查找，不受顺序限制。

`tools/ui-test/` 是界面回归测试（Node 自带的 `node:test` 加 jsdom）。`harness.mjs` 在临时配置目录里用 `tools/smoke` 的假引擎和小 GGUF 起一个真的 modeld，用 jsdom 打开页面，把 `fetch` 指向它，并收集页面的脚本错误。用例按界面分文件：`boot`（启动、各视图、搜索、主题）、`models`（加载、切换、卸载、抽屉、保存参数、测试对话、监控）、`views`（模型目录、向导、开关、后台断开）、`memory`（提示缓存单列、别的程序占用）、`embedding`（小嵌入模型的卡片、预览和说明）、`connect`（客户端、共享、压缩阈值、本机状态、配置修复、警告）、`usage`（合计、明细、筛选、翻页、清空、保留时间、重启后还在）、`engines`（添加引擎、外部服务、设置路径、测速、检查引擎更新）、`tune`（调参进度、取消、对比表、采用、历史、同时只跑一个）、`residency`（倒计时、`keep_alive`、钉住、全局设置）、`library`（模型库的估算说明、筛选、排序、焦点、打开文件夹、空列表）、`onboarding`（引导只在新安装时出现、每一步、跳过、稍后再说、接着上次、重新打开；`startModeld({ fresh: true })` 让 modeld 自己生成配置）、`update`（更新卡片的每一步，桌面外壳的命令是假的）、`desktop`（登录启动和通知的开关，桌面外壳的命令是假的）、`combined`（测速和调参碰上自动卸载、内存不足和退出）、`events`（事件流的协议和补发、页面按事件刷新、调参标签跟随模型状态、切换自动加载不丢编辑、退出不被事件流卡住）、`workbench`（模型多的时候的卡片和表格、排序、放不下和变慢的说明、展开一行、运行条、加载失败）、`a11y`（每个视图、抽屉标签和对话框的名称、标签和引用检查，焦点、方向键、Esc 和读屏播报）。

## 外观

按苹果的 Liquid Glass 设计规范来：内容是实底的、安静的，只有浮在内容上面的东西才是玻璃。

- **哪些是玻璃。** 侧栏、右上角的搜索和按钮、运行条、抽屉、对话框和底部提示，类名 `.glass`，大面板再加 `.sheet`。玻璃里面不再放玻璃。内容用 `.card`（一组内容）、`.inset`（组里的一块）和 `.field`（输入框）
- **颜色。** 都从 `style.css` 开头的变量取，浅色、深色各一套，两份深色的内容要一样。强调色只给一个页面里最主要的动作，状态色只表示状态，而且状态一定有文字。每个模型系列有一个色相（`hue()`，写在元素的 `--h` 上，配 `.hued`），只用来认系列和画数据
- **边距和对齐。** 距离只用 `:root` 里的几个值：`--edge`（页面两边）、`--pad`（卡片内边距）、`--gap`（卡片之间）、`--sec`（分组之间）、`--bar`（顶栏高度），抽屉里统一小一号。同一排卡片行数固定，缺的数据显示「–」，不要整行去掉。`tools/ui-test/layout.test.mjs` 在真的 Chrome 里逐页量这些距离，四种窗口大小、几种模型数量各一遍
- **拖动窗口。** `core.js` 的 `movesWindow` 决定按住哪里能拖：顶栏、侧栏、抽屉和引导的标题行里不是控件的地方。没有单独的拖动层，新控件用真的 `button`、`a`、`input` 就不会被当成空白
- **旧系统。** 最低要在 macOS 12 的 WebKit 里完整显示：不用 `light-dark()`；`oklch`、`color-mix`、滚动动画放进 `@supports`，不要靠“先写一行普通颜色”：带 `var()` 的第二行在旧 WebKit 里也会生效，然后变成无效值。边缘折射（`backdrop-filter` 里的 SVG 滤镜）只有 Chromium 支持，也就是 Windows 和 Chrome，Mac 上是同样的玻璃，只是边缘不弯
- **动效。** 都走 `motion.js`，只动 `transform`、`opacity` 和 `clip-path`，随时能打断，不让页面逻辑等动画。空闲时没有一直在动的东西。系统要求减少动态效果，或者 WebView 不支持时，直接到结果
- **设置。** 改了马上生效的用开关（`<input type="checkbox" class="switch">`），要点保存的用复选框

### 模型页和运行条

模型列表由 `boardHtml` 一次拼好，`morph` 只改变了的地方，所以焦点、选中的文字和动画不受刷新影响。每秒都变的数字不写进这段 HTML，只留一个带 `data-live` 的空位，由 `paintLive` 填，大卡片和运行条用的是同一份。

- 数据都来自现有接口：`/lmm/library` 的估算，`/lmm/usage` 近 30 天的速度和首字时间，`/lmm/requests` 最近的请求，`/lmm/models/{id}/monitor` 的实时数字。模型的专长这类接口里没有的东西不猜
- 最多 6 个模型时都显示成卡片，再多才有表格。「最近几次慢了」要有 13 次以上的请求，且最近 5 次比之前慢两成以上
- 运行条代表正在运行的聊天模型。它的大卡片在画面里时不出现，滚出去或切到别的页面才出现。有几个同时加载时，一直跟着第一个，直到它卸载
- 回答或加载时每秒读一次监控，空闲时 3 秒一次，窗口隐藏时不读
- macOS 的「降低透明度」WebKit 不告诉页面，由桌面程序的 `desktop_reduce_transparency` 读取，页面启动时和窗口回到前面时各问一次，在 `<html>` 上加 `.solid`

## 无障碍

目标是只用键盘，或者用 VoiceOver、讲述人都能完成所有操作（WCAG 2.1 AA）。公用的部分都在 `core.js`，新界面照下面做：

- **名称。** 每个控件都要有名称，只有占位文字不算。列表里重复的按钮用 `aria-label` 带上对象，例如「加载 xx」，必须包含按钮上显示的字。表头写 `scope`（用 `tableHead`），表格、图表（`role="img"`）和进度条写 `aria-label`，图表用一句话概括数字
- **对话框。** 盖住窗口的一层用 `openDialog(层, { close, home })` 打开，`closeDialog(层)` 关闭，不要自己监听 Esc 或切换 `hidden`。它管背景 `inert`、Tab 不出去、Esc 只关最上面一层、关闭后焦点回到打开它的按钮。用 `showModal()` 的 `<dialog>` 由浏览器管这些，内容用 `drawDialog` 换
- **重画。** 会定时刷新的列表用 `setHtml`，内容没变就不动；一定要重画时用 `keepFocus` 包起来，焦点会回到同一个控件（按 `id` 或 `data-*` 认），控件没了就去 `fallback`。同一页可能出现两次的东西用类名，不用 `id`
- **单选和标签页。** 容器写 `role="radiogroup"` 或 `tablist`，按钮写 `role="radio"` 或 `tab`，选中状态用 `markChosen` 设置。方向键、Home 和 End 已经统一处理，相当于点击
- **播报。** `toast` 会同时念出来，出错用 `toastError`（会打断正在念的内容）。画面上没有提示的变化用 `say`，一件事只说一次。每秒都变的数字不要放进 `role="status"`，进度用 `role="progressbar"`。写 `role="status"` 的文字用 `setText`
- **只在 `title` 里的说明。** 放在能聚焦的控件上：用键盘移过去会显示出来，读屏也会念。普通文字上的重要说明，加 `tabindex="0"`，或者用 `.sr-only` 再写一遍
- **输入法。** 自己处理 Esc、回车或方向键时先看 `composing(e)`，正在选字时不处理
- **样式。** 不要去掉焦点框。会裁剪内容的容器给焦点框留 4 像素。颜色不能是唯一的区别。动画、减少透明度、增强对比度和强制颜色的规则在 `style.css` 末尾
- 新视图在 `tools/ui-test/a11y.test.mjs` 里加一次 `check(page, …)`

## 客户端请求回放

`crates/modeld/tests/replay.rs` 在临时配置目录里起一个 modeld，用 `tools/smoke` 的假引擎（Python）和小 GGUF，把 `crates/modeld/tests/replay/*.json` 里的请求逐个发给网关。每个文件是一个客户端的一次请求：`client`、`source`（`captured` 开头的是在沙盒里从客户端程序实际录下来、去掉标识后的；其余写明按哪个客户端的代码或文档重建）、`request`（方法、路径、请求头、请求体，`{model}` 换成测试模型）和 `expect`（状态码、内容类型、响应里必须有的文字、JSON 指针对应的值、`engine` 里引擎实际收到的字段和不该收到的字段）。假引擎在环境变量 `LMM_REPLAY_RECORD` 指定的文件里记下收到的每个请求。

改网关时这些用例要一直能过。新客户端或新版本的请求，加一个 JSON 文件即可，不用改测试代码。只在 Unix 上运行（`cargo test -p modeld --test replay`）。

## 应用内更新

安装只在桌面外壳里做（`app/src-tauri/src/update.rs`，用 tauri-plugin-updater），页面通过 Tauri 命令 `update_*` 一步步触发，进度由页面查询 `update_state`，所以刷新页面不会丢。发版步骤和签名见 [RELEASE.md](RELEASE.md)。

- `updates.rs` 选出当前渠道的最新版本，桌面外壳再读那个 Release 的 `latest.json`。`plugins.updater.endpoints` 不为空时改读那个地址，只用来测试
- `drain.rs` 的 `Gate` 是推理路由外面的一道门。每个请求拿着一个 `Pass`，直到响应体发完或客户端断开，所以流式回答也算在内。更新时关门：新请求返回 503，等 `active` 归零；用户取消或等满 2 分钟就重新开门
- Mac 上先替换程序再停模型，替换失败时管理器照常工作。Windows 上安装包会结束程序，所以先停模型；装不上就把原来的版本重新启动
- 安装前写 `update.json`（从哪版到哪版），下次启动读完就删，用来告诉用户装上了没有

## 引擎更新检查

`engine_updates.rs` 只在用户点「检查引擎更新」时运行，查 `[releases]` 里写的 GitHub 仓库，同一个仓库只问一次，互不影响。描述文件可能来自别人，所以它只能给出 owner/repo，格式在保存时和每次查询前都检查，重定向只跟随到同一个服务器。和 `updates.rs` 一样用系统代理；转发给本机引擎的请求用另一个不走代理的客户端。结果不存盘，留在页面里，引擎换了版本就不再显示。测试用 `check_at` 换掉服务器地址，没有对应的设置项。

「查看发布页」在桌面程序里用默认浏览器打开，能打开的地址由 `app/src-tauri/capabilities/main.json` 限定为 GitHub 上各仓库的 `releases/tag/`。

## 托盘、通知和登录启动

都在桌面外壳里（`app/src-tauri/src/`）。窗口连着另外运行的 modeld 时，托盘只有“显示窗口”和退出，也不发通知。

- **托盘菜单**：`tray.rs` 是纯函数，由已加载的模型和最近用过的模型算出菜单有哪些项，单元测试都在这里；`menu.rs` 按它建原生菜单并处理点击。菜单跟着事件流更新（150 毫秒内合并一次），不轮询；内容没变就不动，变了也只换菜单里的项，不换菜单本身，免得用户正打开的菜单消失
- 菜单里的加载和卸载走 `Manager::load` 和 `unload_with_confirmation`，和页面按钮是同一条路，从不强制。模型正忙、被钉住、内存不够，或者应用正等着重启安装更新时，弹对话框说明，并给一个“打开窗口”
- “最近使用”来自请求记录（`RequestLog::last_used`），所以重启后还在。用户把请求记录设成不保留时，只有本次运行加载过的模型
- macOS 的菜单栏图标是单色模板图 `icons/tray-template.png`，由 `make_tray_icon.py` 画出；44 像素，按 22 点显示，不另备 @2x
- **系统通知**：`notify.rs` 读同一条事件流。窗口在最前面时不发；同一个模型反复失败时只说一次，安静满一分钟后再失败才会再说。从托盘加载的模型失败时改弹对话框，不受通知开关影响。通知里不放引擎的输出
- **登录启动**：`desktop.rs`。状态每次都问系统，不存进设置。登录项带 `--hidden`，窗口不显示、不加载模型；再次手动打开会显示窗口。每次启动时，已有的登录项不指向当前程序就改过来（设了 `LMM_CONFIG_DIR` 的测试副本不改）。从 dmg 里或未移动的下载副本运行时不能开启
- macOS 的登录项是 LaunchAgent。插件写好 plist 后，`as_app` 补上 `ProcessType = Interactive`：不写的话，launchd 会限制它和它启动的引擎的 CPU 和磁盘

已知限制：

- 通知插件在电脑上问不到系统的通知权限，所以卡片只提示去哪里打开。macOS 在第一条通知时询问，开启开关时会先发一条
- 用 `cargo build` 编出的开发版在 macOS 上以“终端”的名义发通知；Windows 的独立程序没有开始菜单快捷方式，通知可能不显示，安装版正常
- 用户在 macOS 系统设置的“允许在后台”里关掉登录项时，plist 还在，所以开关仍显示为开

`tools/smoke/desktop.py` 在 Linux 的虚拟屏幕上运行真的桌面程序，通过 D-Bus 读和点托盘菜单，检查通知、`--hidden` 和退出时停引擎，约半分钟。

## 事件流

`events.rs` 的 `Events` 在 `Manager.events` 上：`emit` 给事件编号、存进最近 512 条的环形缓冲并广播，`subscribe` 给进程内的订阅者（桌面程序的托盘菜单和系统通知直接用它，不走 HTTP），`resume` 在同一把锁里订阅并算出重连客户端漏掉的事件，所以补发和实时事件之间不漏也不重。事件 id 带启动标识，重启后旧 id 一律回 `resync`。`server.rs` 的 `events` 把它转成 SSE。`axum` 的平滑退出会等所有连接结束，而事件流不会自己结束，所以退出时 `lib.rs` 先调 `Events::close`。

后台每替用户做一个决定（加载、卸载及原因、失败、调参进度、设置变化），都要在发生处 `emit` 一条事件，事件类型和字段见 [API.md](API.md#事件流)。

界面收到会改变状态或模型列表的事件时，150 毫秒内合并刷新一次（`main.js` 的 `refreshSoon`）。事件流连着时 `tick` 每 10 秒兜底一次，只为内存读数、系统警告、卡片上的请求数和速度这类没有事件的状态；有模型在加载或正在处理请求时，以及事件流断开时，恢复每 3 秒。窗口隐藏时不刷新，回到前台时补一次。测速和调参的进度、引擎测试的结果按 `job_*` 事件读取，事件流断开时退回每秒查询。侧栏内存（每秒）、实时监控、日志、共享状态和访问记录仍是轮询，只在对应界面打开、窗口没有隐藏时运行。

## 模型目录

`detect/models.rs` 在一次遍历中生成目录报告和模型列表。按扫描顺序对文件去重，主模型和草稿分开计数。扫描结果再交给 `ids.rs` 的 `ModelIds::apply`：已固定的文件拿回自己的 ID，其他重名文件绕开它们改后缀，改名或挪动的文件换成新 ID 并把旧 ID 记为别名。`Manager::settle_ids` 同时固定新公开的 ID（共享、保存过设置、有测速记录、开着客户端同步），`commit_ids` 在目录真正替换后才保存。客户端传来的 ID 由 `Manager::resolve_id` 换成当前 ID，`checked_instance_for`、`serves_api`、`/v1/models/{id}` 和 `/api/show` 都先解析。界面新增的目录排在已有扫描来源之后。管理器缓存最近一次结果，打开“模型目录”时直接读取。

界面的目录增删和暂停设置分别保存在 `settings.json` 的 `folders.added` 和 `folders.paused` 中，保留原始 `config.toml`。变更与其他设置写入共用 `settings_lock`。先在阻塞线程扫描候选目录，再持有 `load_lock` 检查已加载模型的 ID 和路径。保存成功后才替换列表、重新关联外部服务，通知已开启同步的本机客户端。内置引擎单独设置程序路径只更新 `engine_paths`，不会生成覆盖内置引擎的用户描述文件。

`library.rs` 给「模型库」页读这份目录。每个模型用 `plan_within` 按已保存的参数拼一次启动命令（和加载走同一条路，预算换成“只有它一个”时的上限），再由 `judge` 判断是 `fits` 还是 `uncertain` 并给出原因。200 个模型在开发版里约 15 毫秒，所以没有缓存。整个读取在阻塞线程里进行，慢的外接磁盘不会拖住正在转发的回答。

## 远程客户端

`clients.rs` 从当前实例或启动计划生成 `ClientModel`，`reasoning.rs` 按 GGUF 模板和引擎参数识别选项。`sharing.rs` 保存用户授权的模型、引擎身份和设备授权。发现时重新检查授权，按请求时的实际容量和参数返回能力。`server.rs` 在同一套数据上提供 OpenAI、LiteLLM 和 Ollama 兼容查询。局域网聊天请求在加载锁内校验所选模型的推理选项，网关只重建已识别的参数。

`lan_guard` 为每次请求建立独立的 `PRINCIPAL` 与 `VISIT` 作用域。`sharing::approved` 在生成候选前后检查通用密钥或当前设备授权；缺少请求身份时拒绝。流式转发只将访问记录句柄交给 `Tracker`，以便在 HTTP 响应头发出后继续更新完成、失败和停止状态。仅本机可读最近 50 条记录。设备名称来自凭据，接口类型来自路径。

`server.rs` 在 `gateway` 中为本机和共享入口都挂上 `/variants/v1`，共享入口额外挂 `/opencode/v1`。前者供只有模型选择器的 Chat Completions 客户端使用，后者供 OpenCode 内置 LiteLLM 直连。`anthropic.rs` 为只有 OpenAI 接口的引擎（`mlx-lm`、KoboldCpp、外部 Ollama/LM Studio 等）提供 `/v1/messages` 协议桥接（含思考块、图片、工具调用和 SSE 转换）；`/v1/messages/count_tokens` 仅在目标模型已就绪且原生支持 Anthropic 时转发，未加载时由网关直接估算以避免误唤醒模型，转发时也不取 `RequestLease`，所以不算使用、不影响驻留时间；`HideUsage` 从聊天流里去掉只有网关要求的用量块；`/v1/responses` 的 `reasoning.effort` 也按 `reasoning.rs` 映射成模板参数。OpenCode 2.5.1 的[发现逻辑](https://github.com/anomalyco/opencode/blob/v2.5.1/packages/core/src/plugin/provider/litellm.ts)只识别一个上下文窗口和推理布尔值。`variant_catalog` 的 `max_input_tokens` 就是实际加载的容量，把每个可选档位列为 `模型ID:档位`。`variant_chat` 将后缀还原为待校验的 `reasoning_effort`，沿用 `checked_instance_for` 的授权和参数校验。档位不进入模型注册表、实例表或普通模型目录。

可选的 `tools/opencode/lmm-remote.js` 随应用编译，由本机管理接口导出。插件只使用 OpenCode 中当前连接的地址和凭据，定时读取共享端的 `/v1/model/info`，在目录变化时重载服务商。配置文件、凭据和其他服务商都由 OpenCode 管理。

接收端运行管理器时，`remote.rs` 只对已识别的管理器定时刷新 `/v1/models`。通过界面添加连接时，管理器把 `lmm_catalog` 标记保存在 `settings.json`。即使接收端启动时共享端离线，接收端也会继续重试。保存或删除连接后，旧请求不能覆盖新设置。目录更新复用未变化的外部实例，并通知已开启同步的客户端。接收端根据枚举值生成本地请求参数，忽略远端提供的任意请求体和程序配置。外部实例无法再次共享。

## 一次加载的流程

1. 界面调用 `POST /lmm/models/{id}/load`（`server.rs` → `Manager::load`）
2. `Manager::effective_params`：保存的参数（`profiles.json`）+ 这次请求的覆盖值
3. `Manager::plan_launch`：选引擎、配草稿模型（`resolve_draft`）、按引擎描述文件拼出命令（`engine::build_launch`），估算内存
4. 在加载锁内检查待卸载实例、参数和内存预算。要换掉的模型被钉住时返回 409 `model_pinned`，忙时返回 409 `model_busy`，超过预算返回 409 `not_enough_memory`。预检通过后才停止待替换实例。Mac 的内存读数会比引擎退出晚约一秒，所以停过引擎后，`settle_memory` 先等它跟上，再按可用内存定提示缓存的大小
5. `process.rs` 启动子进程，轮询 `health_path`；加载中和就绪后日志里出现 `fatal_logs` 时都标为失败并停止进程（行首是 warning 的不算）。引擎输出里不是 UTF-8 的字节会被替换，不会让读日志的任务停下

停止引擎时先对整个进程组发 Ctrl+C，超时后强制结束。引擎本身退出后，同组里还没退出的子进程（例如启动器拉起的服务进程）再等 3 秒，然后强制结束。引擎自己崩溃退出时，同组残留的子进程会立即结束。

Windows 上每个引擎有自己的作业对象（`job.rs`）。引擎以挂起状态创建，放进作业对象后才开始运行，所以它启动的所有进程都在里面。引擎没有控制台（`CREATE_NO_WINDOW`），Ctrl+C 和 Ctrl+Break 都送不到，停止分两种：

- 描述文件写了 `[http_stop]` 的引擎：先发退出请求，最多等 8 秒让它自己退出，子进程再等 3 秒，剩下的强制结束。请求没被接受（没就绪、卡死、版本不支持）时立即强制结束
- 其他引擎（包括 llama.cpp，它没有退出接口，也没有需要保存的数据）：直接结束整个作业对象

`stop` 等作业对象里没有进程了才返回，这时内存和端口已经放出来，可以加载下一个模型。引擎崩溃时，残留的子进程随作业对象一起结束。
6. 就绪后，网关按请求里的 `model` 字段转发到对应端口（`Manager::instance_for`；`auto_load = true` 时会自动加载）

网关在加载锁内取得 `RequestLease`，等待模型就绪前即保护该实例。流式输出任务持有它直到结束或连接取消。释放时更新最后使用时间，闲置清理与自动切换共用同一把锁。

驻留规则在 `manager/residency.rs`：每个实例的 `Residency` 记着谁加载的、谁用过、请求要求留多久，`limit` 按[接口说明](API.md#驻留时间)里的顺序算出时限。`idle_sweeper` 每秒看一次有没有到期的，到期才拿加载锁，拿到后再核对一遍。钉住的模型存在 `settings.json`，`others_by_lru` 把它们排在最后，`check_pinned` 在停掉任何模型之前拦下。换模型遇到忙时，`checked_instance_for` 放开加载锁等待，空闲或超时后重新走一遍检查（包括共享授权）。请求字段的读取、不带内容的 Ollama 请求和 409 响应在 `server/residency.rs`，Ollama 嵌入接口在 `server/embed.rs`。加载前停哪些模型、留哪些，由 `manager/side.rs` 的 `arrange` 一处决定，预览、加载和换模型等待都用它，所以预览说的和实际做的一致。它给小嵌入模型单留一个位置，规则见[接口说明](API.md#嵌入模型的位置)。家庭设备触发的加载和切换不会要求共享端改写本机客户端配置。接收端通过定时查询获取共享目录的变化。

## 参数的三种来源

调参页“当前参数”卡片显示的值来自：

| 来源 | 代码 | 何时用 |
| --- | --- | --- |
| 运行中 | `server.rs` `running_view`：解析实例进程的命令行 | 模型状态是 Ready 或 Loading |
| 已保存 / 启动脚本 / 自动 | `effective_view`：`plan_launch` 拼出的命令再解析回来 | 没在运行时。优先级：保存的值 > 记住的启动脚本（`Manager::script_values`，每次加载重新读）> 自动值。脚本里表单没有的参数（额外参数）和草稿模型也会带上，除非保存的设置里有自己的 |
| 导入 | `POST /lmm/models/{id}/import` → `engine::import_command` | 用户从脚本、粘贴文本或进程导入；只填表单，不保存 |

`engine::params_from_args` 是 `build_launch` 的反函数，靠引擎描述文件里的 `args`、`aliases`、`import_ignore` 识别参数。`split_shell` 是一个够用的 shell 解析器：变量、`${N:-默认}`、`$(dirname "$0")`、`. 配置文件`、续行。读不出的变量进 `unresolved`，不会当成值。

## 请求记录

`requests.rs` 的 `RequestLog`（`Manager.requests`）是用量和监控共用的一张表，测速和调参的结果也写一份，存在配置目录的 `requests.db`（SQLite，用已有的 `rusqlite`）。一行是一次请求：时间、来源（`origin` 为 `local` 或 `lan`，设备 ID 和当时的名称）、模型 ID、引擎、接口、路径、是否流式、状态码、结果、token 数、首字时间、耗时、读提示和生成速度。**不存提示词、回答、引擎的报错原文和 IP 地址**：报错原文可能引用对话内容，只在内存里留最近 200 条给监控显示。

- **写入**：`Monitor::recording` 创建的监控在请求结束时（`Tracker::close`）写一行。网关自己拒绝的请求（409 忙或被钉住、503 内存不够或加载失败、400 模型不支持的推理档位）由 `requests::refused` 写，状态码就是返回给客户端的那个；404、模型对不上的和格式有误的请求不记，不带内容、只加载模型的 Ollama 请求也不记。`/v1/messages/count_tokens` 只是数 token，不记，也不进监控的合计
- **线程**：连接只由一个专门的线程持有，写和读都排进同一个队列。所以 `add` 不等硬盘，读取总能看到之前写入的行，同时结束的请求合并成一次写盘。退出时 `finish` 等队列写完，最多 3 秒
- **模型 ID**：按请求时的稳定 ID 存。有过记录的模型和共享过的一样会固定 ID（`Manager::settle_ids`），文件改名后，查询用 `aliases_of` 把旧 ID 的行一起算上
- **保留**：请求默认保留 90 天，最多 100,000 行（约 20 MB），先删最旧的。可在「用量」页改（`PUT /lmm/requests`），0 表示退出时清空。这个设置和记录存在同一个文件里，不放 settings.json：否则 settings.json 损坏、或旧版本保存时丢掉它不认识的字段，都会退回默认值并删掉更早的记录。启动、改设置、每写 1,000 行或每 6 小时清理一次
- **删除**：开着 `secure_delete`，删掉的行会被覆盖；清空时还会压缩文件，并删除以前改名留下的损坏文件
- **出错时**：文件损坏就改名为 `requests.db.damaged-…` 再建新的；打不开就只存在内存里，`retention.saved` 为 false。两种情况都不影响推理

### 测速和调参

测速和每组调参测完后，`tune::log_rows` 也往这张表各写一行（中位数），`run_id` 是历史记录的 ID，接口上用 `GET /lmm/requests?kind=tune&run_id=…` 读。参数、引擎版本、峰值内存这类属于“一次试跑”而不是“一次请求”的内容在 `tune-history.json`，「自动调参」页的历史读的是它。

`kind` 为 `bench`（测速）或 `tune`（试跑）的行不进用量和监控，不按天数清理，只保留最新 5,000 行，用户清空请求记录时也会留下。要改表结构时在 `MIGRATIONS` 末尾加一项；已经发布过的迁移不要改，只加表和带默认值的列，旧版本才能继续用这个文件。

## 实时监控

`monitor.rs`：每个实例有一个 `Monitor`。网关转发时（`server.rs` 的 `forward`、`ollama_chat`）用 `Tracker` 记一次请求：
首字时间、token 数（优先用引擎回报的 `usage` 和 llama.cpp 的 `timings`，没有就按流式片段数估）、生成和读提示速度、
出错、客户端中途断开。中途断开时引擎不报输入 token，就按请求文字长度估一个（`approx_prompt`；英文约 4 个字符一个 token，中文等约每字 0.6 个）。
`sampler` 每 2 秒用 sysinfo 量一次引擎进程及其子进程的内存和 CPU。内存是进程实际占着的物理内存：macOS 上取
`phys_footprint` 和常驻内存中较大的一个，Linux 上是常驻内存。两者之差（Linux 上是 `RssFile`）记为 `mapped_bytes`：
llama.cpp 默认把模型文件映射进内存，这部分是真占着内存的，但活动监视器把它算在“已缓存文件”里，不算在进程的“内存”列，
所以那一列会比本程序显示的少这么多。引擎描述文件写了 `maps_model_file = true`（llama.cpp）时，还会用 mincore(2)
直接问系统模型文件（含分片和草稿）有多少页在内存里，比进程常驻内存多就用它：Apple Silicon 上 GPU 直接读映射的文件，
这些页有时不算进进程的常驻内存，刚加载时会显示得很小。侧栏内存条的悬停提示保留了模型占用、估算值、映射部分和预算。

Windows 上，`monitor/vram.rs` 每轮采样在一次 PDH 查询里同时读取 `\GPU Process Memory(*)\Dedicated Usage` 和 `\GPU Process Memory(*)\Shared Usage`，先按 PID 合并多张显卡的计数，再按内存采样使用的进程树汇总；连续两轮出现 1 GiB 以上共享显存且专用显存达到 1 GiB 时触发 `vram_spilled` 告警与诊断，共享显存回落到 768 MiB 以下才解除。专用显存的剩余量还放得下这部分时不算溢出：那是引擎有意和显卡共用的内存，比如留在 CPU 上的层。计数器缺失时保留空值，图表在缺口处断开。
Windows 加载预览由 `detect/gpu.rs` 通过 DXGI 读取本地显存预算并记录适配器 LUID，再结合 PDH `\GPU Adapter Memory(*)\Dedicated Usage` 扣除其他程序已占用的专用显存（同时扣回本次切换将卸载的托管模型显存），优先在权重放得下时给出缩减上下文建议 `suggested_ctx`，放不下时给出按层卸载建议 `suggested_layers`。在 Windows 独显上，当模型权重装得下专用显存且未手动指定部分 GPU 层数时，`engine::fit_with_weights` 也会同步受专用显存预算约束，避免自动上下文直接溢入共享显存。Apple 芯片的 Mac 沿用统一内存的统计方式。

请求进入网关时，`monitor::analyze_prompt` 会把系统提示、工具定义、对话历史和图片数拆成 `PromptAnatomy`（不保留任何正文内容，结构化计数随 `requests.db` 迁移写入），供实时监控展示输入构成并在 `/lmm/models/{id}/monitor` 中输出 `diagnostics`（`vram_spilled`、`heavy_tools`、`cache_miss`、`context_near_full`）。

窗口可见时，侧栏每秒从 `/lmm/memory` 读取整机已用物理内存和总量。macOS 通过 `host_statistics64` 统计匿名页减去可清除页，
再加上固定页和压缩器实际占用的页。其他平台读取 `sysinfo` 的 `used_memory()`。模型文件缓存不额外叠加到整机读数上。

「最近请求」从请求记录里读，所以包含上次加载时的请求，模型没加载时也能看。合计（`totals`）和 `last` 只算这次加载。

不流式的回答是一整段到达的，从外面分不出读提示和生成各花了多久，所以生成速度只用引擎自己报的：先看响应里的 `timings`，没有时（llama.cpp 的 Anthropic 和 Responses 接口）从引擎日志里找 token 数对得上的 `eval time = … tokens per second` 行（`logged_speed`），日志晚到时最多等半秒。都没有就是 null，不拿整段耗时去除，否则短回答会低很多；界面上用悬停提示给出含读提示的整段平均。

请求统计认得 OpenAI Chat Completions、Responses API（Open WebUI 用的 `/v1/responses`：`response.*.delta` 事件和
`response.completed` 里的 `usage`）、Anthropic Messages、Ollama 和 llama.cpp 的 `timings`。引擎回报的 `usage` 优先于
`timings`（`prompt_n` 不含缓存命中的部分）。输入 token 一律含缓存命中的部分（Anthropic 的 `cache_read_input_tokens` 会加进来），命中数单独记在 `cached_tokens`，算读提示速度时扣掉。

引擎报告的上下文长度先问 llama.cpp 的 `/props`，没有再从 `/v1/models` 里找（`server.rs` 的 `context_from_model_list`，
不认 `n_ctx_train` 这类模型上限字段）。

进行中的请求（`Monitor::live`）：`Tracker` 开始时登记，结束时移除，流式片段到达时更新 token 数和时间，
所以长请求在结束前就能看到生成速度。读提示的进度从开始后新增的引擎日志里找 llama.cpp 的
`prompt processing ... progress = ` 行（`prompt_progress`）。日志不分请求，所以只给最早的那个请求。

换页风险提示 `model_paged_out` 只用于驻留峰值达到 1 GiB 的映射文件。驻留量不足峰值的六成时直接提示。
文件页也可能刚被换出就被读回，因此还有第二个判断条件。流式请求首字后已过 5 秒，最近速度不超过 1 tok/s，
引擎进程在生成阶段连续两个采样间隔各读盘至少 512 MiB/s。这条提示在请求结束或读盘恢复后消失。
读盘量来自引擎进程的累计计数，无法逐页归因。采样失败不会把模型驻留量当成零。

## 测速和自动调参

`tune.rs` 是调参流程，`tune/bench.rs` 是一次测量（预热、多次请求、中位数、峰值内存），`tune/history.rs` 是历史，`tune/api.rs` 是接口。任务由 `jobs.rs` 的 `start_measuring` 启动：同一时间只有一个，带取消标志，任务崩溃时也会标为失败，不会一直占着位置。

- 贪心地一次只改一个参数，好过当前最好的一组才留下。判断好坏在 `Goal::better`：至少 2%，并且超过两组各自的波动（各次与中位数距离的中位数）
- 每组先按同样的内存预算算出启动命令，和已测过的相同就跳过。所以填了引擎默认值、或引擎不支持那个参数时不会白测一次
- 上下文没固定时，第一组自动得到的长度会用在后面每一组，否则 KV 类型之类的参数会改变自动上下文，比的就不是同一件事
- 取消时先停测量，再按正常流程停引擎，已测完的组照样写进结果和历史。取消在拿到加载锁之前也有效；启动引擎和登记之间没有等待点，不会漏停
- 进度放在 `Job.detail`，每进一步发一条 `job_progress`；界面收到事件后重新读任务
- 峰值内存在单独的任务里采样，读进程列表不会耽误计时。算法用 `monitor::sample_process`，和监控一致
- 历史按稳定的模型 ID 存。有记录的模型 ID 会被固定（`settle_ids`），改名后通过别名找到旧记录。读写都只经过 `history::append` 和 `history::list`，以后要并入统一的请求记录存储，只改这两个函数

## 内存估算

`engine::build_launch` 对主模型、实际选用的草稿与视觉投影、KV 缓存求和，预留 8% 运行开销。
引擎另有提示缓存时（`prompt_cache.rs`），再加上它的上限；默认值放不下就由管理器调小，规则见 [ENGINES.md](ENGINES.md#提示缓存)。
自动上下文另留 1 GiB。设置进程内存上限后，占用估算按上限计算，启动所需预算至少为未封顶估算的一半。预览、加载和自动调参都通过 `LaunchSpec::required_bytes` 判断。自动调参的每次试跑和“添加引擎”的测试启动不在模型列表里，但和加载一样在加载锁内检查剩余预算，只用已加载模型留下的预算。它们运行期间占用的内存记在 `Manager::reserved` 里，加载、预览和别的试跑都会扣掉这部分（默认大小的提示缓存除外，几个测试请求填不满它）；它们不能被卸载来腾地方，因此放不下别的模型时，`NotEnoughMemory.reserved_bytes` 说明是它们占着。试跑本来放得下、中途因为别的模型或程序放不下时，等几次仍不行就提前结束调参，不把它当成参数的问题。
别的程序里的模型由 `other_programs.rs` 识别：每次预览、加载和读取状态时扫描进程（3 秒内复用），按 `engines/inference-programs.toml` 和已安装引擎的程序认出 Ollama、LM Studio 等，子进程算在最外层的程序名下，本程序启动的引擎和没人管的引擎不重复算。只算占 1 GiB 以上的进程，较小的窗口和空闲服务和其他应用一样由预算之外的内存承担。`Manager::admission` 把这部分从配置预算里扣掉，再按系统压力取较小值，加载、预览、调参试跑和引擎测试都用它。`memory_budget` 和对客户端公布的容量不受影响。
可用内存统一按总内存减去已用计算（Mac 上已用是 App 内存、联动内存和压缩内存之和，和活动监视器一致），侧栏、「本机状态」、加载警告和顶部提示用的都是这个数。Apple 芯片上，系统报告内存压力警告或严重压力时，可用内存加受管理进程停止后能收回的内存（Mac 上映射的模型文件加载后被 GPU 锁定、算在已用里，所以一并计入；其他系统上它们属于文件缓存，已在可用内存中，不重复计入），再扣除 1 GiB，作为临时预算上限。单模型模式在警告级别切换时，原模型会先退出，沿用配置预算。严重压力下切换仍受限。客户端公布的容量不随压力读数来回变化。
系统可以回收缓存，预估也无法覆盖所有计算缓冲区的峰值。

GGUF 同时给出每层的 KV 头数和滑动窗口标记时，按层分组求和，分别使用全局层和窗口层的 K/V 维度。
窗口缓存还要容纳物理批次。单槽、1,024 窗口、1,152 物理批次时，实测分配 2,304 个窗口位置。
具体对齐、缓存和临时缓冲区大小取决于引擎版本。

## 引擎不会比管理器活得久

`orphans.rs`。管理器（app 或 modeld）意外结束时，引擎不能留下来占着内存：

1. **跟着管理器一起退出**：macOS 和 Linux 上，每个引擎启动时另外起一个很小的 shell 监视进程（`WATCHER_SCRIPT`，
   自己一个进程组，忽略 Ctrl+C 和挂断），每秒看一次管理器还在不在；不在了就对引擎的进程组发 Ctrl+C，10 秒后强制结束，
   引擎结束时它自己也退出。所以 `kill -9`、崩溃也不会留下引擎。Windows 上每个引擎的作业对象
   都设了 `KILL_ON_JOB_CLOSE`，唯一的句柄在管理器手里，管理器一退出系统就关掉它、结束里面的进程
2. **记录**：配置目录里的 `running.json` 记下当前运行的引擎（pid、启动时间、程序、端口）和管理器自己的 pid、启动时间，
   每次加载、卸载后更新，正常退出时删除。新的管理器启动时（`Manager::new`，在扫描之前）对每条记录：
   写它的管理器还在运行就不动；否则 pid 还在、启动时间对得上（防止 pid 被别的进程重用）、程序对得上的，就停掉。
   停了的显示 10 分钟 `stale_engines_stopped`
3. **提示**：每 10 秒找一次是已安装引擎的程序、父进程已经不在、又不是本程序在管的进程，报 `stray_engine`，带内存。
   界面上有“停止它”按钮，按了才停，停之前服务端会再确认一次。用 python 之类共用解释器的引擎（splash）要命令行里
   有它的启动脚本才算

app 还会在收到 SIGTERM、SIGHUP、SIGINT 时和从托盘退出一样先卸载模型；正在进行的测速和调参同时取消，已测完的结果会存进历史。卸载是同时进行的（每个最多 15 秒），
退出前最多等 30 秒。app 的日志另外写到配置目录的 `logs/app.log`（超过 5 MB 时把旧的改名为 `app.log.1`），
包括启动、退出原因和崩溃信息，程序意外重启后可以在这里查原因。

## 改什么去哪里

| 想做的事 | 改哪里 |
| --- | --- |
| 支持新的推理引擎 | 只写 `engines/*.toml`（格式见 [ENGINES.md](ENGINES.md)），通常不用改 Rust |
| 新参数、默认值、自动规则 | 对应引擎的 TOML：`[[params]]`、`auto`、`memory_limit` |
| 共享模型能力与推理参数 | `clients.rs`、`reasoning.rs`、`sharing.rs`、`server.rs` |
| 共享监听的网络、配对码 | `network.rs`、`pairing.rs`、`sharing.rs`，界面在 `ui/js/connect.js` 和 `engines.js` |
| 接收端目录刷新和客户端配置 | `remote.rs`、`manager.rs`、`opencode.rs`、`open_webui.rs`、`cindy.rs` |
| OpenCode 直连插件 | [插件源码](../tools/opencode/lmm-remote.js) 和 [客户端联调](../tools/smoke/opencode_remote.py) |
| 新的客户端接口 | `server.rs` 的 `gateway` 路由 |
| 管理接口 | `server.rs` 的 `/lmm` 路由，同时更新 [API.md](API.md) |
| 模型扫描、草稿模型配对 | `detect/models.rs`、`detect/gguf.rs` |
| 自动卸载、钉住、换模型等待 | `manager/residency.rs`、`server/residency.rs`、`ui/js/residency.js` |
| 嵌入模型和聊天模型同时驻留 | `manager/side.rs`、`ui/js/residency.js` 的 `embeddingSlotText`；怎么启动嵌入模型写在引擎 TOML 的 `[embedding]` |
| 内存估算 | `engine::kv_cache_bytes`、`engine::estimate_bytes`、引擎 TOML 的 `memory_limit` |
| 识别别的推理程序 | `engines/inference-programs.toml`，规则表达不了的改 `other_programs.rs` |
| Windows 停止引擎 | `job.rs`、`process.rs` 的 `stop`；引擎的退出接口写在 TOML 的 `[http_stop]` |
| Windows 防火墙提示 | `firewall.rs`、`ui/js/connect.js` 的 `firewallNote` |
| 测速和自动调参 | `tune.rs`、`tune/`、`jobs.rs`、`ui/js/tune.js` |
| 用量统计、请求记录的字段和保留规则 | `requests.rs`、`ui/js/usage.js` |
| 界面 | `ui/index.html`、`ui/js/*.js`、`ui/style.css`；回归测试在 `tools/ui-test/` |
| 窗口、托盘、毛玻璃、权限 | `app/src-tauri/src/lib.rs`、`tauri.conf.json`、`capabilities/main.json` |
| 图标 | `app/src-tauri/icons/make_icon.py` 生成全部尺寸；`ui/logo.png` 是侧栏用的小图 |

## 配置和数据文件

下表列出管理器的本机文件。各平台的默认路径见[配置文件](../README.md#配置文件)，可用 `LMM_CONFIG_DIR` 指定其他目录。

配置格式有自己的版本号 `config::CONFIG_SCHEMA_VERSION`（和接口版本 `API_VERSION`、程序版本分开）。新生成的 config.toml 和每次保存的 settings.json 写入 `schema_version`，没有这个字段的是 1.1 及以前写的（版本 1）。规则：

- 读取时忽略不认识的字段，任何版本都能读别的版本写的文件。只加字段，不改已有字段的含义
- settings.json 和 profiles.json 保存时保留不认识的字段（`extra`），所以“新版 → 旧版 → 新版”之间，只要旧版是 1.2 以后的，新版写的设置不会丢。1.1 保存时会丢掉它不认识的字段
- profiles.json 这类以模型 ID 为键的文件不加顶层版本字段，否则旧版会把它当成一个模型
- 程序从不改写已有的 config.toml
- 读到比自己新的版本时照常读取，保存时保留更高的版本号，`/lmm/status` 的 `config_schema.newer` 为 true，「本机状态」里提示一句

`tools/smoke/upgrade.sh` 用真的旧版 modeld（默认自动构建 v1.1.1）走一遍“旧版写配置 → 当前版本读写 → 旧版再启动 → 模拟更新版本的文件”。`crates/lmm-core/tests/fixtures/config-1.1/` 是 1.1.1 写出的配置目录（路径和密钥换成了占位符），单元测试检查当前版本能读并原样保存。

界面偏好（主题、局域网迁移提示是否已显示、首次使用引导）保存在 settings.json 的 `ui` 里，不再只放在网页的 localStorage：WebView 的存储跟着安装身份（bundle id）走，换 id 或重装会丢（1.2 换 id 时由 `identity.rs` 把旧存储复制过来）。页面仍把主题缓存在 localStorage，首屏不闪；状态返回后以管理器保存的为准，旧页面只在 localStorage 里的主题会保存一次。

首次使用引导的状态是 `ui.onboarding`。`load_config` 生成 config.toml 时，如果配置目录里也没有 settings.json 等任何一个程序写的文件，就先把它存成 `pending`；用户走完或跳过引导后变成 `done`。没有这个字段的是引导出现之前就装好的，界面不会自动弹出。只删掉 config.toml 不算新安装。引导走到第几步只记在网页的 localStorage 里，丢了就从第一步开始。

| 文件 | 内容 | 谁写 |
| --- | --- | --- |
| `config.toml` | 端口、模型目录、引擎路径、远程服务 | 用户手改；第一次运行生成 |
| `settings.json` | 界面里改的设置：`schema_version`、界面偏好 `ui`、允许多模型、驻留设置和钉住的模型（`residency`）、`auto_load`、向导设的引擎程序路径（`engine_paths`）、界面加的外部服务（`remote_servers`）、每个模型记住的启动脚本（`launch_scripts`）。会覆盖 config.toml 里的同名项 | app |
| `opencode-sync.json`、`open-webui-sync.json`、`cindy-sync.json` | 开启同步时记录确认过的目标路径和网关地址。OpenCode 和 Cindy 保存上次生成的服务商配置和是否包含共享模型的标记。Open WebUI 记录上次同步的阈值与推理选项。记录不含访问密钥 | app，关闭对应开关时移除 |
| `cindy-entries.json` | 管理器上次写进每个 Cindy 数据库的服务商，用来分辨用户改没改过；以及更新、移除之前备份下来的改过的条目，每个数据库最近 5 份。损坏时改名留存并重新开始 | 管理器自己，写 Cindy 之前和之后 |
| `profiles.json` | 每个模型保存的参数 | app，用户点“保存”或“采用这组参数”时 |
| `engines/*.toml` | 用户自己的引擎描述文件，`id` 相同会覆盖内置的 | 用户或界面“推理引擎”页 |
| `sharing.json` | 共享开关、Tailscale 和 IPv6 开关、授权模型、实际文件与内置引擎路径、设备名称与模型范围及随机 256 位设备密钥的 SHA-256 摘要 | 本机确认后保存 |
| `sharing.key` | 共享端的独立 256 位密钥。Unix 文件权限为 0600，Windows 使用当前用户的 DPAPI 保护 | 首次启用或重新生成 |
| `model-ids.json` | 已公开的模型 ID 固定在哪个文件上，以及改名、挪动后的旧 ID 别名（`ids.rs`）。旧版本不读它 | 管理器自己，扫描后 |
| `tune-history.json` | 每个模型最近 30 次测速和调参的结果。损坏时改名留存并重新开始，不影响其他功能。旧版本不读它 | 管理器自己，测完后 |
| `requests.db` | 请求记录（见上文），权限 0600。旧版本不读它 | 管理器自己，每次请求结束后 |
| `running.json` | 当前运行的引擎，用来在意外退出后清理（见上文） | 管理器自己，正常退出时删除 |
| `update.json` | 正在安装的更新是从哪版到哪版，下次启动时读完就删 | app |
| `logs/app.log` | app 的日志 | app |

## 安全

- 本机路由仅在 `127.0.0.1` 注册，`api_key` 仅控制本机推理。旧版 `bind` 只用于提示迁移。
- `sharing.rs` 每五秒核对可监听的地址：总是包括私有 IPv4，打开开关后加上 Tailscale 和私有 IPv6。各地址使用单独的推理路由和共享密钥，复用同一管理器。请求按实际连接来源做检查。Windows 上，`firewall.rs` 用 `INetFwMgr::IsPortAllowed` 只读查询防火墙是否放行本程序，结果在 `/lmm/sharing` 的 `firewall` 里；收到过局域网里其他设备的请求就算放行。程序从不添加或修改防火墙规则。模型文件和内置引擎身份必须与授权记录一致。
- `network.rs` 决定地址属于哪个网络。每个监听只属于一个网络，只接受同一网络的来源，所以打开一个开关不会放宽另一个。100.64.0.0/10 也是运营商和其他 VPN 会用的地址段，只看地址不够：Linux 和 Windows 上网卡名必须是 Tailscale 的，macOS 上网卡必须同时有 Tailscale 的 IPv6 地址，运营商网段里的邻居会被拒绝。私有 IPv6 只用隧道以外网卡上 `fd` 开头的地址，来源要在同一 /64。Windows 上 sysinfo 不列出没有物理地址的网卡，Tailscale 网卡另外用 `GetAdaptersAddresses` 读取
- `POST /pair` 不经过 `lan_guard` 的密钥检查，由 `pair_guard` 检查来源网络并拒绝所有带 `Origin` 的请求。`Pairing` 只在内存里保存配对码的摘要，用常量时间比较；配对码先作废再添加设备，全程持有同一把锁。日志、访问记录、`sharing.json` 和状态接口都不含配对码和密钥。交换本身和之后带密钥的请求一样不加密，加密由 Tailscale 负责
- 网关转发用的 HTTP 客户端不跟随重定向，否则被连接的服务可以让请求打到本机的管理接口
- 设置写入、模型参数写入和客户端同步分别串行化。已验证的旧 JSON 保存为 `.json.bak`，新内容通过同目录临时文件原子替换。损坏的配置须在本机修复，原件保存在带唯一后缀的 `.json.damaged-…` 文件中。
- `/lmm` 管理接口拒绝跨源请求，写操作要求 `Content-Type: application/json`，防止网页偷偷加载模型
- Tauri 权限只开放给 `127.0.0.1` / `localhost` 上的页面，可拖动窗口、最大化、设置主题、打开文件选择框，以及用默认浏览器打开公开仓库的版本发布页，以及触发应用内更新。更新命令不接受地址或文件参数，只能安装用内置公钥验过签名、版本更新的包
- 向导的“试启动”会运行用户填的程序，所以和其他写操作一样只接受本程序页面发来的 JSON 请求；测试进程用完就停
- 通过界面添加外部服务时，接收端将密钥明文保存在 `settings.json`。使用 OpenCode 直连插件时，凭据由 OpenCode 保存。导出的插件不包含用户凭据。
