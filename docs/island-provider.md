# 灵动岛的可选布局和交互

## 只在展开时显示插件页

需要展开页签的插件可以在清单中单独声明 `island_expanded=1`，用 `desk.island(...)` 发布内容。收起时，宿主会从胶囊、圆点、滚轮切换和提供者收到的活动列表中移除这些页签。即使指定 `urgent` 也不会弹出。展开后仍遵循用户的排序和允许上岛设置。

在 `desk.panel([...])` 中给编辑按钮、日历画布等控件加上 `panel_only:true`，即可将它们保留在插件面板中。文本形式写 `panel_only=1`。未标记的行、按钮、进度条、单元格和启用 `bare` 时的画布仍可上岛。

DeskGlaze 0.3.0 及更早版本会忽略这两个选项。需要兼容旧版时，保留顶栏入口，省略 `island=1`、`place=island` 和其他上岛声明。这样旧版仍可从顶栏打开完整面板。

## 提供者选项

API 10 的 `provides=island-host` 插件可以在 `plugin.ini` 中声明以下选项。沿用 `opt_scene=1` 和 `island` 权限。未声明时沿用原有布局，旧宿主会忽略不认识的选项。提供者最多可声明 64 项设置，面向旧宿主时请把必须保留的设置放在前 32 项。

| 选项 | 取值和行为 |
| --- | --- |
| `opt_left`、`opt_right`、`opt_third`、`opt_fourth` | 0 留空，1 时钟，2 日期和星期，3 天气，4 CPU，5 内存，6 电量，7 仅日期，8 仅星期。已有配置的 2 保持原格式。 |
| `opt_forecast=1` | 展开后提供 `weather` 页。通过 `opt_city` 指定城市。未填写、加载中或失败时返回 `city` 和 `message`。成功时返回 `city`、`temp`、`feels`、`day`、`code`、`name`、`days`。每一天含 `today`、`date`、`weekday`、`code`、`name`、`low`、`high`。温度为摄氏度，体感可能为空。绑定 `prefs` 进入插件设置。 |
| `opt_context` | 设为 1 时接收 `surface.context`。包含预览状态、最大化、遮挡、穿透和应用文件名，文件名需要 `window` 权限。 |
| `opt_press` | 0 悬停展开，1 点击展开，2 悬停细线预览、点击展开。旧提供者的点击模式仍可悬停细线展开。 |
| `opt_avoid` | 0 保持原样，1 在灵动岛所在屏幕全屏或前台窗口与岛重叠时收为细线，2 同时让鼠标穿透，按住 Shift 一秒可恢复交互。普通最大化本身不触发避让。全屏时两种模式的细线均不拦截输入。 |
| `opt_line_width`、`opt_line_height` | 细线的笔画长度和粗细，分别限制在 32–480 和 1–12 个逻辑像素。宿主另留感应区，全屏时仍然穿透。 |
| `opt_line_style`、`opt_line_alpha` | `auto` 保留插件的细线绘制，全屏时使用宿主的默认线条。`gray`、`black`、`glass`、`accent`、`cover` 分别用灰白、纯黑、半透明、强调色和封面色，统一由宿主绘制。没有媒体权限或封面色时回退到强调色。不透明度为 0–100，留空沿用样式默认值。 |
| `opt_music` | 传入音乐显示选项。`{lyric}` 按歌名和歌手分行测量，为歌词预留稳定宽度。`{title}` 只按歌名测量。 |
| `opt_cover_player` | 设为 1 时，收起的音乐活动中点击 `media.art` 区域可切回播放器。需要 `media` 权限。 |
| `opt_avoid_apps` | 逗号分隔的可执行文件名，匹配时也收为细线。需要 `window` 权限。 |
| `opt_slots` | 空闲信息数量，1 至 4，默认 2。按顺序读取 `opt_left`、`opt_right`、`opt_third`、`opt_fourth`，取值见上表。 |
| `opt_home_slots=1` | 展开首页时通过 `surface.homeSlots` 提供按上述配置解析的字符串数组。空项略过，即使关闭常驻胶囊也会提供。 |
| `opt_offset` | 水平位置，−100 至 100，默认 0 居中。负数偏左，正数偏右。宿主按屏幕可用空间限制移动范围。 |
| `opt_lyric_width` | 当 `opt_music={lyric}` 时设置整个歌词胶囊宽度。0 自动，非零限制在 160 至 960 个逻辑像素及屏幕可用宽度内。 |
| `opt_material=3` | 请求毛玻璃底层。不可用时仍按 `frame.bg` 和 `frame.opacity` 绘制。细线不使用毛玻璃。 |
| `opt_show_music`、`opt_show_files`、`opt_show_audio`、`opt_show_weather`、`opt_show_notes` | 设为 0 关闭对应模块。天气页仍需 `opt_forecast=1`。文件中转站关闭时不再接收拖入的文件，已存放的文件保留。 |
| `opt_show_timer`、`opt_show_watch` | 设为 0 仅隐藏收起时的倒计时和秒表。展开时仍可查看和控制。 |
| `opt_min_width` | 空闲胶囊最小宽度，0 自适应，上限 600。 |
| `opt_width` | 展开宽度，0 使用预设，非零限制在 440 到 720 之间。 |
| `opt_parts`、`opt_span` | 用户开启活动并排后，分别限制展示数量（1 至 4）和总宽度（240 至 860）。主活动始终保留。直接绑定的 choice 字段随「同时显示几个活动」开关展开和折叠。 |
| `opt_overview` | 设为 1 时，仅在展开的首页提供 `surface.overview`。 |

