<div align="center">

<p><img src="assets/banner.webp" width="100%" alt="DeskGlaze 琉璃桌面，湖面壁纸上的透明顶栏与悬浮 Dock"></p>

**用 Dock 和顶栏定制 Windows 10 / 11 桌面，也可以保留系统任务栏。**

[**下载 DeskGlaze**](https://github.com/perfree/deskglaze/releases/latest) · [CNB 国内镜像](https://cnb.cool/deskglaze/deskglaze/-/releases) · [English](README.en.md)

[快速上手](#快速上手) · [常用设置](#常用设置) · [插件](#插件) · [更新与备份](#更新与备份) · [源码构建](#从源码构建)

</div>

## 界面预览

右键点击 Dock 或顶栏的空白处，打开「DeskGlaze 设置 → 外观」。卡片会用你的壁纸和 Dock 图标展示效果。**鼠标悬停预览，单击才会应用。**

### 布局

macOS 布局把 Dock 放在底部中央，Ubuntu 把它移到左侧，给文档多留一点高度。想看每个窗口的标题，可以选「经典任务栏」。切换布局时会保留固定的应用。

![浅色模式下，鼠标依次划过 macOS、Windows、Ubuntu 等布局，预览顶栏、任务栏和 Dock 的位置](assets/layout-zh.gif)

### 整套风格

「分离磁贴」给每个图标单独加一块底板，「底座」让整排图标立在玻璃台上。内置 **23 套风格、12 套配色**。从「悬浮岛」开始的 8 套风格会保留当前配色。

![浅色模式下，鼠标划过分离磁贴、底座、悬浮岛、霓虹等风格，Dock 图标依次弹起](assets/style-zh.gif)

在「外观 → 整套风格」下方的「我的方案」里，可以保存三套设置，包括布局、风格、固定的应用和启用的插件。试新搭配前先存一套，随时可以切回来。

## 快速上手

1. 在 **Windows 11 或 Windows 10 22H2** 上，从 [GitHub Releases](https://github.com/perfree/deskglaze/releases/latest) 或 [CNB 国内镜像](https://cnb.cool/deskglaze/deskglaze/-/releases) 下载。推荐安装包 `setup.exe`，x64 和 ARM 通用，装好后直接看第 3 步。想免安装就下载压缩包，大多数电脑选 `x64.zip`，Windows on ARM 设备选 `arm64.zip`。
2. 用压缩包时**完整解压**，保留同目录的 `恢复系统任务栏.cmd`，双击 `deskglaze.exe`。
3. 初次启动保留 Windows 任务栏并显示 Dock。跟随「使用引导」预览布局和风格，点击桌面标记了解功能。首次引导的「常用设置」默认勾选「登录时自动启动」和「允许控制管理员窗口」，可以分别取消。最后确认后才会应用。跳过或关闭会放弃向导中尚未应用的选择。切换语言和在完整设置中修改选项会立即生效。

在「DeskGlaze 设置 → 关于」可以重新打开引导或查看新功能。引导中可用方向键前后切换，按 `Esc` 跳过。打开完整设置或插件商店后，点「继续引导」返回。在设置中，部分修改过的选项旁会出现回转箭头，点击即可恢复该项默认值。

| 想做什么 | 操作 |
| --- | --- |
| 保留 Windows 任务栏 | 在「外观 → 布局」选「系统任务栏」，Dock 会叠在系统任务栏上方。没有这个预设时，在「系统 → 常规」关闭「隐藏系统任务栏」 |
| 找到某项设置 | 在设置窗口按 `Ctrl+F`，输入名称或拼音。界面支持简体中文和英文，可在「系统 → 常规」切换 |
| 登录时启动 | 在「系统 → 常规」开启「登录时自动启动」 |
| 让任务管理器等管理员窗口也有神奇效果 | 在首次引导中保留「允许控制管理员窗口」，或在「系统 → 动画 → 神奇效果」点击「启动管理员助手」，按 Windows 提示确认 |
| 退出并恢复任务栏 | 右键点击 Dock 或顶栏空白处，选择「退出并恢复系统任务栏」 |
| **任务栏没有恢复** | 双击 `恢复系统任务栏.cmd`，或在程序目录的 PowerShell 中运行 `.\deskglaze.exe --restore` |

> 本文和动图对应 `main` 分支。「系统任务栏」布局、窗口切换器和 WebDAV 备份需要 [v0.2.6](https://github.com/perfree/deskglaze/releases/tag/v0.2.6) 或更新的版本。

## 常用设置

| 入口 | 可以做什么 |
| --- | --- |
| Dock | 拖入应用、文件夹或网址快捷方式来固定。拖到另一个图标上停一下可合成分组。悬停查看窗口预览，支持系统媒体控制的应用还能直接暂停、切歌 |
| Dock → 行为 | 调整放大倍率，设置滚轮切换同一应用的窗口，或让 Dock 在窗口最大化、全屏或遮挡它时收起 |
| 顶栏 → 模块位置 | 把开始按钮、任务图标、托盘、时钟和插件拖到左、中、右侧，或隐藏不需要的模块 |
| 顶栏 → 操作 | 把「双击空白处」设为「任务管理器」，双击 DeskGlaze 顶栏或底部任务栏的空白处即可打开 |
| 插件 → 灵动岛 | 关闭「显示倒计时和秒表」可隐藏展开面板里的计时按钮。已启动的计时继续运行 |
| 系统 → 常规 | 开启双击桌面空白处显示或隐藏图标。关闭此功能或退出时恢复原状，异常退出时由守护进程恢复 |
| 应用面板 | 在网格、列表、全屏、开始菜单、分栏、紧凑列表和聚焦搜索之间切换。用 `wx`、`weixin` 或「微信」搜索，也可以把应用、文件和文件夹放进同一分组 |
| 窗口切换 | 开启实验性的 `Alt+Tab` 卡片切换器，调整卡片大小和行列数。默认关闭，可在全屏应用中交还给 Windows |
| 外观 → 材质与边缘 | 调整玻璃、透明度、阴影方向和距离。液态玻璃保留系统模糊、高光和 Dock 边缘的壁纸折射 |
| 系统 → 动画 | 调整动画速度，开关窗口最小化和还原时的「神奇效果」、拖动时的晃动效果 |
| 系统 → 显示器 | 连接多台显示器时，分别开关每块屏的顶栏和 Dock，指定托盘、灵动岛和通知出现在哪一块屏上 |

**只用 Dock** 时，可在「顶栏」关闭「显示顶栏」，再到「Dock → 显示内容」开启「没有顶栏时显示托盘和插件」。同一页也可以让 Dock 只列出当前虚拟桌面的窗口。

**控制中心**可调整 Wi-Fi、蓝牙、亮度、音量和输出设备。点开资源监视可以按 CPU 或内存占用查看应用，确认后结束任务。

**通知中心**按应用整理通知。读取系统通知需要 Windows 的通知访问权限。启用「用 Dock 样式显示通知」后，DeskGlaze 会暂时关闭相应应用的系统横幅，关闭该选项或退出时恢复。

<details>
<summary>快捷键、触发角和 config.ini 示例</summary>

在「设置 → 快捷键」中，可以让单按 `Win` 打开应用面板，`Win+D` 等组合键仍然可用。也可以双击 `Ctrl`、`Alt` 或 `Shift` 打开指定样式的面板，或把控制中心、任务视图等操作分配给屏幕四角。

在「系统 → 常规 → 编辑配置文件」中添加以下几行，保存后点击「重新载入」。

```ini
hotkey=ctrl+alt+t|wt.exe
hotkey=ctrl+alt+f|:apps:6
hotkey=ctrl+alt+m|:monitor
```

这三组快捷键分别打开 Windows 终端、聚焦搜索和资源监视。`:apps:6` 只影响这一次打开。其他目标包括 `:settings`、`:control`、`:calendar`、`:notes` 和 `:plugin:插件ID`。

</details>

## 插件

主程序不预装插件。在「设置 → 插件 → 插件商店」搜索天气、歌词、待办、灵动岛等插件。**安装后回到「插件」页手动启用**，也可以在这里配置和更新。会运行脚本的插件具有当前用户的权限，请确认来源可信。

[官方灵动岛](https://github.com/perfree/deskglaze-island)和[环轨灵动岛](https://github.com/perfree/deskglaze-island-orbit)均从插件商店安装。默认空闲时只留一条细线。想常驻显示时，请在插件设置里打开「平常也显示」。每款岛可以设计自己的收起态、页签和右键菜单。切换岛会保留其他插件的活动、顺序和屏蔽设置。页签放不下时，点「…」可打开全部活动。

- **灵动岛**可以显示音乐、歌词、计时器和下载进度。开启「同时显示几个活动」后，收起时也能并排查看。
- **桌面小组件**拖动时会互相吸附。按住 `Alt` 拖动可暂时取消吸附，按住 `Ctrl` 点选多个组件后可右键对齐或等距排列。
- **小组件外观**　在「桌面小组件」插件 1.1.0 中，右键打开「管理小组件」，可以分别调节每个组件的材质、底色不透明度和模糊度，也可以选「纸张」或「无底板」。桌面层的液态玻璃保留背景模糊与高光，避免把从上方经过的窗口映进来。

<details>
<summary>写一个显示 CPU 和内存占用的顶栏插件</summary>

新建 `%APPDATA%\DeskGlaze\plugins\my-stats\plugin.ini`，用 UTF-8 保存以下内容，然后在「设置 → 插件」点「重新载入」并启用它。

```ini
name=系统监视
icon=E9D9
text=CPU {cpu}%  RAM {mem}%
every=2
menu=任务管理器 | open=taskmgr.exe
```

更多例子见[桌面时钟](examples/plugins/desk-clock)、[应用搜索](examples/plugins/js-search)、[和 Dock 图标互动](examples/plugins/dock-paw)、[主题](examples/plugins/theme-paper)和[图标包](examples/plugins/icon-pack)。

</details>

**[插件开发手册](https://github.com/perfree/deskglaze-plugins/blob/main/docs/writing.md)** · [English](https://github.com/perfree/deskglaze-plugins/blob/main/docs/writing.en.md)　从第一个插件开始，按需查阅灵动岛、原生接口、桌面图层、托盘插槽、调试与发布。

欢迎到[插件仓库](https://github.com/perfree/deskglaze-plugins)分享自己的插件。

## 更新与备份

- **更新**　「设置 → 系统 → 更新」会检查主程序和已启用的插件。程序会验证[更新清单和插件目录的签名](docs/distribution.md)，你确认后才下载安装。手动更新时先退出，再解压覆盖原目录。
- **备份**　「系统 → 常规」可以导出和导入设置，包含插件、插件数据和自定义图标。备份可能含有插件密钥，请妥善保管。导入会替换当前设置。
- **换电脑**　可手动上传到自己的 WebDAV 网盘或 NAS，再从另一台电脑恢复。云端只保留最近一次上传的备份，两台电脑不会自动同步。
- **反馈问题**　配置和日志位于 `%APPDATA%\DeskGlaze\`。「系统 → 反馈问题」可以整理版本、系统信息和可选的日志。请在打开的 GitHub 页面检查内容，再提交 [Issue](https://github.com/perfree/deskglaze/issues)。

## 从源码构建

DeskGlaze 使用 Rust 和 Win32 开发。在 Windows 上安装 [Rust](https://rustup.rs/) 的 MSVC 工具链、Visual Studio C++ 生成工具和 Windows SDK。

```powershell
git clone https://github.com/perfree/deskglaze.git
cd deskglaze
cargo test --locked
cargo build --release --locked
```

将 `target\release\deskglaze.exe` 和 [`dist\恢复系统任务栏.cmd`](dist/恢复系统任务栏.cmd) 放在同一目录。界面翻译位于 [lang](lang)，本地可在 `%APPDATA%\DeskGlaze\lang\` 下用同名文件覆盖部分条目。

## 贡献者

感谢每一位为 DeskGlaze 提交代码、完善文档和反馈问题的朋友。

[![DeskGlaze 贡献者头像](https://contrib.rocks/image?repo=perfree/deskglaze)](https://github.com/perfree/deskglaze/graphs/contributors)

[在 GitHub 上查看完整贡献者列表](https://github.com/perfree/deskglaze/graphs/contributors)

## 致谢与许可

设计参考了 MacDock、glassbar、WiMac、AetherShell、ManagedShell 和 RetroBar 的公开思路，未复制其代码。

本项目链接并认可 [LINUX DO](https://linux.do) 社区。

[MIT](LICENSE) © perfree
