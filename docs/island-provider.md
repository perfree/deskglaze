# 灵动岛的可选布局和交互

API 10 的 `provides=island-host` 插件可以在 `plugin.ini` 中声明以下选项。沿用 `opt_scene=1` 和 `island` 权限。未声明时沿用原有布局，旧宿主会忽略不认识的选项。提供者最多可声明 48 项设置，面向旧宿主时请把必须保留的设置放在前 32 项。

| 选项 | 取值和行为 |
| --- | --- |
| `opt_context` | 设为 1 时接收 `surface.context`。包含预览状态、最大化、遮挡、穿透和应用文件名，文件名需要 `window` 权限。 |
| `opt_press` | 0 悬停展开，1 点击展开，2 悬停细线预览、点击展开。旧提供者的点击模式仍可悬停细线展开。 |
| `opt_avoid` | 0 保持原样，1 在窗口最大化或遮挡顶部中央时收为细线，2 同时让鼠标穿透。按住 Shift 一秒可恢复交互。 |
| `opt_avoid_apps` | 逗号分隔的可执行文件名，匹配时也收为细线。需要 `window` 权限。 |
| `opt_slots` | 空闲信息数量，1 至 4，默认 2。按顺序读取 `opt_left`、`opt_right`、`opt_third`、`opt_fourth`。0 留空，1 时钟，2 日期，3 天气，4 CPU，5 内存，6 电量。 |
| `opt_min_width` | 空闲胶囊最小宽度，0 自适应，上限 600。 |
| `opt_width` | 展开宽度，0 使用预设，非零限制在 440 到 720 之间。 |
| `opt_parts`、`opt_span` | 用户开启活动并排后，分别限制展示数量（1 至 4）和总宽度（240 至 860）。主活动始终保留。 |
| `opt_overview` | 设为 1 时，仅在展开的首页提供 `surface.overview`。 |

首页可以用 `surface.pages` 配合 `activities` 和 `surface.overview` 组织摘要。后者提供 CPU、内存百分比、计时秒数，以及权限允许的任务数、媒体标题、音量比例、文件和剪贴板条数。没有相应权限的字段会省略。首页的 `controls` 支持绑定 `page.N`，其中 N 取当前快照的 `page.index`。切换页面后由宿主重新按权限提供详情。

展开音乐页时，如果有 `media` 权限且 `surface.motion === 1`、`surface.data.wordLine` 为真，可在 `frame.layers` 中为当前行放置 `source:'media.words'` 图层。宿主按原始时间高亮这一行，其他行仍由插件绘制。没有逐字时间时，使用 `data.lyrics` 和 `data.line` 绘制普通歌词。

## 本机验证

使用独立的 `APPDATA` 目录启用官方岛，设置 `idle=0`、`press=2`、`hist=1`、`avoid=0`。运行 `cargo build --features shot`，随后执行 `target\debug\deskglaze.exe --shot islepeek isleaudit`。在该目录的 `DeskGlaze` 下检查 `peek-island.bmp`、`panel-island.bmp` 和 `log.txt`。测试模拟鼠标位置，不移动系统指针。
