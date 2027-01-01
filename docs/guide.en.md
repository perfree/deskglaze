# DeskGlaze user guide

[Back to the project](../README.en.md) · [简体中文](guide.md)

[Appearance](#preview) · [Windows](#window-and-bar-interactions) · [Settings](#settings) · [Plugins](#plugins) · [Privacy settings](#privacy-settings) · [Updates and backups](#updates-and-backups) · [Build from source](#build-from-source)

## Getting started

After [installing DeskGlaze](../README.en.md#getting-started), use the arrow keys to move through Quick start. You can turn off login startup and Admin Helper before confirming. Press `Esc` to discard pending choices. Language changes and edits in the full settings window take effect immediately.

Right-click an empty part of the Dock or top bar to open **DeskGlaze settings**. Go to **About** to reopen Quick start or see what’s new. A curved arrow beside a changed option restores its default.

| Task | How |
| --- | --- |
| Keep the Windows taskbar | Choose **Appearance → Layout → Windows taskbar** to place the Dock above it. If that preset is missing, turn off **Hide the Windows taskbar** under **System → General** |
| Find a setting | Press `Ctrl+F` in Settings |
| Change the language | In Quick start or **System → General**, choose System, Simplified Chinese, Traditional Chinese, English, Japanese, Korean, French, German or Spanish. Unsupported system languages default to English |
| Launch at login | Enable **Start when I sign in** under **System → General** |
| Animate elevated windows like Task Manager | Leave **Allow control of administrator windows** selected in Quick start or select **Start Admin Helper** under **System → Animations & performance → Genie effect**. Approve the Windows prompt to install the helper. |
| Quit and restore the taskbar | Right-click an empty part of the Dock or top bar and select **Quit and restore the taskbar** |
| **Recover a missing taskbar** | Double-click `恢复系统任务栏.cmd` or run `.\deskglaze.exe --restore` in PowerShell from the program folder |

> The Windows taskbar layout, the window switcher and WebDAV backups need [v0.2.6](https://github.com/perfree/deskglaze/releases/tag/v0.2.6) or later.

## Preview

Under **Settings → Appearance**, **hover to preview and click to apply**. Each card uses your wallpaper and Dock icons. Both demos use light mode and the WhiteSur icon pack from the plugin store.

### Layout

Choose **macOS** for a centered Dock, **Ubuntu** for a Dock on the left or **Windows taskbar** to keep the original taskbar. Your apps stay pinned when you switch layouts.

![Previewing macOS, Windows 11, Ubuntu, Floating islands and Windows taskbar layouts in light mode](../assets/layout-en-v2.gif)

### Themes

Choose from 23 themes, including Liquid glass, Solid and Floating island. To change the palette, go to **Colors & font**.

![Previewing Liquid glass, Pills, Tinted, Floating island and Sakura themes in light mode](../assets/style-en-v2.gif)

Scroll down to **My setups** under **Appearance → Themes** to save up to three combinations of layout, theme, pinned apps and enabled plugins. Save your current setup before experimenting so you can switch back.

## Window and bar interactions

- **Drag a file to a window.** Hover over an app with multiple windows on the Dock or bar. Pause over the desired preview for about 0.3 seconds, then drop the file inside the activated app. Disabling previews restores cycling.
- **Move a window.** Drag a preview card across displays. Release to place the window at the outline, or press `Esc` to cancel. Resizable windows snap to halves on the left and right edges and quarters at the corners.
- **Search apps.** Exact matches come first. Repeating a short query favors the app you picked last time. Alphanumeric words of four or more characters tolerate one insertion, deletion, replacement or adjacent swap.
- **Switch windows.** With the experimental switcher enabled, hold `Alt` after opening the cards. Press `1` through `9` to pick directly, or type letters to filter titles, app names and Pinyin. Backspace edits the filter. Release `Alt` to switch or press `Esc` to cancel.
- **Customize the bar.** Choose Floating islands in Layout or enable independent modules under **Top bar → Appearance**. Plugins stay on the side you chose. When space runs out, click **More** on that side to see the hidden plugins. Drag to reorder them in the list, or drag one back onto the same side of the bar to give it priority. Drop a bar plugin on **More** or into its list to keep it there. If the button is missing, drag a plugin off the bar toward the desktop to create it. In **More**, left-click a plugin to open its panel or run its action, just as on the bar. Right-click to see its menu. For menu-only plugins, either button opens the menu. On very narrow bars, look for **…**. Right-click a plugin to give it priority. Select a style in the system animation settings for a live preview. Natural adds a slight bounce, Lively gives the island a longer, springier transition, and Subtle fades panels in and out quickly.
- **Dock settings.** Adjust separator width in Appearance & layout. Turn off auto-hide and enable floating to set how much of the Dock stays visible (30–100%). Hover to raise it or click a partially visible icon directly. Right-click empty space to toggle unpinned running apps. Right-click a pinned icon to rename it or restore its original label.
- **Network speed.** Update the app and plugin, then turn off **Use menu bar text size** to choose 8–22 px. Increase the bar height to fit larger text in two rows.
- **Pin apps and folders** by dragging `.exe`, `.lnk`, `.url` files or folders to the Dock. You can also right-click empty Dock space and choose **Add apps or shortcuts…** or **Add folders…**. Both methods support multiple selections. **Lock Dock icons** prevents dragging to add, remove, reorder or group icons. You can still add items from the menu.
- **Browse a pinned local folder** by hovering over it. Apps and shortcuts appear first, with names and paths. Scroll to browse and click to open. Shortcuts hide the `.lnk` suffix, show the target path when available and keep their original launch arguments. The preview lists up to 24 items and offers to open the folder if empty or truncated. Move away to dismiss it. Configure hover and click behavior separately in **Dock → Interaction**.
- **Arrange desktop icons by type** from the menu that opens when you right-click empty Dock space. DeskGlaze sorts icons by type and name within their existing positions on each display. System icons such as the Recycle Bin stay put. File paths stay the same. Turn off Windows **Auto arrange icons** first. You can undo the latest arrangement from the same menu before exiting DeskGlaze. Adding, removing or moving icons or changing the display layout prevents undo from overwriting your changes.
- **Dock plugins.** Right-click a plugin to change or reset its icon. Live artwork takes priority. Click Album cover to return to the player or right-click for playback controls. Enable scrolling to skip tracks or restore the click menu in plugin settings. When playback stops, you can hide the cover or choose a local app to open when clicked.
- **Island.** Update DeskGlaze and the provider, then choose Clock and Weekday to hide the date. Use the pencil on the weather tab to set a city and see current conditions and the next three days. Enable Remember copied text and assign the optional Island clipboard history shortcut. Press it again to close the island.
- **Preview screenshots.** Choose 1–5 seconds in your island settings. The default is Off. Previously enabled previews keep their five-second duration. Finish a WeChat `Alt+A` or Windows `PrtSc` capture and copy it to the clipboard to start the preview. Copying a regular PNG or bitmap also works. Saving a file alone does not trigger a preview. Clicking or dragging saves a PNG under Pictures/DeskGlaze and adds it to the shelf. Untouched images stay in memory only.

## Settings

| Where | What you can do |
| --- | --- |
| Dock | Drag in apps, folders or web shortcuts to pin them. Hold one icon over another to make a group. Hover for window previews and playback controls for apps that support Windows media controls |
| Dock → Appearance & layout → Dock indicator color | Select a preset or use **Choose color…** to set any RGB color. Select **A** and set opacity to 100% to restore the original look. Color controls are hidden when the indicator is set to None |
| Dock → Appearance & layout | Set the screen edge distance to 0–100 px. Resetting the Dock or top bar tint restores the selected material’s default |
| Chrome profiles in the Dock | Drag each profile’s .lnk shortcut to the Dock. Separate `--profile-directory` arguments identify separate profiles |
| Appearance → Colors & font | Choose an installed custom font. DeskGlaze uses the system font if the selected family is missing. Icons keep their own font |
| Appearance → Icons | Customize icon shapes, colors, built-in icons and Dock app icons, or open the icons folder |
| Alerts & calendar → Calendar | Manage events and subscriptions even with the top bar off. Enable holiday badges and choose a Chinese holiday calendar. Explicit all-day entries such as “春节 假期” or “春节 补班” mark days off or make-up workdays. Badges are off by default |
| App panel → Content | Use **Add apps or shortcuts…** or right-click an empty area in the app panel to add local `.exe` and `.lnk` files. Removing a manual entry keeps the original file |
| Dock → Interaction | Adjust magnification, use the wheel to switch between an app’s windows, or hide the Dock when a window covers it, is maximized or goes full screen |
| Pinned Dock app → Launch settings | Right-click a pinned desktop app to set arguments and a working directory. Extra arguments follow the shortcut’s own arguments. Changes apply on the next launch. Clicking an existing window still switches to it. Arguments are stored as plain text, so leave out passwords and tokens |
| App context menu → New window placement | Right-click an app in the Dock or App panel to remember its size and position, center it on open, or follow the app (default). Restoring a minimized window keeps its position |
| Control center → Sound | Select **Sound settings** to open the classic Windows Sound panel (`mmsys.cpl`). Use **Playback** and **Recording** to enable or disable speakers, headphones and microphones. The button stays visible when the card is collapsed |
| Control center → Volume mixer | Select **More volume settings** to open the system volume mixer. Expand to see the app count for the current output device, with active apps first. The list fits one to four rows. Scroll inside it to reach the rest. Mute apps individually or move a slider above zero to unmute. Sound and Volume mixer fold independently |
| App panel → Starred | Right-click apps to star them and drag to reorder. The first two rows sit above your groups. Choose Starred as the default tab and bind Win to open Grid, List, Full screen or Compact list to return to it every time |
| System → General → macOS names for Chinese | Use macOS names for File Explorer, Recycle Bin and App panel in Simplified Chinese. Local translations take precedence |
| Top bar → Items | Drag Start, task icons, the tray, the clock and plugins to the left, center or right, or hide them |
| Top bar → Clock | Choose a preset or preview a custom format such as `yyyy/MM/dd ddd HH:mm:ss`. Press Enter to save or Esc to cancel. Separate the date and time with two spaces to show them on two lines when the bar height is at least 40 |
| Top bar → General → Reveal delay | With auto-hide on, hover at the screen edge for 200 ms to reveal the bar. A click goes to the underlying window and cancels the timer until you leave the edge and return. Set the delay to 0 ms for instant reveal. |
| Top bar → General → Actions | Set **Double-click** to **Task Manager** to open it from an empty part of the DeskGlaze bar, at the top or bottom of the screen |
| Plugin center → Installed | Click the switch on the right to enable or disable a plugin. Clicking its name or description leaves the setting unchanged |
| Plugin center → Installed → Dynamic island | Turn off **Show timer and stopwatch** to hide the shortcuts. Active timers keep running |
| System → General | Enable **Double-click empty desktop space to show or hide icons**, then turn on **Remember desktop icon visibility** (off by default) to resume where you left off when DeskGlaze next starts. Turning off double-clicking or quitting still restores the original Windows setting. The watchdog restores it after a crash. |
| App panel | Choose Grid, List, Full screen, Start menu, Columns, Compact list or Spotlight. Search by name, pinyin or initials. Group apps, files and folders together |
| App panel → File search in Spotlight | Off by default. Type two or more characters to look up local files and folders by name. Auto tries a running Everything instance first, then Windows Search. Select a result with the arrow keys and press Enter to open it |
| Windows & hotkeys → Hotkeys → Win + number for Dock apps | Off by default. Win + 1 through Win + 0 select the first ten apps or groups on the pointer’s screen. Press again to cycle an app’s windows. The launcher, separators and plugins don’t count |
| Windows & hotkeys → Window switcher | Enable custom `Alt+Tab` and choose a layout and material. Off by default. You can keep the Windows switcher for full-screen apps |
| Windows & hotkeys → Layouts | Select a preview to change layouts. Adjust the size, spacing and grid dimensions for Classic cards or choose which side to place the Sidebar on |
| Appearance → Materials & panels | Adjust glass, opacity, shadow direction and distance. Liquid glass uses system blur, highlights and wallpaper refraction along the Dock edges. |
| System → Animations & performance | Adjust animation speed, the Genie effect and window wobble. Turn on **Recording compatibility** to pause window effects and background preview capture, then turn it off after recording |
| System → Displays | With multiple monitors connected, toggle the Dock and top bar per display and choose where the tray, island and alerts appear |

**Using just the top bar?** Enable task icons and go to **Top bar → General** for window previews, click-to-minimize, middle-click actions and running indicators. These settings are shared with the Dock. Custom indicator colors and opacity apply only to the Dock.

**Using the Dock alone**? Turn off **Show top bar** under **Top bar**, then enable **Tray and plugins when there is no top bar** under **Dock → What to show**. You can also limit the Dock to windows on the current virtual desktop there.

**Control center** lets you manage Wi-Fi, Bluetooth, brightness, volume and audio output. Press `Esc` or click another window to close it. Open Resource monitor to sort apps by CPU or memory usage and end a task after confirmation.

**Notification center** groups alerts by app. Reading Windows notifications requires permission in Windows privacy settings. When DeskGlaze shows its own banners, it temporarily disables the corresponding Windows banners and restores them when you turn the option off or quit.

**Alt+Tab window switcher**

With the display delay enabled, tap to switch immediately. Hold Alt or press Tab again to show the switcher. Release Alt to confirm or press Esc to cancel. Type letters to filter by title, app name or pinyin. Use Backspace to delete a letter or press 1–9 to activate the corresponding window.

- **Classic cards** keeps the scrolling grid. **App icons** groups windows by app. Use Left and Right to change apps, Up and Down to choose a window in the same app. Tab and Shift+Tab always cycle through individual windows in recent order.
- **Compact list** shows icons and titles. **Sidebar** arranges live previews along one edge of the screen.
- **Stage** enlarges the selection next to a strip of previews on the left. **Overview** fits previews to the screen. **Activities** adds a search prompt and a clickable app bar. These three layouts cover the current display only while switching and leave the original windows in place.
- In the six new layouts, scroll the mouse wheel to change the selection. Overview and Activities show up to 24 windows at a time and follow the selection across pages.

To switch from elevated windows such as Task Manager, enable Admin Helper under System → General and update it to version 4. Windows asks for confirmation during installation or update. Ctrl+Alt+Tab always opens the Windows switcher.

**Chat previews**

- In QQ's message settings, choose Windows notifications and enable message details. Allow Windows to receive QQ notifications.
- Turn on Feishu (Lark) and DingTalk previews under **Alerts & calendar → Notifications → Chat apps**. Both are off by default. Enable desktop banners and message details in each app. DeskGlaze uses Windows accessibility APIs to read visible message labels, leaves the original pop-up in place and keeps the latest preview per app in the notification center. You can also show previews on the island.
- If the app skips a banner, hides details or provides no accessible text, the full message is unavailable. Enable icon flash alerts to get a generic reminder when the app flashes.

<details>
<summary>Hotkeys, hot corners and config.ini examples</summary>

Under **Settings → Windows & hotkeys**, assign a tap of `Win` to open the app panel. Combinations like `Win+D` still work. You can also double-tap `Ctrl`, `Alt` or `Shift` to open a particular panel style, or assign actions like Control center and Task View to screen corners.

Choose **System → Backup & restore → Edit config file**, add these lines, save and click **Reload**.

```ini
hotkey=ctrl+alt+t|wt.exe
hotkey=ctrl+alt+f|:apps:6
hotkey=ctrl+alt+m|:monitor
```

These open Windows Terminal, Spotlight and Resource monitor respectively. `:apps:6` uses Spotlight for that invocation only. Other targets include `:settings`, `:control`, `:calendar`, `:notes` and `:plugin:<plugin-id>`.

</details>

## Plugins

Search by name, description or author in **Settings → Plugin center**. Choose **Source** to change the download source. Check the author and permissions first. Plugins that run scripts have the same permissions as your user account.

**After installation, turn on the plugin under Installed.** Select the gear to change its settings. You can also disable plugins or check for updates here.

Install [Dynamic Island](https://github.com/perfree/deskglaze-island) or [Orbit](https://github.com/perfree/deskglaze-island-orbit) from the plugin store. Both leave a thin line when idle. Turn on **Always visible** in the plugin settings to keep the island visible. Each provider designs its compact view, tabs and context menu. Switching preserves other plugins’ activities, their order and your block list. Select “…” to reach activities that do not fit in the tab strip.

- **Dynamic island** shows music, lyrics, timers and downloads. Enable **Show several activities at once** to set the maximum number and width of activities below the switch. Turning it off preserves both limits.
- Update DeskGlaze and the official island plugin to move the island with **Position**. Select **Lyrics** to set the pill width, or enter 0 for automatic sizing. The home page and idle pill share a layout with one, two or four fields.
- Choose **Frosted** under **Look** or enter a background color such as `#173148` and an opacity from 0 to 100. Leave either field blank to use the style default. The thin indicator has its own settings.
- You can hide music, file drops, audio, weather and notifications separately. A hidden timer or stopwatch keeps running and remains accessible when expanded.
- Click × beside a notification to dismiss it. **Clear page** removes only the visible notifications and their matching entries in Windows Notification Center.
- Update DeskGlaze and your island plugin to adjust the indicator’s length, thickness, style and opacity. Choose **Gray** for a neutral line during playback. The active lyric, progress bar and meters use the cover color. Select **Lyrics and artist (two lines)** to keep the artist below the current lyric or track title. Click the cover to return to the player.
- **Island animations** controls opening, closing and switching independently of Windows animation settings. The island skips these effects in games, full screen and battery saver. When opened in full screen, its audio meter runs at a reduced frame rate.
- If the player provides no duration, the music page shows elapsed time only. A lock beside the timeline indicates that seeking is unavailable.
- To keep the Windows taskbar dark while switching apps between light and dark mode, set **Dark mode button** to **Apps only** in the island plugin settings. The default is **System and apps**. You can also choose **System only**.
- **Desktop widgets** snap to one another as you drag. Hold `Alt` to skip snapping. Hold `Ctrl` and click multiple widgets, then right-click to align or space them evenly.
- **Widget appearance** — In Desktop widgets 1.1.0, right-click a widget and choose **Manage widgets** to change its material, background opacity and blur, or choose Paper or No background. Desktop liquid glass uses background blur and highlights so windows moving in front stay out of the reflection.
- **Desktop interactions.** Look for Youtuan, capybaras and Falling Seasons in the **Fun** category. Click a plugin’s top bar icon to open its panel.
- **AI assistants.** Follow the [setup guide](assistant-status.md) to see local task progress, pending approvals and reported quotas.

### Plugin development

<details>
<summary>Build a top bar plugin that shows CPU and memory usage</summary>

Create `%APPDATA%\DeskGlaze\plugins\my-stats\plugin.ini` and save the following as UTF-8. Under **Settings → Plugin center → Installed**, click **Reload** and enable the plugin.

```ini
name=System monitor
icon=E9D9
text=CPU {cpu}%  RAM {mem}%
every=2
menu=Task Manager | open=taskmgr.exe
```

Explore the [desktop clock](../examples/plugins/desk-clock), [app search](../examples/plugins/js-search), [Dock icon interaction](../examples/plugins/dock-paw), [theme](../examples/plugins/theme-paper) and [icon pack](../examples/plugins/icon-pack) examples.

</details>

Bar plugins can declare a short label and priority with `desk.bar({text:'Building 42%', compactText:'42%', icon:'E916', priority:75})`. Lower priorities collapse first. The range is 0 to 100 with a default of 50.

Share your work in the [plugin repository](https://github.com/perfree/deskglaze-plugins).

[API 12 spectrum, canvas and subscriptions](plugin-api-12.md#api-12-quick-start) · [API 11 guide](https://github.com/perfree/deskglaze-plugins/blob/main/docs/writing.en.md#api-11) · [TypeScript definitions](../sdk/deskglaze.d.ts)

**[Plugin developer handbook](https://github.com/perfree/deskglaze-plugins/blob/main/docs/writing.en.md)** · [简体中文](https://github.com/perfree/deskglaze-plugins/blob/main/docs/writing.md)

Build your first plugin, publish island activities and explore native APIs, desktop layers, tray integration, testing and publishing.

## Privacy settings

Press `Ctrl+F` in Settings to find these controls. This table covers DeskGlaze itself. Third-party plugins may handle data differently.

| Feature | Data and controls |
| --- | --- |
| App search | `%APPDATA%\DeskGlaze\usage.txt` stores launch targets, counts and timestamps. Search ranking keeps up to 400 hashed pairs of short queries and app choices with usage statistics. It does not save the original search text. It also reads Windows launch statistics locally. |
| File search | **App panel → File search in Spotlight** is off by default. When enabled, it searches local Everything or Windows Search indexes by filename. |
| Admin Helper | The helper controls elevated windows such as Task Manager. Windows asks for approval before installation. To remove it, turn off **Allow control of administrator windows** under **System → General**, then select **Remove administrator helper**. |
| Window previews | On by default. On normal exit, DeskGlaze may save unencrypted thumbnails in `%TEMP%\deskglaze-shots.bin`. It deletes the file after reading it at the next launch. Turning off **Dock → Interaction → Show window previews on hover** clears the cache. |
| Two pointers on a remote desktop | Under **System → Animations & performance → Remote desktop compatibility**, choose **Always on** to pause window effects and preview capture. **Auto** detects system remote sessions and common remote tool windows. Tools running only in the tray may need the manual setting. |
| Screen recording | **System → Animations & performance → Recording compatibility** pauses window effects and background preview capture. Existing previews stay cached. Turn it off after recording. |
| Notifications and clipboard | Reading Windows notifications requires permission. DeskGlaze keeps notification text in memory only. Feishu and DingTalk pop-up previews are off by default. The optional **Send screenshots to the island** feature previews clipboard images and saves them only when you click or drag them out. |
| Network access | **System → Updates → Check for updates automatically** is on by default. The plugin store fetches its catalog online. Weather sends a city name or coordinates to Open-Meteo. Online lyric searches may send a track title, artist or track ID. Calendar sync periodically contacts the services you configure. |

## Updates and backups

- **Updates** — Manage update checks for DeskGlaze and enabled plugins under **Settings → System → Updates**. DeskGlaze verifies [signed update manifests and plugin catalogs](distribution.md) and waits for confirmation before installing. To update manually, quit and extract the new archive over the program folder.
- **Backups** — Export or import settings under **System → Backup & restore**. Backups include plugins, plugin data and custom icons. Keep them private as they may contain plugin API keys. Importing replaces your current settings.
- **Moving to another PC** — Upload a backup to your WebDAV server or NAS, then restore it on the other computer. Uploads are manual and only the most recent backup is kept. Windows encrypts the WebDAV password locally. The backup excludes that password.
- **Reporting a problem.** In **About → Report a problem**, select **View all** to check system details and logs. Clear **Include the log** to omit logs. **Submit on GitHub** opens GitHub with the report fields prefilled. The [issue](https://github.com/perfree/deskglaze/issues) becomes public when you submit it.

## Build from source

DeskGlaze uses Rust and Win32. On Windows, install the [Rust](https://rustup.rs/) MSVC toolchain, Visual Studio C++ Build Tools and the Windows SDK.

```powershell
git clone https://github.com/perfree/deskglaze.git
cd deskglaze
cargo test --locked
cargo build --release --locked
```

Keep `target\release\deskglaze.exe` and [`dist\恢复系统任务栏.cmd`](../dist/恢复系统任务栏.cmd) in the same folder. Translations are in [lang](../lang). Override individual entries locally in files of the same name under `%APPDATA%\DeskGlaze\lang\`.
