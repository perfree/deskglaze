<div align="center">

<p><img src="assets/banner-v2.webp" width="100%" alt="DeskGlaze 琉璃桌面，森林海岸壁纸上的透明顶栏和浅色玻璃 Dock"></p>

**DeskGlaze 为 Windows 10 / 11 提供轻量、开源的 Dock 和顶栏，可与系统任务栏共存。**

[**下载最新版**](https://github.com/perfree/deskglaze/releases/latest) · [国内镜像](https://cnb.cool/deskglaze/deskglaze/-/releases) · [官网](https://deskglaze.perfree.org.cn) · [两分钟演示](https://www.bilibili.com/video/BV1Fp2gzwEek/) · [使用指南](docs/guide.md) · [English](README.en.md)

</div>

- **轻量常驻**　采用 Rust 和 Win32 原生开发，日常内存占用约 **15–50 MB**。安装的插件较多时，内存占用会相应增加。
- **独立运行**　DeskGlaze 不替换或结束 `explorer.exe`，也不向它注入代码。若隐藏了系统任务栏，退出时会恢复原来的状态。
- **自定义桌面**　可在每块屏幕上分别开关 Dock 和顶栏。预览 [14 种布局](docs/guide.md#布局)和 [23 套风格](docs/guide.md#整套风格)。
- **快速启动**　把应用和文件夹拖进 Dock，用名称、拼音或首字母搜索应用。
- **管理窗口**　悬停查看缩略图，拖动预览卡片就能跨屏移动窗口或贴边分屏。
- **按需扩展**　在[插件中心](docs/guide.md#插件)安装灵动岛、桌面小组件、网速监视或图标包。

<p align="center">
  <a href="assets/layout-zh-v2.gif"><img src="assets/layout-zh-v2.gif" width="49%" alt="浅色模式下预览 Dock 和顶栏布局"></a>
  <a href="assets/style-zh-v2.gif"><img src="assets/style-zh-v2.gif" width="49%" alt="浅色模式下预览整套风格"></a>
</p>

## 快速上手

1. 在 **Windows 11 或 Windows 10 22H2** 上，推荐使用以 `setup.exe` 结尾的安装包，兼容 x64 和 ARM64。便携版按架构选择 `x64.zip` 或 `arm64.zip`，完整解压后运行 `deskglaze.exe`。
2. 首次启动保留系统任务栏。引导中默认勾选「登录时自动启动」「允许控制管理员窗口」和「用 Dock 样式显示通知」，确认前可单独取消。
3. 右键 Dock 或顶栏空白处打开「DeskGlaze 设置」，按 `Ctrl+F` 搜索选项。退出时选择「退出并恢复系统任务栏」。

**界面语言**　支持简体中文、繁體中文、English、日本語、한국어、Français、Deutsch 和 Español。默认跟随 Windows 显示语言，未匹配时使用英语。可在首次引导或「设置 → 系统 → 常规 → 界面语言」中切换，立即生效。

任务栏未恢复时，双击程序目录中的 `恢复系统任务栏.cmd`，或在该目录的 PowerShell 中运行 `.\deskglaze.exe --restore`。

## 隐私与联网

无需注册。Dock、应用搜索和窗口切换都可以离线使用。

- **本地数据**　配置、日志和应用启动统计保存在 `%APPDATA%\DeskGlaze\`。应用搜索会记住你的选择，不保存搜索词原文。
- **注册表**　DeskGlaze 不修改 Windows 的默认桌面外壳设置（`Winlogon\Shell`）。
- **窗口与通知**　退出时可能在本机临时目录缓存窗口缩略图。关闭「Dock → 行为与交互 → 悬停显示窗口预览」会清除缓存。读取系统通知需要 Windows 授权，通知正文仅在内存中处理。
- **联网功能**　默认自动检查更新，可在「系统 → 更新」关闭。插件市场、天气和在线歌词会访问相应服务。WebDAV 备份需手动上传。请只安装可信来源的插件。

[查看数据存储、权限和关闭方法](docs/guide.md#隐私设置) · [反馈问题](https://github.com/perfree/deskglaze/issues)

## 开发

[源码构建](docs/guide.md#从源码构建) · [插件开发手册](https://github.com/perfree/deskglaze-plugins/blob/main/docs/writing.md) · [插件示例](examples/plugins) · [TypeScript 类型](sdk/deskglaze.d.ts)

## 贡献者

感谢每一位为 DeskGlaze 提交代码、完善文档和反馈问题的朋友。[查看全部贡献者](https://github.com/perfree/deskglaze/graphs/contributors)

[![DeskGlaze 贡献者头像](https://contrib.rocks/image?repo=perfree/deskglaze)](https://github.com/perfree/deskglaze/graphs/contributors)

## Star 趋势

<p align="center">
  <a href="https://www.star-history.com/?repos=perfree%2Fdeskglaze&amp;type=date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=perfree/deskglaze&amp;type=Date&amp;theme=dark">
      <img src="https://api.star-history.com/svg?repos=perfree/deskglaze&amp;type=Date" alt="DeskGlaze 在 GitHub 上的 Star 数量变化趋势">
    </picture>
  </a>
</p>

## 致谢与许可

设计参考了 MacDock、glassbar、WiMac、AetherShell、ManagedShell 和 RetroBar 的公开思路，未复制其代码。演示使用 [WhiteSur](https://github.com/vinceliuice/WhiteSur-icon-theme) 图标包。

本项目链接并认可 [LINUX DO](https://linux.do) 社区。

[MIT](LICENSE) © perfree