首页可以用 `surface.pages` 配合 `activities` 和 `surface.overview` 组织摘要。后者提供 CPU、内存百分比、计时秒数，以及权限允许的任务数、媒体标题、音量比例、文件和剪贴板条数。没有相应权限的字段会省略。首页的 `controls` 支持绑定 `page.N`，其中 N 取当前快照的 `page.index`。切换页面后由宿主重新按权限提供详情。

展开音乐页时，如果有 `media` 权限且 `surface.motion === 1`、`surface.data.wordLine` 为真，可在 `frame.layers` 中为当前行放置 `source:'media.words'` 图层。宿主按原始时间高亮这一行，默认使用强调色，可通过图层的 `color` 指定六位十六进制颜色。其他行仍由插件绘制。没有逐字时间时，使用 `data.lyrics` 和 `data.line` 绘制普通歌词。

### 细线、音乐和音量

- 自动细线使用 `surface.sensor.w` 和 `h` 布局。两侧各预留 10 个逻辑像素，按 `stroke` 指定的粗细居中绘制。`opacity` 是 0–1 的不透明度，空值表示使用默认样式。
- 收起时音乐槽位提供 `title`、`artist`、`lyric`、可选的封面色 `tone` 和宿主测量时使用的 `musicDisplay`（来自 `opt_music`）。旧版宿主缺少 `musicDisplay` 时可回退到插件设置。展开时 `data.sourceIcon` 表示有播放来源，可用 `media.source` 图层请求其图标。宿主匹配本机窗口、托盘和应用，插件无需接触路径或句柄。播放中且 `data.meter` 为真时可放置 `media.meter`，用 `color` 指定六位十六进制颜色。
- 选择「歌词和歌手（双行）」后，音乐显示下方会出现「歌词滚动与进度高亮」开关。该开关默认关闭，由各灵动岛插件共用。关闭时沿用插件的静态文字，不影响展开音乐页的逐字高亮。
- `opt_music={lyric}` 时，在收起的音乐槽位中用第一条文字指令 `bold x y w h 12 l fg 歌词` 显示当前 `lyric`，歌手另起一行。开启上述开关后，宿主在该文字框内高亮已唱部分，长句跟随进度向左滚动，歌手行保持不动。有逐字时间时优先使用，普通 LRC 按到下一句的时间匀速推进。末句按歌曲剩余时间估算，时长未知时按 6 秒估算。无歌词时仍由插件绘制歌名。
- 音乐页的 `data.muted` 需要 `audio` 权限。音量页的 `data.liveVolume` 为真时可用 `audio.volume` 和 `audio.percent` 原生图层显示实时进度和百分比。图层坐标相对整个岛，`volume` 点击区相对内容区。旧宿主继续使用 `data.volume` 绘制。
- 使用独立配置启用新版插件后，设为 `avoid=0`，打开封面和跳动动画，运行 `deskglaze --shot islemusic isleaudio` 可检查封面点击区、静音图标、音柱和音量拖动。自检模拟音乐和静音通知，拖动时临时断开真实音频端点，不更改系统音量。

### 剪贴板图片与增强文本视图

- 图片记录由独立开关 `flash_hist_img` 控制（提供者字段上限已扩至 64，旧插件未声明 `flash_hist_img` 时默认关闭，不影响纯文字历史 `flash_hist`）。
- 展开剪贴板页且拥有 `clipboard` 权限时，图片条目带有 `image: true`、`w`、`h`、`label` 与 `dim`（尺寸文案，同时在 `text` 中保留 `图片 · 宽 × 高` 供旧版提供者回退）；在 `surface.motion === 1` 时可在 `frame.layers` 中使用 `source:'clipboard.0'` 至 `'clipboard.5'` 放置当页对应图片的原生缩略图图层。
- 图片历史仅保存在内存中，单张 PNG 上限为 24 MiB。超过此限的截图仍可独立显示临时预览。
- 文本条目额外提供 `lines`（至多两行）和可选 `color`（十六进制色值），旧版提供者继续使用 `text` 渲染。

