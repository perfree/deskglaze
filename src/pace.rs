//! 合成器异常时也要让界面线程回去处理消息。
use std::sync::{mpsc::{sync_channel, SyncSender}, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Dwm::DwmFlush;

// 30 Hz 的显示器一帧约 33 ms。
const LIMIT: Duration = Duration::from_millis(40);
type Wait = unsafe extern "system" fn(u32, *const core::ffi::c_void, u32) -> u32;

pub fn vsync() {
    static CLOCK: OnceLock<Option<Wait>> = OnceLock::new();
    let clock = CLOCK.get_or_init(|| unsafe {
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        if std::env::var("DESKGLAZE_PACE").as_deref() == Ok("flush") { return None; }
        let f = GetProcAddress(LoadLibraryW(windows::core::w!("dcomp.dll")).ok()?, windows::core::s!("DCompositionWaitForCompositorClock"))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, Wait>(f))
    });
    let start = Instant::now();
    // Win11 时钟超时、关屏或出错时直接按刷新率补足一帧，不再去等同一个合成器。
    let ok = match clock {
        Some(f) => unsafe { f(0, std::ptr::null(), LIMIT.as_millis() as u32) == 0 },
        None => flush(),
    };
    if !ok {
        let hz = crate::view::HZ.load(std::sync::atomic::Ordering::Relaxed).clamp(30, 360);
        let frame = Duration::from_secs_f64(1.0 / hz as f64);
        if let Some(left) = frame.checked_sub(start.elapsed()) { std::thread::sleep(left); }
    }
}

// Win10 等帧和托盘动画的遮罩需要 DwmFlush。它没有超时参数，只允许一个后台线程调用。
// 请求和回复均有界，超时后丢弃该次回复，避免下一帧误用旧结果。
type Request = (Instant, SyncSender<bool>);
pub fn flush() -> bool {
    static QUEUE: OnceLock<Option<SyncSender<Request>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = sync_channel::<Request>(1);
        std::thread::Builder::new().name("dwm-wait".into()).spawn(move || {
            for (start, reply) in rx {
                if start.elapsed() < LIMIT { let _ = reply.send(unsafe { DwmFlush().is_ok() }); }
            }
        }).ok()?;
        Some(tx)
    });
    queue.as_ref().is_some_and(|q| request(q, LIMIT))
}

fn request(queue: &SyncSender<Request>, limit: Duration) -> bool {
    let (tx, rx) = sync_channel(1);
    queue.try_send((Instant::now(), tx)).is_ok() && rx.recv_timeout(limit).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_compositor_does_not_block_or_replay_late_frames() {
        let (tx, rx) = sync_channel(1);
        assert!(!request(&tx, Duration::from_millis(1)));
        assert!(!request(&tx, LIMIT)); // 队列满了，不阻塞
        let (_, late) = rx.recv().unwrap();
        assert!(late.send(true).is_err());
        std::thread::scope(|s| {
            s.spawn(move || rx.recv().unwrap().1.send(true).unwrap());
            assert!(request(&tx, Duration::from_secs(2)));
        });
    }
}
