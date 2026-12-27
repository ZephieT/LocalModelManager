# 发版和应用内更新

只在用户明确要求时发版。版本号、更新日志和发布前的检查见 [CLAUDE.md](../CLAUDE.md#发版)，这里写签名密钥和更新清单。

## 应用内更新怎么工作

1. 用户在「本机状态」点「检查更新」。程序查 GitHub Releases，正式版只看正式版，预发布版也看更新的预发布版（`crates/lmm-core/src/updates.rs`）
2. 这个 Release 附有 `latest.json` 时，可以在应用里下载。没有时只给发布页链接。**所以某一版要不要开放应用内更新，由附不附 `latest.json` 决定**
3. 下载后用 `tauri.conf.json` 里的公钥校验签名。签名里写着版本号，和 `latest.json` 说的不一致就拒绝，旧包不能冒充新版
4. 用户确认后，网关不再接新请求（返回 503，`error.code = "updating"`），等正在进行的回答结束，再停模型、替换程序、重启

`plugins.updater.pubkey` 为空时整个功能关闭，界面只给发布页链接。Windows 独立程序、直接从 dmg 里打开的 Mac 应用、连着另一个 modeld 的窗口也不能自己更新。

第一个带公钥的版本要用户手动安装，从它之后的版本才能在应用里更新。

## 签名密钥

私钥只在维护者的 Mac 上，另有一份维护者自己保管的备份。不进仓库、不进 CI、不上传到云端。**私钥或密码丢了，已经装出去的版本就再也收不到应用内更新**，只能让所有人手动装一个带新公钥的版本。

### 生成（只做一次，由维护者本人在终端里做）

```bash
mkdir -p ~/.tauri && chmod 700 ~/.tauri
cargo tauri signer generate -w ~/.tauri/local-model-manager.key
```

它会要求输入两次密码。用密码管理器生成一个长密码，不要留空。得到两个文件：

- `~/.tauri/local-model-manager.key`：私钥，已用密码加密
- `~/.tauri/local-model-manager.key.pub`：公钥，可以公开

再把密码存进登录钥匙串，签名脚本会从那里读（会再要求输入一次刚才的密码）：

```bash
security add-generic-password -a "$USER" -s local-model-manager-update-key -T "" -w
```

`-T ""` 让系统在每次读取时都弹窗问你。不加的话，这台 Mac 上任何程序都能悄悄读出密码。签名时点“允许”，不要点“始终允许”。

不想存的话跳过这一步，每次签名时再输入。

### 备份（生成当天做）

把 `local-model-manager.key` 和密码一起存进密码管理器，或把文件放进加密的 U 盘、密码另记一处。然后核对备份能用：把备份的私钥另存成一个临时文件，签一个随便的文件，不报错就行。

```bash
echo test > /tmp/lmm-key-check
cargo tauri signer sign -f <备份的私钥> /tmp/lmm-key-check && rm /tmp/lmm-key-check*
```

核对完，删掉刚才另存的那份临时私钥。

### 填公钥

正式公钥已经填好，密钥编号 `04A7AE9D9C1B2304`，在 `app/src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`。**发出带它的版本后不要再换**：装着旧公钥的版本会拒绝用新私钥签的包。

真要换的话，把新的 `local-model-manager.key.pub` 整行内容填进去，随代码提交，再让所有人手动安装一次。

## 每次发版

Windows 包仍由 `Windows x64` workflow 打，不需要私钥。下载到 Mac 之后再签名。

1. 在标签提交上打 Mac 包。前面的参数把程序里带用户名的源码路径换掉，签名脚本也会检查：

   ```bash
   RUSTFLAGS="--remap-path-prefix=$HOME=/build" cargo tauri build --bundles app,dmg
   ```
2. 下载 Windows 安装包，核对 `.sha256`。再核对打包那次运行用的就是标签提交，签名脚本看不出安装包来自哪个提交：`gh run view <运行编号> --json headSha,conclusion`
3. 生成更新包和清单：

   ```bash
   tools/release/update_manifest.py \
     --mac "target/release/bundle/macos/Local Model Manager.app" \
     --windows win/Local.Model.Manager_<版本>_x64-setup.exe --out dist
   ```

   脚本会检查版本号、标识、公钥是否和这次打的包一致，不一致就停。`dist/` 里得到 `Local.Model.Manager_<版本>_aarch64.app.tar.gz`、它的 `.sha256` 和 `latest.json`
4. 建 Release 时，把这三个文件和原来的安装包一起附上。文件名不能改，`latest.json` 里写着下载地址
5. 发布后，用装着上一版的电脑点一次「检查更新」，走完一遍

只想给一个平台开放应用内更新，就只传那个平台的参数。这一版不开放，就不附 `latest.json`。发现更新有问题时，从 Release 里删掉 `latest.json`，应用内更新马上停止，发布页不受影响。

## 测试

- `tools/smoke/updater.py`：在 Linux 上用临时密钥把真的桌面程序更新一遍，从检查到重启，约 1 分钟
- `tools/release/try_update.py`：在 Mac 上用临时密钥试一遍真的 `.app` 替换。用单独的标识、配置目录和端口，不碰已安装的应用。需要人在窗口里点几下
- `tools/ui-test/update.test.mjs`：更新卡片在每一步显示什么

## 应用标识

1.2 起标识是 `dev.localmodelmanager.desktop`，1.1.1 及以前是 `dev.localmodelmanager.app`。**不要再改**：macOS 的权限、WebView 的存储、单实例检查都按它区分。

- 配置目录和标识无关，设置、密钥、共享都不受影响
- 1.1 的主题只存在 WebView 里。第一次用新标识启动时，`app/src-tauri/src/identity.rs` 把旧的 WebView 存储复制过来，页面再把主题存进 settings.json。旧目录不删，退回旧版还能用
- Windows 安装包的卸载条目、安装目录和快捷方式按产品名区分，不按标识，所以升级不会多出一条。注册表里的厂商名取自标识的第二段，新旧相同，不要另外设置 `bundle.publisher`，否则找不到原来的安装位置