### 剪贴板 `Win + V` 快捷视图

- 展开剪贴板页且拥有 `clipboard` 权限时，`surface.data.winv` 表示当前是否通过 `Win + V` 打开，提供者可据此展示 `1–6` 数字快选角标。角标和缩略图按当页位置编号，操作绑定仍使用条目的 `index`。`id` 标识该条历史记录，显示文字相同的两条记录也可能有不同的 `id`。

## API 11 的耳机电量与通知

配套的官方灵动岛与环轨灵动岛依赖以下扩展，DeskGlaze 0.2.7 仅支持 API 10。发布插件前先确认相应的主程序已发布。

| 清单项 | 含义 |
| --- | --- |
| `flash_headset=1` | 需要 `island`、`audio`、`devices` 权限。允许显示蓝牙耳机电量，连接提示另外受 `flash_device` 控制。 |
| `opt_note_actions=1` | 提供者有 `notifications` 权限时，通知页的 `surface.data.canDismiss` 为真。用 `remove.N` 删除第 N 条（从 0 开始），用 `clear` 清空当前页。仅处理页面快照中的通知，并同步移除 Windows 中对应的消息。旧版宿主不提供此字段，应隐藏删除按钮。 |
| `opt_note_mode` | 需要 `flash_note=1`、`island` 和 `notifications` 权限。`sequence` 按到达顺序展示，`merge` 保持会话顺序并更新内容，`stack` 把最近的会话提到最前，最多露出三层。省略时沿用原有通知逻辑。 |
| `opt_note_time` | `banner` 跟随横幅，1 至 180 为独立秒数，`manual` 为手动关闭。 |
| `flash_note_hover`、`flash_note_count`、`flash_note_glow` | 设为 1 分别启用悬停暂停、待看消息计数和边缘辉光。 |

通知正文、关闭和点击动作由主程序处理。收起横幅仅停止预览。通知页的删除按钮才会移除相应的消息。绘制 `frame.alert` 时，从宽度减去 `surface.alert.reserve`，从收起高度减去 `surface.alert.stack`，缺省均为 0。关闭只收起当前预览，数量按钮打开最近通知。队列最多保留 32 项，定时模式下排队超过 30 秒的消息不再补播。全屏、勿扰或切换提供者时清空预览。

音量页的 `surface.data.headset` 含 `name` 和 `battery`。后者的 `left`、`right`、`case`、`single` 分别为左右耳、充电盒及设备整体电量。每项为 `{level,charging}` 或 `null`，电量单位为百分比。连接提示的 `surface.alert.headset` 仅提供左右耳中的较低值或整体电量。未上报时不要画成 0%。

AirPods 和 Beats 的分项读数来自近距离的 BLE 被动广播，精度为 10% 一档。超过 30 秒没有新读数时退回 Windows 的设备电量。广播地址会轮换，附近的同系列耳机可能影响匹配。多副苹果耳机同时连接时不使用广播读数。插件不会收到蓝牙地址、设备容器标识或原始广播。

## 本机验证

使用独立的 `APPDATA` 目录启用官方岛，设置 `idle=0`、`press=2`、`hist=1`、`avoid=0`。运行 `cargo build --features shot`，随后执行 `target\debug\deskglaze.exe --shot islepeek isleaudit`。在该目录的 `DeskGlaze` 下检查 `peek-island.bmp`、`panel-island.bmp` 和 `log.txt`。测试模拟鼠标位置，不移动系统指针。

在独立配置中分别启用官方岛或环轨岛并设置 `note=1`、`note_time=manual`、`note_mode=stack` 和 `note_count=1`。执行 `target\debug\deskglaze.exe --shot islealerts`，检查日志中的 `islealerts ok` 和通知堆叠、通知页、耳机提示、音量页截图。此场景使用模拟消息和电量，真机仍需验证开盖、单耳使用、断连和重新连接。

在独立配置中启用官方岛并设置 `hist=1` 和 `hist_img=1`。执行 `target\debug\deskglaze.exe --shot clips:imgwinv save:mixed`，检查 `mixed-island.bmp` 中六个角标与图文卡片的位置，以及 `mixed-isle-preview.bmp` 中第一张图的悬停预览。该场景使用合成记录并关闭自动粘贴。

在同一份测试配置中启用 `isle_shot_secs=5`，执行 `target\debug\deskglaze.exe --shot islealerts:shot`。测试用合成图片打断一条手动关闭的通知，等待预览结束，再检查原来的通知能否关闭、通知页能否打开。`stack-shot-island.bmp` 和 `stack-resumed-island.bmp` 分别记录截图预览和恢复后的消息。
