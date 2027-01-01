# DeskGlaze 插件 API 12

插件在 `plugin.ini` 声明 `api=12` 才能使用新的订阅接口。正在使用 [API 11](plugin-api-11.md) 的插件可以保留原清单和五段频谱回调。完整类型见 [deskglaze.d.ts](../sdk/deskglaze.d.ts)。

## 示例

这个桌面小组件在可见时绘制频谱，并在顶栏显示播放进度。只需要播放进度的插件可以去掉 `layer` 和 `spectrum`。

```ini
name=播放小组件
api=12
js=main.js
permissions=layer,media,spectrum
```

```js
const name = "meter";
desk.layer(name, {level:"desktop", x:80, y:80, w:256, h:90, hit:false,
  draw:["rect 0 0 256 90 10 track"]});

let visible = true;
const offView = desk.layer.onVisibility(state => {
  if (state.name === name) visible = state.visible;
});
const offMusic = desk.media.onProgress(m => {
  desk.bar({text: m ? m.title + " · " + Math.floor(m.position) + "s" : "未播放"});
});
const offSpectrum = desk.media.onSpectrum({bands:32, fps:30}, frame => {
  if (!visible) return;
  const draw = frame.bands.map((v,i) => {
    const h = Math.max(2, Math.round(v * 80));
    return `rect ${i*8} ${86-h} 6 ${h} 3 accent`;
  });
  desk.layer(name, {draw});
});
desk.on("unload", () => { offView(); offMusic(); offSpectrum(); });
```

## 图层可见性

`desk.layer.onVisibility(fn)` 与 `desk.on("layer.visibility", fn)` 需要 `layer` 权限。订阅时收到自己已有图层的状态，创建、移除、切换屏幕或可见状态改变时再次收到。返回的函数用于退订。

- `name` 和 `screen` 是图层名和屏幕标识，空标识表示主位屏。
- `visible` 为真时可以绘制。用它暂停自己的定时器和动画。
- `covered` 表示桌面图层被前方窗口完全遮挡。按窗口矩形估算，半透明窗口也可能被视作遮挡。顶层图层不做这项检测。
- `reason` 为 `visible`、`covered`、`hidden`、`displayOff`、`disconnected`、`fullscreen`、`game` 或 `removed`。事件不包含其他窗口的位置和标题。

## 播放进度与封面

`desk.media.onProgress(fn)` 与 `desk.on("media.progress", fn)` 需要 `media` 权限。参数与 `desk.media.get()` 一致，包含 `title`、`artist`、`playing`、`position`、`duration` 和 `lyric`。时间单位为秒，未知时长可为 0，没有媒体会话时返回 `null`。

首次订阅、媒体状态变化和亮屏恢复时推送快照。播放期间每秒推送一次，暂停后停止周期推送，熄屏期间暂停分发。返回的函数用于退订。已有的 `desk.media.on(fn)` 事件新增 `hasCover`、`tone`（`#RRGGBB` 或空字符串）和 `dur`（秒）。

同时拥有 `media` 和 `layer` 权限时，图层可直接使用 `cover x y 宽 高 圆角 [角度]`。宿主会在换歌时更新位图，会话结束或没有封面时不绘制。

## 详细频谱与波形

`desk.media.onSpectrum(options, fn)` 与 `desk.on("spectrum", options, fn)` 需要 `spectrum`。不传选项的 `desk.media.onSpectrum(fn)` 继续交付五段强度数组。

| 选项 | 范围 | 默认值 |
| --- | --- | --- |
| `bands` | 8 至 256 个频段 | 64 |
| `fps` | 1 至 60，受屏幕刷新率和宿主负载限制 | 60 |
| `wave` | 需要额外声明 `permissions=spectrum,waveform` 才提供系统播放声音的波形采样点 | false |

回调接收 `{seq,bands,wave,bass,mid,high,peak,silent}`。强度在 0 到 1 之间，波形包含 128 个 -1 到 1 之间的数值，未开启或未授权时为 `[]`。不同订阅可以使用不同频段数和帧率。调用返回的函数取消该次订阅。

连续静音约两秒后会收到一帧 `silent:true` 的全零数据，恢复播放后继续推送。熄屏、主位全屏、游戏优先、省电或该插件的所有图层不可见时暂停详细频谱。只有面板的插件应在关闭面板时主动退订。使用旧 `layer` 事件的频谱插件也可接收 `type:"cover"` 和 `covered`。

## 画布

一块画布最多 800 条指令，折线或曲线最多 256 个点。支持主题色透明度（例如 `accent@0.6`）和 2 至 4 色线性渐变（例如 `g(90,#FF2E97,#38D3F5)`）。以下指令中的画笔支持上述格式，角度以度计。

```text
rect x y 宽 高 圆角 画笔 [柔光]
circle x y 半径 画笔 [柔光]
line x1 y1 x2 y2 线宽 画笔 [round]
rrect 中心X 中心Y 宽 高 圆角 角度 画笔 [柔光]
curve 线宽 描边 填充或none 基线Y 张力 柔光 x1 y1 x2 y2 ...
bars u或m 起点X 基线Y 跨度 间隙 柱宽 上高 下高 最小高 柔光 圆角比例 画笔 数值串
rbars 中心X 中心Y 半径 柱宽 最小高 高度增量 柔光 画笔 半圈数值串
mgrid x y 宽 高 列 行 峰值画笔 画笔 数值串 峰值串
curveu 线宽 起点X 步长 基线Y 振幅 张力 柔光 描边 填充或none 有符号标志 数值串
```

`bars` 的 `u` 为向上，`m` 附带倒影。柱间距由柱宽和间隙决定。环形柱输入至多 128 个点，镜像成整圈。点阵最多 64 列、32 行、1024 个格子，两串长度都与列数相同。等距曲线至少两个点，标志为 1 时使用有符号数。每个值量化为 12 位，高 6 位在前，用两个 URL 安全的 Base64 字符表示。

```js
function pack(values, signed=false) {
  const digits = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
  return values.map(v => {
    const x = signed ? (v+1)/2 : v;
    const n = Math.round(Math.max(0, Math.min(1, x))*4095);
    return digits[n >> 6] + digits[n & 63];
  }).join("");
}
// 在 256 像素宽的画布上绘制 32 根音柱
const bars = values => "bars u 0 86 256 2 6 80 0 2 0 0.5 accent " + pack(values);
```

## API 12 quick start

Set `api=12` in `plugin.ini`. Each subscription returns a function that stops it. The example above uses three permissions.

- With `layer`, call `desk.layer.onVisibility(fn)` to receive the initial state and changes for each of your layers. Use `visible` to pause work and `reason` to distinguish occlusion, fullscreen, display power and removal.
- With `media`, call `desk.media.onProgress(fn)` for a snapshot on subscription, updates on playback changes and a tick each second during playback. Position and duration are in seconds. An absent session produces `null`.
- With `spectrum`, call `desk.media.onSpectrum({bands:64, fps:30}, fn)` for detailed frames. For waveform samples, also declare `waveform` and set `wave:true`. Without this permission the wave array stays empty. The single-callback form still returns five levels.
