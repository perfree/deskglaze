<div align="center">

<p><img src="assets/banner-v2.webp" width="100%" alt="DeskGlaze with a transparent top bar and a light glass Dock over a forest coastline"></p>

**DeskGlaze adds a lightweight, open-source Dock and top bar to Windows 10 and 11. You can keep the taskbar.**

[**Download**](https://github.com/perfree/deskglaze/releases/latest) · [CNB mirror](https://cnb.cool/deskglaze/deskglaze/-/releases) · [Website](https://deskglaze.perfree.org.cn) · [Two-minute demo](https://www.bilibili.com/video/BV1Fp2gzwEek/) · [User guide](docs/guide.en.md) · [简体中文](README.md)

</div>

- **Lightweight.** Built with Rust and Win32, DeskGlaze uses about **15–50 MB** of memory in everyday use. Usage goes up as you install more plugins.
- **Runs alongside Explorer.** DeskGlaze runs independently without replacing, stopping or injecting code into `explorer.exe`. If you hide the Windows taskbar, DeskGlaze restores its previous state when you quit.
- **Customize your desktop.** Show or hide the Dock and top bar on each display. Preview [14 layouts](docs/guide.en.md#layout) and [23 themes](docs/guide.en.md#themes).
- **Launch apps.** Pin apps and folders by dragging them onto the Dock. Search by name, Pinyin or initials.
- **Manage windows.** Hover to preview a window, then drag its thumbnail to another display or snap it to an edge.
- **Add plugins.** Get Dynamic Island, desktop widgets, a network speed monitor or icon packs from the [plugin center](docs/guide.en.md#plugins).

<p align="center">
  <a href="assets/layout-en-v2.gif"><img src="assets/layout-en-v2.gif" width="49%" alt="Previewing Dock and top bar layouts in light mode"></a>
  <a href="assets/style-en-v2.gif"><img src="assets/style-en-v2.gif" width="49%" alt="Previewing themes in light mode"></a>
</p>

## Getting started

1. On **Windows 11 or Windows 10 22H2**, download the installer ending in `-setup.exe` for either x64 or ARM64. For a portable copy, extract the entire `-x64.zip` or `-arm64.zip` archive and run `deskglaze.exe`.
2. The Windows taskbar stays visible on first launch. Quick start preselects **Start when I sign in**, **Allow control of administrator windows**, and **Show notifications in the Dock style**. You can clear any of them before confirming.
3. Right-click an empty area of the Dock or top bar to open **DeskGlaze settings**. Press `Ctrl+F` to find an option. To exit, choose **Quit and restore the taskbar** from the same menu.

**Display language.** Choose 简体中文, 繁體中文, English, 日本語, 한국어, Français, Deutsch or Español in Quick start or **Settings → System → General → Display language**. Changes take effect immediately. By default, DeskGlaze follows the Windows display language and uses English if there’s no match.

If the taskbar stays hidden, double-click `恢复系统任务栏.cmd` in the program folder or run `.\deskglaze.exe --restore` there in PowerShell.

## Privacy and network access

No account is required. The Dock, app search and window switching work offline.

- **Local data.** DeskGlaze stores settings, logs and app launch statistics in `%APPDATA%\DeskGlaze\`. App search remembers your choices without saving the original search text.
- **Windows registry.** DeskGlaze leaves the default Windows shell setting (`Winlogon\Shell`) unchanged.
- **Windows and notifications.** DeskGlaze may cache window thumbnails in the local temp folder on exit. Turn off **Dock → Interaction → Show window previews on hover** to clear them. Reading Windows notifications requires permission. DeskGlaze keeps notification text in memory only.
- **Online features.** Automatic update checks are on by default. Disable them under **System → Updates**. The plugin store, weather and online lyrics contact their respective services. WebDAV backups require a manual upload. Install plugins only from trusted sources.

[Data storage and privacy controls](docs/guide.en.md#privacy-settings) · [Report an issue](https://github.com/perfree/deskglaze/issues)

## Development

[Build from source](docs/guide.en.md#build-from-source) · [Plugin developer handbook](https://github.com/perfree/deskglaze-plugins/blob/main/docs/writing.en.md) · [Examples](examples/plugins) · [TypeScript definitions](sdk/deskglaze.d.ts)

## Contributors

Thank you to everyone who contributed code, improved the documentation or reported issues. [View all contributors](https://github.com/perfree/deskglaze/graphs/contributors)

[![DeskGlaze contributors](https://contrib.rocks/image?repo=perfree/deskglaze)](https://github.com/perfree/deskglaze/graphs/contributors)

## Star history

<p align="center">
  <a href="https://www.star-history.com/?repos=perfree%2Fdeskglaze&amp;type=date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=perfree/deskglaze&amp;type=Date&amp;theme=dark">
      <img src="https://api.star-history.com/svg?repos=perfree/deskglaze&amp;type=Date" alt="GitHub stars for DeskGlaze over time">
    </picture>
  </a>
</p>

## Credits and license

The design draws on public ideas from MacDock, glassbar, WiMac, AetherShell, ManagedShell and RetroBar. No code was copied from those projects. The previews use the [WhiteSur](https://github.com/vinceliuice/WhiteSur-icon-theme) icon pack.

DeskGlaze supports the [LINUX DO](https://linux.do) community.

[MIT](LICENSE) © perfree
