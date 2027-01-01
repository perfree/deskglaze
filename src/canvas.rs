//! 插件面板与图层里的画布：分号隔开的绘图指令，坐标是画布自己的逻辑坐标。
//! 内容来自插件，逐条校验：不认识的、数值不对的跳过，条数和数值都有上限。
//! 保持与 API 4-11 完全兼容；API 12 起追加：主题色@alpha、内联线性渐变 g(angle,c1,c2[,c3[,c4]])、
//! rect/circle 柔光、line 圆头端点、rrect 旋转圆角矩形、curve 平滑曲线与渐变填充、cover 原生专辑封面。
use crate::gfx::*;

/// 一块画布最多的指令数、一条折线/曲线最多的点数
pub const MAX: usize = 800;
pub const TEXT_LIMIT: usize = 100;
const POINTS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Ink { Rgb(u32), Rgba(u32), Fg, Fg2, Accent, Track }

/// 纯色（可带透明乘数）或内联线性渐变（角度度数，2..=4 个色标）
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Paint {
    Solid(Ink, f32),
    Grad(f32, Vec<(f32, Ink, f32)>),
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Side { L, C, R }

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Op {
    Rect([f32; 5], Ink),
    RectEx([f32; 5], Paint, f32),
    RRect([f32; 6], Paint, f32),
    Line([f32; 5], Ink),
    LineEx([f32; 5], Paint, bool),
    Circle([f32; 3], Ink),
    CircleEx([f32; 3], Paint, f32),
    /** x y 半径 粗细 比例 */ Ring([f32; 5], Ink),
    Text([f32; 5], Side, Ink, String, bool),
    Poly(f32, Ink, Vec<(f32, f32)>),
    PolyEx(f32, Paint, Vec<(f32, f32)>),
    /** w stroke fill base_y tension glow points */
    Curve(f32, Paint, Option<Paint>, f32, f32, f32, Vec<(f32, f32)>),
    Icon([f32; 3], u32, Ink),
    /** x y 宽 高 圆角 文件名 */ Img([f32; 5], String),
    /** x y 宽 高 圆角 角度（复用宿主 media 专辑封面，仅限 permissions=media 插件） */ Cover([f32; 6]),
    /** x y 宽 高 列数 行数 第几格 文件名 [顺时针角度]：一张图里排好许多格，只画其中一格；宽写成负数是左右翻转 */ Sprite([f32; 7], String, f32),
    /** 批量音柱：mode ('u' 向上 / 'm' 镜像+倒影), [x0, y_base, span, gap, bar_w, up_max, dn_max, min_h, glow, rad_k], paint, vals(0..1) */
    Bars(u8, [f32; 10], Paint, Vec<f32>),
    /** 批量环形旋转柱（对称镜像半边值）：[cx, cy, ring_r, bar_w, min_h, span, glow], paint, half_vals(0..1) */
    RBars([f32; 7], Paint, Vec<f32>),
    /** 批量点阵网格（含底点/亮灯/峰值挂点）：[x0, y0, w, h, cols, rows], peak_paint, paint, vals(0..1), peaks(0..1) */
    MGrid([f32; 6], Paint, Paint, Vec<f32>, Vec<f32>),
    /** 等距 X 采样曲线：[w, x0, step, base_y, amp, tension, glow], stroke, fill, vals */
    CurveU([f32; 7], Paint, Option<Paint>, Vec<f32>),
}

fn u64_b64_val(b: u8) -> Option<u32> {
    Some(match b {
        b'A'..=b'Z' => (b - b'A') as u32,
        b'a'..=b'z' => (b - b'a' + 26) as u32,
        b'0'..=b'9' => (b - b'0' + 52) as u32,
        b'-' => 62,
        b'_' => 63,
        _ => return None,
    })
}
fn decode_u12_vals(s: &str, signed: bool, max_n: usize) -> Option<Vec<f32>> {
    let b = s.as_bytes();
    if b.is_empty() || b.len() % 2 != 0 { return None; }
    let n = b.len() / 2;
    if n > max_n { return None; }
    let mut out = Vec::with_capacity(n);
    for pair in b.chunks_exact(2) {
        let q = (u64_b64_val(pair[0])? << 6) | u64_b64_val(pair[1])?;
        let t = q as f32 * (1.0 / 4095.0);
        out.push(if signed { t * 2.0 - 1.0 } else { t });
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u32> {
    Some(match b {
        b'0'..=b'9' => (b - b'0') as u32,
        b'a'..=b'f' => (b - b'a' + 10) as u32,
        b'A'..=b'F' => (b - b'A' + 10) as u32,
        _ => return None,
    })
}
fn parse_hex(bytes: &[u8]) -> Option<u32> {
    let mut acc = 0u32;
    for &b in bytes { acc = (acc << 4) | hex_nibble(b)?; }
    Some(acc)
}
fn ink(s: &str) -> Option<Ink> {
    let bytes = s.as_bytes();
    if bytes.first() == Some(&b'#') {
        return match bytes.len() {
            7 => Some(Ink::Rgb(parse_hex(&bytes[1..])?)),
            9 => Some(Ink::Rgba(parse_hex(&bytes[1..])?)),
            _ => None,
        };
    }
    Some(match s {
        "fg" => Ink::Fg,
        "fg2" => Ink::Fg2,
        "accent" => Ink::Accent,
        "track" => Ink::Track,
        _ => return None,
    })
}

fn ink_alpha(s: &str) -> Option<(Ink, f32)> {
    match s.split_once('@') {
        Some((b, a)) => {
            let v = a.parse::<f32>().ok().filter(|n| n.is_finite())?.clamp(0.0, 1.0);
            let i = ink(b)?;
            if matches!(i, Ink::Rgba(_)) { return None; }
            Some((i, v))
        }
        None => Some((ink(s)?, 1.0)),
    }
}

fn paint(s: &str) -> Option<Paint> {
    if let Some(inner) = s.strip_prefix("g(").and_then(|t| t.strip_suffix(')')) {
        let mut parts = inner.split(',');
        let deg = parts.next()?.parse::<f32>().ok().filter(|n| n.is_finite())?.rem_euclid(360.0);
        let mut colors = Vec::with_capacity(4);
        for p in parts {
            if colors.len() >= 4 { return None; }
            colors.push(ink_alpha(p)?);
        }
        if colors.len() < 2 { return None; }
        let last = (colors.len() - 1) as f32;
        return Some(Paint::Grad(deg, colors.into_iter().enumerate().map(|(i, (c, a))| (i as f32 / last, c, a)).collect()));
    }
    let (c, a) = ink_alpha(s)?;
    Some(Paint::Solid(c, a))
}

pub(crate) fn op(s: &str) -> Option<Op> {
    let mut r = s;
    let ascii = s.is_ascii();
    // 取下一个词；剩下的原样留着，text 的文字里可以有空格
    let mut word = || {
        let t = if ascii { r.trim_ascii_start() } else { r.trim_start() };
        let end = if ascii { t.as_bytes().iter().position(u8::is_ascii_whitespace) }
            else { t.find(char::is_whitespace) }.unwrap_or(t.len());
        let (token, rest) = t.split_at(end);
        r = rest;
        (!token.is_empty()).then_some(token)
    };
    fn num(s: Option<&str>) -> Option<f32> { s?.parse::<f32>().ok().filter(|n| n.is_finite()).map(|n| n.clamp(-4000.0, 4000.0)) }
    fn glow_of(s: Option<&str>) -> f32 { s.and_then(|t| t.parse::<f32>().ok()).filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 24.0)).unwrap_or(0.0) }
    macro_rules! nums { ($n:expr) => {{ let mut a = [0f32; $n]; for x in &mut a { *x = num(word())?; } a }} }
    Some(match word()? {
        "rect" => {
            let a = nums!(5);
            let p = paint(word()?)?;
            let g = glow_of(word());
            if let (Paint::Solid(i, al), 0.0) = (&p, g) {
                if (*al - 1.0).abs() < 1e-4 { return Some(Op::Rect(a, *i)); }
            }
            Op::RectEx(a, p, g)
        }
        "rrect" => {
            let mut a = [0.0; 6];
            a[..5].copy_from_slice(&nums!(5));
            a[5] = word()?.parse::<f64>().ok().filter(|n| n.is_finite()).map(|d| d.rem_euclid(360.0) as f32)?;
            let p = paint(word()?)?;
            let g = glow_of(word());
            Op::RRect(a, p, g)
        }
        "line" => {
            let a = nums!(5);
            let p = paint(word()?)?;
            let round = matches!(word(), Some("round"));
            if let (Paint::Solid(i, al), false) = (&p, round) {
                if (*al - 1.0).abs() < 1e-4 { return Some(Op::Line(a, *i)); }
            }
            Op::LineEx(a, p, round)
        }
        "circle" => {
            let a = nums!(3);
            let p = paint(word()?)?;
            let g = glow_of(word());
            if let (Paint::Solid(i, al), 0.0) = (&p, g) {
                if (*al - 1.0).abs() < 1e-4 { return Some(Op::Circle(a, *i)); }
            }
            Op::CircleEx(a, p, g)
        }
        "ring" => Op::Ring(nums!(5), ink(word()?)?),
        style @ ("text" | "bold") => {
            let a = nums!(5);
            let side = match word()? { "l" => Side::L, "c" => Side::C, "r" => Side::R, _ => return None };
            let c = ink(word()?)?;
            let t: String = r.trim().chars().filter(|c| !c.is_control()).take(TEXT_LIMIT).collect();
            if t.is_empty() { return None; }
            Op::Text(a, side, c, t, style == "bold")
        }
        "poly" => {
            let (w, p) = (num(word())?, paint(word()?)?);
            let mut v = vec![];
            while let (true, Some(x)) = (v.len() < POINTS, word()) { v.push((num(Some(x))?, num(word())?)); }
            if v.len() < 2 { return None; }
            if let Paint::Solid(i, al) = &p {
                if (*al - 1.0).abs() < 1e-4 { return Some(Op::Poly(w, *i, v)); }
            }
            Op::PolyEx(w, p, v)
        }
        "curve" => {
            let w = num(word())?;
            let stroke = paint(word()?)?;
            let fill_tok = word()?;
            let fill = if fill_tok == "none" { None } else { Some(paint(fill_tok)?) };
            let base_y = num(word())?;
            let tension = num(word())?.clamp(0.0, 1.5);
            let glow = num(word())?.clamp(0.0, 24.0);
            let mut v = vec![];
            while let (true, Some(x)) = (v.len() < POINTS, word()) { v.push((num(Some(x))?, num(word())?)); }
            if v.len() < 2 { return None; }
            Op::Curve(w, stroke, fill, base_y, tension, glow, v)
        }
        "icon" => Op::Icon(nums!(3), crate::plugin::hex(word()?).filter(|c| (0xE000..=0xF8FF).contains(c))?, ink(word()?)?),
        "sprite" => {
            let a = nums!(7);
            let f = word().filter(|s| crate::panel::name_ok(s))?;
            if a[0..4].iter().any(|n| n.abs() > 4000.0) || a[2] == 0.0 || a[3] <= 0.0 || !(1.0..=64.0).contains(&a[4]) || !(1.0..=64.0).contains(&a[5]) || !(0.0..a[4].floor() * a[5].floor()).contains(&a[6]) { return None; }
            let deg = word().and_then(|s| s.parse::<f64>().ok()).filter(|n| n.is_finite()).map(|d| d.rem_euclid(360.0) as f32).unwrap_or(0.0);
            Op::Sprite(a, f.into(), deg)
        }
        "img" => {
            let a = nums!(5);
            let f = word().filter(|s| crate::panel::name_ok(s))?;
            Op::Img(a, f.into())
        }
        "cover" => {
            let mut a = [0f32; 6];
            for x in &mut a[..5] { *x = num(word())?; }
            if a[2] <= 0.0 || a[3] <= 0.0 { return None; }
            a[5] = word().and_then(|s| s.parse::<f64>().ok()).filter(|n| n.is_finite()).map(|d| d.rem_euclid(360.0) as f32).unwrap_or(0.0);
            Op::Cover(a)
        }
        "bars" => {
            let mode = match word()? { "u" => b'u', "m" => b'm', _ => return None };
            let mut a = nums!(10);
            a[8] = a[8].clamp(0.0, 24.0);
            a[9] = a[9].clamp(0.0, 0.5);
            if a[2] <= 0.0 || a[4] <= 0.0 { return None; }
            let p = paint(word()?)?;
            let vals = decode_u12_vals(word()?, false, POINTS)?;
            Op::Bars(mode, a, p, vals)
        }
        "rbars" => {
            let mut a = nums!(7);
            a[6] = a[6].clamp(0.0, 24.0);
            if a[3] <= 0.0 || a[2] < 0.0 { return None; }
            let p = paint(word()?)?;
            let vals = decode_u12_vals(word()?, false, POINTS / 2)?;
            Op::RBars(a, p, vals)
        }
        "mgrid" => {
            let a = nums!(6);
            let cols = a[4].floor() as usize;
            let rows = a[5].floor() as usize;
            if a[2] <= 0.0 || a[3] <= 0.0 || cols == 0 || rows == 0 || cols > 64 || rows > 32 || cols * rows > 1024 { return None; }
            let peak_p = paint(word()?)?;
            let p = paint(word()?)?;
            let vals = decode_u12_vals(word()?, false, cols)?;
            let peaks = decode_u12_vals(word()?, false, cols)?;
            if vals.len() != cols || peaks.len() != cols { return None; }
            Op::MGrid(a, peak_p, p, vals, peaks)
        }
        "curveu" => {
            let mut a = nums!(7);
            a[5] = a[5].clamp(0.0, 1.5);
            a[6] = a[6].clamp(0.0, 24.0);
            let stroke = paint(word()?)?;
            let fill_tok = word()?;
            let fill = if fill_tok == "none" { None } else { Some(paint(fill_tok)?) };
            let signed = matches!(word(), Some("1"));
            let vals = decode_u12_vals(word()?, signed, POINTS)?;
            if vals.len() < 2 { return None; }
            Op::CurveU(a, stroke, fill, vals)
        }
        _ => return None,
    })
}
pub fn parse(s: &str) -> Vec<Op> { s.split(';').filter_map(op).take(MAX).collect() }

/// 整张动作图要多大的：取整到 2 的幂，忽大忽小时不会每帧重新读一份
fn sheet([_, _, w, h, c, r, _]: &[f32; 7], k: f32) -> i32 { (((w.abs() * c.floor()).max(h * r.floor()) * k).ceil().clamp(64.0, 2048.0) as u32).next_power_of_two() as i32 }
/// 图片要多大的：小的照实，大的往上取整成几档，慢慢放大时不会每个大小都读一份。只会取大，不会变糊
fn photo([_, _, w, h, _]: &[f32; 5], k: f32) -> i32 {
    let n = (w.max(*h) * k).ceil().clamp(8.0, 512.0) as u32;
    n.next_multiple_of(match n { 0..=32 => 1, 33..=128 => 8, 129..=256 => 16, _ => 32 }) as i32
}
/// 画这些指令要用到的图片：(文件名, 大小)
pub fn pics(v: &[Op], k: f32, scale: f32) -> impl Iterator<Item = (&str, i32)> {
    v.iter().filter_map(move |o| match o { Op::Img(a, f) if a[2] > 0.0 && a[3] > 0.0 => Some((f.as_str(), photo(a, k * scale))), Op::Sprite(a, f, _) => Some((f.as_str(), sheet(a, k * scale))), _ => None })
}
/// 指令中是否用到了原生专辑封面
pub fn uses_cover(v: &[Op]) -> bool { v.iter().any(|o| matches!(o, Op::Cover(_))) }

fn resolve_ink(g: &Gfx, i: Ink) -> C {
    match i {
        Ink::Rgb(x) => rgba(x, 1.0),
        Ink::Rgba(x) => rgba(x >> 8, (x & 255) as f32 / 255.0),
        Ink::Fg => g.fg(),
        Ink::Fg2 => g.fg2(),
        Ink::Accent => g.accent,
        Ink::Track => g.track(),
    }
}
struct ResolvedGrad { deg: f32, len: usize, stops: [(f32, C); 4] }
impl ResolvedGrad {
    fn as_slice(&self) -> (f32, &[(f32, C)]) { (self.deg, &self.stops[..self.len]) }
}
fn lerp_c(a: C, b: C, t: f32) -> C {
    C { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: a.a + (b.a - a.a) * t }
}
fn sample_grad(rg: &ResolvedGrad, t: f32) -> C {
    if rg.len <= 1 { return rg.stops[0].1; }
    let u = t.clamp(0.0, 1.0) * (rg.len - 1) as f32;
    let i = (u.floor() as usize).min(rg.len - 2);
    lerp_c(rg.stops[i].1, rg.stops[i + 1].1, u - i as f32)
}
fn resolve_paint(g: &Gfx, p: &Paint, mul_a: f32) -> (C, Option<ResolvedGrad>) {
    match p {
        Paint::Solid(i, a) => {
            let c = resolve_ink(g, *i);
            (C { a: c.a * a * mul_a, ..c }, None)
        }
        Paint::Grad(deg, stops) => {
            let mut out = [(0.0f32, rgba(0, 0.0)); 4];
            let n = stops.len().min(4);
            for (dst, &(pos, i, a)) in out.iter_mut().zip(stops.iter().take(n)) {
                let c = resolve_ink(g, i);
                *dst = (pos, C { a: c.a * a * mul_a, ..c });
            }
            (out[0].1, Some(ResolvedGrad { deg: *deg, len: n, stops: out }))
        }
    }
}

/// 兼容原有 6 参数调用（面板/灵动岛等）
#[track_caller]
pub fn draw(g: &Gfx, r: R, k: f32, scale: f32, v: &[Op], pic: impl FnMut(&str, i32) -> Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap>) {
    draw_with_cover(g, r, k, scale, v, pic, None);
}

/// 画在 r 里，k 是逻辑坐标到界面坐标的倍数；cover 仅在插件拥有 media 权限时传入
#[track_caller]
pub fn draw_with_cover(
    g: &Gfx,
    r: R,
    k: f32,
    scale: f32,
    v: &[Op],
    mut pic: impl FnMut(&str, i32) -> Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
    cover: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
) {
    if g.dry.get() || crate::raster::composite(g, r, k, scale, v) { return; }
    let c = |i: Ink| resolve_ink(g, i);
    let (x, y) = (|v: f32| r.x + v * k, |v: f32| r.y + v * k);
    let size = |n: f32| ((n * k).clamp(4.0, 120.0) * 2.0).round() / 2.0;
    let thick = |n: f32| (n * k).clamp(0.3, 100.0);
    let mut pts_buf: Vec<(f32, f32)> = Vec::new();
    g.clip(Some(r));
    for o in v {
        match o {
            Op::Rect([a, b, w, h, rad], i) => g.fill(R::new(x(*a), y(*b), w * k, h * k), (rad * k).clamp(0.0, (w.min(*h) * k / 2.0).max(0.0)), c(*i)),
            Op::RectEx([a, b, w, h, rad], p, glow) => {
                let (rw, rh) = (*w * k, *h * k);
                if rw <= 0.0 || rh <= 0.0 { continue; }
                let rr = R::new(x(*a), y(*b), rw, rh);
                let rd = (*rad * k).clamp(0.0, (rw.min(rh) / 2.0).max(0.0));
                if *glow > 0.0 {
                    let gs = *glow * k;
                    for (pad, mul) in [(gs, 0.12), (gs * 0.45, 0.24)] {
                        let gr = R::new(rr.x - pad, rr.y - pad, rr.w + pad * 2.0, rr.h + pad * 2.0);
                        let (sc, grad) = resolve_paint(g, p, mul);
                        if let Some(ref rg) = grad { g.fill_grad(gr, rd + pad, rg.deg, &rg.stops[..rg.len]); }
                        else { g.fill(gr, rd + pad, sc); }
                    }
                }
                let (sc, grad) = resolve_paint(g, p, 1.0);
                if let Some(ref rg) = grad { g.fill_grad(rr, rd, rg.deg, &rg.stops[..rg.len]); }
                else { g.fill(rr, rd, sc); }
            }
            Op::RRect([cx, cy, w, h, rad, deg], p, glow) => {
                let (rw, rh) = (*w * k, *h * k);
                if rw <= 0.0 || rh <= 0.0 { continue; }
                let (px, py) = (x(*cx), y(*cy));
                let rd = (*rad * k).clamp(0.0, (rw.min(rh) / 2.0).max(0.0));
                let gs = if *glow > 0.0 { *glow * k } else { 0.0 };
                g.rrect_passes(px, py, rw, rh, *deg, gs, |draw_one| {
                    if gs > 0.0 {
                        for (pad, mul) in [(gs, 0.12), (gs * 0.45, 0.24)] {
                            let (sc, grad) = resolve_paint(g, p, mul);
                            draw_one(rw + pad * 2.0, rh + pad * 2.0, rd + pad, sc, grad.as_ref().map(ResolvedGrad::as_slice));
                        }
                    }
                    let (sc, grad) = resolve_paint(g, p, 1.0);
                    draw_one(rw, rh, rd, sc, grad.as_ref().map(ResolvedGrad::as_slice));
                });
            }
            Op::Line([a, b, a2, b2, w], i) => g.poly(&[(x(*a), y(*b)), (x(*a2), y(*b2))], c(*i), thick(*w)),
            Op::LineEx([a, b, a2, b2, w], p, round) => {
                let (sc, grad) = resolve_paint(g, p, 1.0);
                g.line_ex((x(*a), y(*b)), (x(*a2), y(*b2)), thick(*w), *round, sc, grad.as_ref().map(ResolvedGrad::as_slice));
            }
            Op::Circle([a, b, n], i) => if *n > 0.0 { g.circle(x(*a), y(*b), n * k, c(*i)) },
            Op::CircleEx([a, b, n], p, glow) => {
                let rr = *n * k;
                if rr <= 0.0 { continue; }
                let (px, py) = (x(*a), y(*b));
                if *glow > 0.0 {
                    let gs = *glow * k;
                    for (pad, mul) in [(gs, 0.12), (gs * 0.45, 0.26)] {
                        let (sc, grad) = resolve_paint(g, p, mul);
                        if let Some(ref rg) = grad { g.circle_grad(px, py, rr + pad, rg.deg, &rg.stops[..rg.len]); }
                        else { g.circle(px, py, rr + pad, sc); }
                    }
                }
                let (sc, grad) = resolve_paint(g, p, 1.0);
                if let Some(ref rg) = grad { g.circle_grad(px, py, rr, rg.deg, &rg.stops[..rg.len]); }
                else { g.circle(px, py, rr, sc); }
            }
            Op::Ring([a, b, n, w, p], i) => if *n > 0.0 && *p > 0.0 { g.arc((x(*a), y(*b)), n * k, *p, c(*i), thick(*w)) },
            Op::Text([a, b, w, h, n], s, i, t, bold) => g.text(t, R::new(x(*a), y(*b), (w * k).max(1.0), (h * k).max(1.0)), size(*n), *bold, match s { Side::L => Al::L, Side::C => Al::C, Side::R => Al::R }, c(*i)),
            Op::Poly(w, i, p) => {
                pts_buf.clear();
                pts_buf.extend(p.iter().map(|q| (x(q.0), y(q.1))));
                g.poly(&pts_buf, c(*i), thick(*w));
            }
            Op::PolyEx(w, p, pts) => {
                pts_buf.clear();
                pts_buf.extend(pts.iter().map(|q| (x(q.0), y(q.1))));
                let (sc, grad) = resolve_paint(g, p, 1.0);
                g.poly_ex(&pts_buf, thick(*w), true, sc, grad.as_ref().map(ResolvedGrad::as_slice));
            }
            Op::Curve(w, stroke_p, fill_p, base_y, tension, glow, pts) => {
                pts_buf.clear();
                pts_buf.extend(pts.iter().map(|q| (x(q.0), y(q.1))));
                let by = y(*base_y);
                let sw = thick(*w);
                if let Some(fp) = fill_p {
                    let (fc, fgrad) = resolve_paint(g, fp, 1.0);
                    g.curve_fill(&pts_buf, *tension, by, fc, fgrad.as_ref().map(ResolvedGrad::as_slice));
                }
                if *w > 0.0 {
                    let gs = if *glow > 0.0 { *glow * k } else { 0.0 };
                    let bb = Gfx::curve_bounds(&pts_buf, *tension, None);
                    if !g.out(bb, sw + gs * 1.4) {
                        if let Some(geo) = g.build_curve(&pts_buf, *tension, None) {
                            if gs > 0.0 {
                                for (add_w, mul) in [(gs * 1.4, 0.14), (gs * 0.6, 0.28)] {
                                    let (sc, sgrad) = resolve_paint(g, stroke_p, mul);
                                    g.curve_stroke_geo(&geo, bb, sw + add_w, sc, sgrad.as_ref().map(ResolvedGrad::as_slice));
                                }
                            }
                            let (sc, sgrad) = resolve_paint(g, stroke_p, 1.0);
                            g.curve_stroke_geo(&geo, bb, sw, sc, sgrad.as_ref().map(ResolvedGrad::as_slice));
                        }
                    }
                }
            }
            Op::Icon([a, b, n], q, i) => { let n = size(*n); g.glyph(*q, R::new(x(*a) - n * 0.2, y(*b) - n * 0.2, n * 1.4, n * 1.4), n, c(*i)) }
            Op::Sprite(q, f, deg) => if let Some(bm) = pic(f, sheet(q, k * scale)) {
                let [a, b, w, h, cols, rows, n] = *q;
                g.sprite(&bm, R::new(x(a), y(b), w.abs() * k, h * k), (cols as u32, rows as u32, n as u32), w < 0.0, *deg);
            },
            Op::Img([a, b, w, h, rad], f) => if *w > 0.0 && *h > 0.0 {
                if let Some(bm) = pic(f, photo(&[*a, *b, *w, *h, *rad], k * scale)) {
                    let q = R::new(x(*a), y(*b), w * k, h * k);
                    let rd = (rad * k).clamp(0.0, (q.w.min(q.h) / 2.0).max(0.0));
                    if rd > 0.0 { g.image_round(&bm, q, rd); } else { g.image(&bm, q, 1.0); }
                }
            }
            Op::Cover([a, b, w, h, rad, deg]) => if let Some(bm) = cover {
                let q = R::new(x(*a), y(*b), w * k, h * k);
                let rd = (rad * k).clamp(0.0, (q.w.min(q.h) / 2.0).max(0.0));
                g.image_round_rot(bm, q, rd, *deg);
            },
            Op::Bars(mode, [x0, y_base, _span, gap, bar_w, up_max, dn_max, min_h, glow, rad_k], p, vals) => {
                let n = vals.len();
                if n == 0 { continue; }
                let bw = *bar_w * k;
                let gp = *gap * k;
                let um = *up_max * k;
                let dm = *dn_max * k;
                let mh = *min_h * k;
                let by = y(*y_base);
                let bx0 = x(*x0);
                let gs = if *glow > 0.0 { *glow * k } else { 0.0 };
                let (base_c, grad) = resolve_paint(g, p, 1.0);
                let inv_n = if n > 1 { 1.0 / (n - 1) as f32 } else { 0.0 };
                if *mode == b'm' {
                    let mdh = mh * 0.8;
                    for (i, &v) in vals.iter().enumerate() {
                        let px = bx0 + i as f32 * (bw + gp);
                        let uh = (v * um).max(mh);
                        let dh = (v * dm).max(mdh);
                        let rad = bw.min(uh) * *rad_k;
                        let drad = bw.min(dh) * *rad_k;
                        let col = if let Some(ref rg) = grad { sample_grad(rg, i as f32 * inv_n) } else { base_c };
                        let rr = R::new(px, by - uh, bw, uh);
                        if gs > 0.0 {
                            for (pad, mul) in [(gs, 0.12), (gs * 0.45, 0.24)] {
                                g.fill(R::new(rr.x - pad, rr.y - pad, rr.w + pad * 2.0, rr.h + pad * 2.0), rad + pad, C { a: col.a * mul, ..col });
                            }
                        }
                        g.fill(rr, rad, col);
                        g.fill(R::new(px, by + 2.0 * k, bw, dh), drad, C { a: col.a * 0.24, ..col });
                    }
                } else {
                    let gp0 = (gs > 0.0).then(|| (gs, resolve_paint(g, p, 0.12)));
                    let gp1 = (gs > 0.0).then(|| (gs * 0.45, resolve_paint(g, p, 0.24)));
                    for (i, &v) in vals.iter().enumerate() {
                        let px = bx0 + i as f32 * (bw + gp);
                        let bh = (v * um).max(mh);
                        let rad = bw.min(bh) * *rad_k;
                        let rr = R::new(px, by - bh, bw, bh);
                        for gp_opt in [&gp0, &gp1] {
                            if let Some((pad, (sc, ref gr))) = gp_opt {
                                let g_rect = R::new(rr.x - *pad, rr.y - *pad, rr.w + *pad * 2.0, rr.h + *pad * 2.0);
                                if let Some(ref rg) = gr { g.fill_grad(g_rect, rad + *pad, rg.deg, &rg.stops[..rg.len]); }
                                else { g.fill(g_rect, rad + *pad, *sc); }
                            }
                        }
                        if let Some(ref rg) = grad { g.fill_grad(rr, rad, rg.deg, &rg.stops[..rg.len]); }
                        else { g.fill(rr, rad, base_c); }
                    }
                }
            }
            Op::RBars([cx, cy, ring_r, bar_w, min_h, span, glow], p, half_vals) => {
                let half = half_vals.len();
                if half == 0 { continue; }
                let n = half * 2;
                let (pcx, pcy) = (x(*cx), y(*cy));
                let rr0 = *ring_r * k;
                let bw = *bar_w * k;
                let brad = bw * 0.5;
                let mh = *min_h * k;
                let sp = *span * k;
                let gs = if *glow > 0.0 { *glow * k } else { 0.0 };
                let (base_c, grad) = resolve_paint(g, p, 1.0);
                let inv_h = if half > 1 { 1.0 / (half - 1) as f32 } else { 0.0 };
                let step_deg = 360.0 / n as f32;
                for i in 0..n {
                    let idx = if i < half { i } else { n - 1 - i };
                    let v = half_vals[idx];
                    let angle_deg = i as f32 * step_deg - 90.0;
                    let rad = angle_deg.to_radians();
                    let (ca, sa) = (rad.cos(), rad.sin());
                    let bh = mh + v * sp;
                    let dist = rr0 + bh * 0.5;
                    let bx = pcx + ca * dist;
                    let by = pcy + sa * dist;
                    let col = if let Some(ref rg) = grad { sample_grad(rg, idx as f32 * inv_h) } else { base_c };
                    let gg = if v > 0.42 { gs } else { 0.0 };
                    g.rrect_passes(bx, by, bw, bh, angle_deg + 90.0, gg, |draw_one| {
                        if gg > 0.0 {
                            for (pad, mul) in [(gg, 0.12), (gg * 0.45, 0.24)] {
                                draw_one(bw + pad * 2.0, bh + pad * 2.0, brad + pad, C { a: col.a * mul, ..col }, None);
                            }
                        }
                        draw_one(bw, bh, brad, col, None);
                    });
                }
            }
            Op::MGrid([x0, y0, w, h, cols_f, rows_f], peak_p, p, vals, peaks) => {
                let cols = cols_f.floor() as usize;
                let rows = rows_f.floor() as usize;
                let pad_x = 12.0 * k;
                let pad_y = 10.0 * k;
                let bx = x(*x0);
                let by = y(*y0);
                let bw = *w * k;
                let bh = *h * k;
                let cell_w = (bw - pad_x * 2.0) / cols as f32;
                let cell_h = (bh - pad_y * 2.0) / rows as f32;
                let rad = cell_w.min(cell_h) * 0.34;
                let r_dim = rad * 0.78;
                let r_peak = rad * 0.9;
                let dim_c = C { a: g.fg().a * 0.08, ..g.fg() };
                let (peak_c, peak_g) = resolve_paint(g, peak_p, 1.0);
                let peak_col = if let Some(ref rg) = peak_g { rg.stops[0].1 } else { peak_c };
                let (base_c, grad) = resolve_paint(g, p, 1.0);
                let inv_r = if rows > 1 { 1.0 / (rows - 1) as f32 } else { 0.0 };
                let mut row_cols = [rgba(0, 0.0); 32];
                for (row, dst) in row_cols.iter_mut().take(rows).enumerate() {
                    *dst = if let Some(ref rg) = grad { sample_grad(rg, row as f32 * inv_r) } else { base_c };
                }
                for col in 0..cols {
                    let cx = bx + pad_x + (col as f32 + 0.5) * cell_w;
                    let lit = (vals[col] * rows as f32).round() as usize;
                    let pk_v = peaks[col];
                    let has_pk = pk_v > 0.08;
                    let pk_row = ((pk_v * rows as f32).floor() as usize).min(rows - 1);
                    for row in 0..rows {
                        let cy = by + bh - pad_y - (row as f32 + 0.5) * cell_h;
                        if row < lit {
                            let rc = row_cols[row];
                            if row + 2 >= rows {
                                let gs = 3.0 * k;
                                g.circle(cx, cy, rad + gs, C { a: rc.a * 0.12, ..rc });
                                g.circle(cx, cy, rad + gs * 0.45, C { a: rc.a * 0.26, ..rc });
                            }
                            g.circle(cx, cy, rad, rc);
                        } else if has_pk && row == pk_row {
                            let gs = 3.0 * k;
                            g.circle(cx, cy, r_peak + gs, C { a: peak_col.a * 0.12, ..peak_col });
                            g.circle(cx, cy, r_peak + gs * 0.45, C { a: peak_col.a * 0.26, ..peak_col });
                            g.circle(cx, cy, r_peak, peak_col);
                        } else {
                            g.circle(cx, cy, r_dim, dim_c);
                        }
                    }
                }
            }
            Op::CurveU([w, x0, step, base_y, amp, tension, glow], stroke_p, fill_p, vals) => {
                pts_buf.clear();
                let sx = *x0;
                let st = *step;
                let by0 = *base_y;
                let am = *amp;
                pts_buf.extend(vals.iter().enumerate().map(|(i, &val)| (x(sx + i as f32 * st), y(by0 - val * am))));
                let by = y(by0);
                let sw = thick(*w);
                if let Some(fp) = fill_p {
                    let (fc, fgrad) = resolve_paint(g, fp, 1.0);
                    g.curve_fill(&pts_buf, *tension, by, fc, fgrad.as_ref().map(ResolvedGrad::as_slice));
                }
                if *w > 0.0 {
                    let gs = if *glow > 0.0 { *glow * k } else { 0.0 };
                    let bb = Gfx::curve_bounds(&pts_buf, *tension, None);
                    if !g.out(bb, sw + gs * 1.4) {
                        if let Some(geo) = g.build_curve(&pts_buf, *tension, None) {
                            if gs > 0.0 {
                                for (add_w, mul) in [(gs * 1.4, 0.14), (gs * 0.6, 0.28)] {
                                    let (sc, sgrad) = resolve_paint(g, stroke_p, mul);
                                    g.curve_stroke_geo(&geo, bb, sw + add_w, sc, sgrad.as_ref().map(ResolvedGrad::as_slice));
                                }
                            }
                            let (sc, sgrad) = resolve_paint(g, stroke_p, 1.0);
                            g.curve_stroke_geo(&geo, bb, sw, sc, sgrad.as_ref().map(ResolvedGrad::as_slice));
                        }
                    }
                }
            }
        }
    }
    g.clip(None);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ops() {
        assert_eq!(parse("rect 0 0 10 10 4 #FF0000; circle 5 5 2 fg"), [Op::Rect([0.0, 0.0, 10.0, 10.0, 4.0], Ink::Rgb(0xFF0000)), Op::Circle([5.0, 5.0, 2.0], Ink::Fg)]);
        assert_eq!(ink("#00aaFF80"), Some(Ink::Rgba(0x00AAFF80)));
        assert_eq!(ink("#00aaFFGG"), None);
        assert!(matches!(parse("bold 0 0 40 30 14 c accent 19").as_slice(), [Op::Text(_, _, _, _, true)]));
        assert_eq!(parse("text 0 1 50 20 12 c accent 你好 世界"), [Op::Text([0.0, 1.0, 50.0, 20.0, 12.0], Side::C, Ink::Accent, "你好 世界".into(), false)]);
        assert_eq!(parse("poly 2 track 0 0 5 5 9 1"), [Op::Poly(2.0, Ink::Track, vec![(0.0, 0.0), (5.0, 5.0), (9.0, 1.0)])]);
        assert_eq!(parse("icon 1 2 16 E916 fg2"), [Op::Icon([1.0, 2.0, 16.0], 0xE916, Ink::Fg2)]);
        assert_eq!(parse("img 1 2 20 20 4 logo.png; img 1 2 20 20 4 ../bad.png"), [Op::Img([1.0, 2.0, 20.0, 20.0, 4.0], "logo.png".into())]);
        assert_eq!(
            parse("sprite 0 1 -20 10 4 2 7 a.png; sprite 0 1 20 10 4 2 7 a.png 90; sprite 0 1 20 10 4 2 7 a.png 4320; sprite 0 1 20 10 4 2 7 a.png 4410; sprite 0 1 20 10 4 2 7 a.png -90; sprite 0 1 20 10 4 2 7 a.png NaN; sprite 0 1 20 10 4 2 8 a.png; sprite 0 1 20 10 0 2 0 a.png"),
            [
                Op::Sprite([0.0, 1.0, -20.0, 10.0, 4.0, 2.0, 7.0], "a.png".into(), 0.0),
                Op::Sprite([0.0, 1.0, 20.0, 10.0, 4.0, 2.0, 7.0], "a.png".into(), 90.0),
                Op::Sprite([0.0, 1.0, 20.0, 10.0, 4.0, 2.0, 7.0], "a.png".into(), 0.0),
                Op::Sprite([0.0, 1.0, 20.0, 10.0, 4.0, 2.0, 7.0], "a.png".into(), 90.0),
                Op::Sprite([0.0, 1.0, 20.0, 10.0, 4.0, 2.0, 7.0], "a.png".into(), 270.0),
                Op::Sprite([0.0, 1.0, 20.0, 10.0, 4.0, 2.0, 7.0], "a.png".into(), 0.0),
            ]
        );
        assert_eq!(parse("sprite 0 0 -20 10 4 2 7 a.png 36000000090"), parse("sprite 0 0 -20 10 4 2 7 a.png 90"));
        assert_eq!(pics(&parse("sprite 0 0 20 10 4 2 7 a.png; rect 0 0 1 1 1 fg; img 0 0 30 20 0 b.png"), 1.0, 1.5).collect::<Vec<_>>(), [("a.png", 128), ("b.png", 48)]);
        let all: Vec<i32> = (1..700).map(|n| photo(&[0.0, 0.0, n as f32, 1.0, 0.0], 1.0)).collect();
        assert!(all.iter().zip(1..).all(|(p, n)| (n.clamp(8, 512)..=(n * 5 / 4).clamp(8, 512)).contains(p)) && all.is_sorted());
        let set: std::collections::BTreeSet<i32> = all.into_iter().collect();
        assert!(set.len() < 60 && set.iter().map(|n| n * n * 4).sum::<i32>() < 8 << 20);
        assert_eq!(parse("; blob 1; rect 1 2 3; circle NaN 1 1 fg; circle inf 1 1 fg; circle 1 1 1 red; circle 1 1 1 #12; poly 1 fg 1 1 2; poly 1 fg 1 1; text 0 0 1 1 9 l fg ; line 0 0 1 1 1 fg").len(), 1);
        assert_eq!(parse("circle 9e9 -9e9 1 fg"), [Op::Circle([4000.0, -4000.0, 1.0], Ink::Fg)]);
        assert_eq!(parse(&"circle 1 1 1 fg;".repeat(1200)).len(), MAX);
        let long = format!("poly 1 fg{}", " 1 2".repeat(900));
        assert!(matches!(&parse(&long)[..], [Op::Poly(_, _, v)] if v.len() == POINTS));
    }
    #[test]
    fn api12_ops_and_paints() {
        assert_eq!(parse("　circle　5\u{a0}5 2 fg"), parse("circle 5 5 2 fg"));
        let pts = [(0., 100.), (5., 0.), (10., 0.), (15., 100.)];
        assert!(Gfx::curve_bounds(&pts, 1.5, None).y <= -25.);
        let fill = Gfx::curve_bounds(&pts, 1.5, Some(130.));
        assert!(fill.y <= -25. && fill.y + fill.h >= 130.);
        assert_eq!(ink_alpha("accent@0.5"), Some((Ink::Accent, 0.5)));
        assert_eq!(ink_alpha("fg@9"), Some((Ink::Fg, 1.0)));
        assert_eq!(ink_alpha("#12345678@0.5"), None);
        assert!(matches!(paint("g(0,#FF0000,#00FF00,#0000FF80)"), Some(Paint::Grad(d, v)) if d == 0.0 && v.len() == 3));
        assert!(paint("g(0,#FF0000)").is_none());
        assert!(matches!(&parse("rect 0 0 10 20 5 #FF2E97 6")[..], [Op::RectEx(_, Paint::Solid(Ink::Rgb(0xFF2E97), 1.0), 6.0)]));
        assert!(matches!(&parse("rrect 50 50 4 18 2 -90 g(90,#FF00FF,#00FFFF) 6")[..], [Op::RRect([50.0, 50.0, 4.0, 18.0, 2.0, 270.0], Paint::Grad(90.0, _), 6.0)]));
        assert_eq!(parse("rrect 50 50 4 18 2 36000000090 #FFFFFF 0"), parse("rrect 50 50 4 18 2 90 #FFFFFF 0"));
        assert!(matches!(&parse("line 0 0 10 10 2 accent@0.6 round")[..], [Op::LineEx(_, Paint::Solid(Ink::Accent, 0.6), true)]));
        assert!(matches!(&parse("curve 2 g(0,#FF2E97,#37CFFF) g(90,#8A5CFF80,#8A5CFF00) 80 0.8 5 0 60 20 30 40 50")[..], [Op::Curve(2.0, Paint::Grad(0.0, _), Some(Paint::Grad(90.0, _)), 80.0, 0.8, 5.0, pts)] if pts.len() == 3));
        assert!(matches!(&parse("curve 2 fg none 80 1.0 0 0 60 20 30")[..], [Op::Curve(_, _, None, _, _, _, pts)] if pts.len() == 2));
        assert!(uses_cover(&parse("cover 10 10 60 60 30 36000000090")));
        assert_eq!(parse("cover 10 10 60 60 30 36000000090"), parse("cover 10 10 60 60 30 90"));
        assert!(parse("cover 10 10 0 60 30 0").is_empty());
        assert!(parse("curve 2 fg none 80 1.0 0 0 60").is_empty());
        let long = format!("curve 1 fg none 10 1 0{}", " 1 2".repeat(400));
        assert!(matches!(&parse(&long)[..], [Op::Curve(_, _, _, _, _, _, v)] if v.len() == POINTS));
        assert!(matches!(&parse("bars m 6 66 1900 1.8 5.6 52 37 3 0 0.5 g(0,#FF2E97,#38D3F5) AA__gA")[..], [Op::Bars(b'm', _, Paint::Grad(_, _), v)] if v.len() == 3 && v[0] == 0.0 && (v[1] - 1.0).abs() < 1e-4 && (v[2] - 0.5).abs() < 0.01));
        assert!(matches!(&parse("rbars 130 130 82 4 4 39 3.2 g(0,#FF2E97,#38D3F5) AA__")[..], [Op::RBars(_, _, v)] if v.len() == 2));
        assert!(matches!(&parse("mgrid 0 0 480 112 2 8 #FF2E97 g(0,#FF2E97,#38D3F5) AA__ __AA")[..], [Op::MGrid(_, _, _, v, p)] if v.len() == 2 && p.len() == 2));
        assert!(parse("mgrid 0 0 480 112 2 8 #FF2E97 #38D3F5 AA __AA").is_empty());
        assert!(matches!(&parse("curveu 2.6 0 8 60 48 0.92 6 g(0,#FF2E97,#38D3F5) none 1 AA__")[..], [Op::CurveU(_, _, None, v)] if (v[0] + 1.0).abs() < 1e-4 && (v[1] - 1.0).abs() < 1e-4));
        assert!(parse("bars m 6 66 1900 1.8 5.6 52 37 3 0 0.5 #FFFFFF AAA").is_empty());
    }
}
