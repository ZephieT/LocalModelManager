# Liquid Glass 界面原型

只用来选样子，不是应用的一部分，选定以后会删掉。页面是真的 `ui/`，叠了一层样式和动效，数据全是编的。

```bash
node prototypes/liquid-glass/build.mjs
python3 -m http.server -d prototypes/liquid-glass/dist 4300   # 打开 http://127.0.0.1:4300/
```

第一轮选定了“舞台”：内容是实心的，悬浮的侧栏、工具栏和底部运行条才是玻璃。没选的“克制”和“通透”在提交 067f8d3 里。

## 第二轮：模型卡

上一版的彩色封面占了大半张卡，却不说明任何事。这一轮让画面就是数据：

- **内存格** `cells`：模型内存上限分成 48 格，模型占几格就填几格。深色是文件，浅色是估算的额外开销
- **大字牌** `type`：参数量用大字，笔画粗细是量化位数，色条是占上限的比例
- **系列卡** `family`：同一系列的几份放进一张卡，用同一把尺比大小和速度

一直显示：名字、格式和量化、能力、占用、放不放得下、速度、状态、钉住和共享的标记。右上角“…”里：端口、引擎、草稿、文件大小、上次使用，以及钉住、调参、监控。倒计时写在状态那一行，当前模型的写在运行条上。

颜色只表示系列，同一系列永远同色。状态都有文字，不单靠颜色。没有用任何厂商的标志。

## 数据从哪来

| 卡片上的 | 现在有没有 |
| --- | --- |
| 名字、格式、量化、文件大小、视觉、嵌入、草稿、钉住、状态、端口、倒计时 | `GET /lmm/models` |
| 内存上限 | `GET /lmm/status` 的 `memory.budget_bytes` |
| 速度、上次使用 | `GET /lmm/usage` 的 `by_model`（`gen_tps`、`last_ms`），请求记录保留多久就有多久 |
| 思考档位、是否共享 | `GET /lmm/sharing` 的 `capabilities` 和 `models` |
| 加载后占多少内存 | **列表里没有**，只能逐个调 `POST /lmm/models/{id}/preview`，要加进列表 |
| 系列、参数量 | **没有单独的字段**，GGUF 可能带 `size_label`，其余从名字里认，认不出时卡片退回显示量化 |

## 依据

苹果的 HIG（Materials、Color、Motion）和 Adopting Liquid Glass 读的是全文，WWDC25 的 219、356、310 读的是讲稿摘要。

| 苹果的说法 | 原型里的做法 |
| --- | --- |
| 玻璃只用在导航和控件这一层，不用在内容上，不要玻璃叠玻璃 | 卡片是实心的，“…”菜单和运行条是玻璃 |
| 颜色留给内容，玻璃上少用，可以用在状态上 | 运行条只染一点当前模型的颜色，从占用环那里透出来 |
| 按下时鼓起、从内部发亮，光会传到旁边的玻璃 | `motion.js` 的 press |
| 菜单和面板从触发它的控件里长出来 | “…”菜单、监控面板 |
| 触控板和鼠标下反馈要更克制，常用操作少加动效 | 悬停只有淡淡的光，换页 0.26 秒 |
| 降低透明度、提高对比度、减弱动态效果 | `.solid`、`prefers-contrast`、`.still` |

## 技术限制

- 边缘折射靠 `backdrop-filter: url(#…)`，只有 Chromium（WebView2）支持，WebKit 的 bug 245510 还没修。Mac 上只有模糊、提亮和边缘高光
- WebKit 没有 `prefers-reduced-transparency`，要由外壳读系统设置再告诉页面
- 给滚动区域加 `mask-image` 会让里面的 `backdrop-filter` 看不到外面的背景
- 原型用了 `light-dark()`，正式做时要给老系统写回退
- 窗口层面的原生玻璃（`NSGlassEffectView`，window-vibrancy 0.8、macOS 26 起）在 macOS 27 的打包程序里有崩溃报告（tauri-apps/window-vibrancy#229），没有用
