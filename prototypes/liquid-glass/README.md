# Liquid Glass 三个方向的原型

只用来选方向，不是应用的一部分，选定以后会删掉。页面是真的 `ui/`，叠了一层样式和动效，数据全是编的。

```bash
node prototypes/liquid-glass/build.mjs
python3 -m http.server -d prototypes/liquid-glass/dist 4300   # 打开 http://127.0.0.1:4300/
```

- **A 克制**：内容全部实心，只有工具栏、浮动面板和提示是玻璃，侧栏贴边
- **B 舞台**：模型是彩色封面，当前模型收进底部一条悬浮的玻璃运行条
- **C 通透**：窗口画一张壁纸，所有卡片都是玻璃

## 依据

苹果的 HIG（Materials、Color、Motion）、Adopting Liquid Glass，以及 WWDC25 的 219、356、310。

| 苹果的说法 | 原型里的做法 | 不符合的地方 |
| --- | --- | --- |
| 玻璃只用在导航和控件这一层，不用在内容上 | A、B 的内容没有玻璃 | C 的卡片是玻璃 |
| 不要玻璃叠玻璃 | 面板里的分组只用填充色 | C 的工具栏会压在玻璃卡片上 |
| 大多数控件不上色，颜色留给内容 | 「加载」不再是一排蓝按钮 | |
| 按下时鼓起、从内部发亮，光会传到旁边的玻璃 | `motion.js` 的 press | |
| 菜单和面板从触发它的控件里长出来 | 监控面板从按钮展开，关闭时缩回去 | |
| 触控板和鼠标下反馈要更克制，常用操作少加动效 | 悬停只有淡淡的光，换页 0.26 秒 | |
| 降低透明度、提高对比度、减弱动态效果 | `.solid`、`prefers-contrast`、`.still` | |

macOS 27 把侧栏改成了贴边，悬浮侧栏是 macOS 26 的样子。A 用贴边，B、C 用悬浮。

## 技术限制

- 边缘折射靠 `backdrop-filter: url(#…)`，只有 Chromium（WebView2）支持，WebKit 的 bug 245510 还没修。Mac 上只有模糊、提亮和边缘高光
- WebKit 没有 `prefers-reduced-transparency`，要由外壳读系统设置再告诉页面
- 给滚动区域加 `mask-image` 会让里面的 `backdrop-filter` 看不到外面的背景
- 窗口层面的原生玻璃（`NSGlassEffectView`，window-vibrancy 0.8、macOS 26 起）在 macOS 27 的打包程序里有崩溃报告（tauri-apps/window-vibrancy#229），这一轮没有用
