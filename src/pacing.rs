//! Frame pacing. When something animates, frames should start on the
//! display's refresh, not whenever the event loop gets round to it.
//!
//! eframe's `request_repaint` is not tied to the display: the only thing
//! that slows frames down is the wait for the next drawable, so frame
//! times jitter around the refresh interval and now and then miss one.
//! On macOS 14+ an NSView can hand out a CADisplayLink, which ticks on
//! every refresh of the screen the window is on. `Pacer::want_frame` is
//! what animating code calls instead of `request_repaint`: the link then
//! asks for the next frame on its next tick. The link is paused while
//! nobody wants frames, so an idle map costs nothing. Elsewhere (and with
//! BRISK_NO_DISPLAY_LINK=1) it is plain `request_repaint`.
//!
//! The link has a run loop of its own, on its own thread. Frames block in
//! `nextDrawable` until about the next vsync, and a tick that arrives
//! while the main thread is stuck there (or in a heavy frame) is dropped
//! by the main run loop, so the next frame would be stamped a refresh
//! late. On its own thread the link always delivers; the tick only stores
//! the time and calls `request_repaint_after`, which is thread-safe.

use eframe::egui;
use std::time::Duration;

/// If the link stalls (window hidden, say), a wanted frame still comes
/// this long after the request. A tick brings the frame much sooner, and
/// egui keeps only the earliest repaint time, so this adds no frames.
#[cfg(target_os = "macos")]
const FALLBACK: Duration = Duration::from_millis(50);

/// Shows completed work on the next running tick, or promptly while idle.
pub fn wake(ctx: &egui::Context) {
    #[cfg(target_os = "macos")]
    if mac::want_running_tick(ctx) {
        return;
    }
    // A nonzero delay requests one egui pass; request_repaint requests two.
    ctx.request_repaint_after(Duration::from_nanos(1));
}

pub struct Pacer {
    #[cfg(target_os = "macos")]
    link: Option<mac::Link>,
}

impl Pacer {
    /// `pace` false: no display link, frames as fast as they're asked for.
    pub fn new(cc: &eframe::CreationContext<'_>, pace: bool) -> Self {
        #[cfg(target_os = "macos")]
        {
            let off = !pace || std::env::var_os("BRISK_NO_DISPLAY_LINK").is_some();
            Pacer { link: if off { None } else { mac::Link::new(cc) } }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (cc, pace);
            Pacer {}
        }
    }

    /// Asks for another frame, on the next refresh if the display can
    /// time it. Call it every frame while something animates.
    pub fn want_frame(&self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        if let Some(link) = &self.link {
            link.want_frame();
            ctx.request_repaint_after(FALLBACK);
            return;
        }
        ctx.request_repaint();
    }

    /// BRISK_BENCH_TRACE: the ticks logged so far, taken.
    pub fn take_ticks(&self) -> Vec<(f64, f64, f64, bool)> {
        #[cfg(target_os = "macos")]
        {
            mac::TRACE.store(std::env::var_os("BRISK_BENCH_TRACE").is_some(), std::sync::atomic::Ordering::Relaxed);
            return std::mem::take(&mut *mac::TICKS.lock().unwrap());
        }
        #[allow(unreachable_code)]
        Vec::new()
    }

    /// Starts stamps afresh: the next `frame_stamp` with a display link
    /// is from a tick after this call, not one from before (the link may
    /// have been paused for minutes since).
    pub fn restart_stamps(&self) {
        #[cfg(target_os = "macos")]
        if let Some(link) = &self.link {
            link.forget_vsync();
        }
    }

    /// What to stamp this frame with, in seconds, to tell whether a
    /// refresh was skipped (like the time requestAnimationFrame is given
    /// in a browser). With a display link it is the time of the refresh
    /// that asked for the frame, None until the first tick. Without one it
    /// is the time egui stamped the frame with at its start.
    pub fn frame_stamp(&self, ctx: &egui::Context) -> Option<f64> {
        #[cfg(target_os = "macos")]
        if let Some(link) = &self.link {
            return link.frame_vsync();
        }
        Some(ctx.input(|i| i.time))
    }
}

/// Now, on the display link's clock (CACurrentMediaTime on macOS), in
/// seconds: for tracing how late a frame starts after its tick.
pub fn media_now() -> f64 {
    #[cfg(target_os = "macos")]
    {
        #[link(name = "QuartzCore", kind = "framework")]
        extern "C" {
            fn CACurrentMediaTime() -> f64;
        }
        unsafe { CACurrentMediaTime() }
    }
    #[cfg(not(target_os = "macos"))]
    {
        0.0
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use eframe::egui_wgpu::wgpu::rwh::{HasWindowHandle, RawWindowHandle};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject};
    use objc2::{class, declare_class, msg_send, msg_send_id, mutability, sel, ClassType, DeclaredClass, Encode, Encoding};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    /// Ticks with nothing wanted before the link pauses itself.
    const IDLE_TICKS: u32 = 3;

    // One window, one link: the tick handler reads these.
    static CTX: Mutex<Option<eframe::egui::Context>> = Mutex::new(None);
    static WANTED: AtomicBool = AtomicBool::new(false);
    static IDLE: AtomicU32 = AtomicU32::new(0);
    /// True while the link is (about to be) paused. Only the link thread
    /// pauses or unpauses; `want_frame` asks it to via `wake:`.
    static PAUSED: AtomicBool = AtomicBool::new(true);
    /// Set on drop: the link thread's run loop ends.
    static STOP: AtomicBool = AtomicBool::new(false);
    /// The time (f64 bits, seconds) of the refresh of the latest tick that
    /// asked for a frame; 0 before the first.
    static VSYNC: AtomicU64 = AtomicU64::new(0);

    pub(super) fn want_running_tick(ctx: &eframe::egui::Context) -> bool {
        let active = CTX.lock().unwrap();
        if active.as_ref() != Some(ctx) || PAUSED.load(Ordering::SeqCst) {
            return false;
        }
        // The idle tick takes this lock before setting PAUSED, so its
        // recheck sees WANTED even if its initial swap missed this request.
        WANTED.store(true, Ordering::SeqCst);
        true
    }

    /// BRISK_BENCH_TRACE: every tick (timestamp, target, when it ran, wanted).
    pub static TRACE: AtomicBool = AtomicBool::new(false);
    pub static TICKS: Mutex<Vec<(f64, f64, f64, bool)>> = Mutex::new(Vec::new());

    #[repr(C)]
    struct FrameRateRange {
        minimum: f32,
        maximum: f32,
        preferred: f32,
    }
    unsafe impl Encode for FrameRateRange {
        const ENCODING: Encoding = Encoding::Struct("CAFrameRateRange", &[f32::ENCODING, f32::ENCODING, f32::ENCODING]);
    }

    #[link(name = "Foundation", kind = "framework")]
    extern "C" {
        static NSRunLoopCommonModes: &'static AnyObject;
    static NSDefaultRunLoopMode: &'static AnyObject;
    }

    declare_class!(
        struct Ticker;

        unsafe impl ClassType for Ticker {
            type Super = NSObject;
            type Mutability = mutability::InteriorMutable;
            const NAME: &'static str = "BriskDisplayLinkTicker";
        }

        impl DeclaredClass for Ticker {
            type Ivars = ();
        }

        unsafe impl Ticker {
            #[method(tick:)]
            fn tick(&self, link: &AnyObject) {
                if TRACE.load(Ordering::Relaxed) {
                    let ts: f64 = unsafe { msg_send![link, timestamp] };
                    let target: f64 = unsafe { msg_send![link, targetTimestamp] };
                    let wanted = WANTED.load(Ordering::Acquire);
                    TICKS.lock().unwrap().push((ts, target, super::media_now(), wanted));
                }
                if WANTED.swap(false, Ordering::AcqRel) {
                    IDLE.store(0, Ordering::Relaxed);
                    let ts: f64 = unsafe { msg_send![link, timestamp] };
                    VSYNC.store(ts.to_bits(), Ordering::Release);
                    let ctx = CTX.lock().unwrap().clone();
                    if let Some(ctx) = ctx {
                        // Not `request_repaint`: egui runs two passes for
                        // each of those, and the second would be a frame
                        // no tick asked for. Any non-zero delay is one
                        // pass, and egui takes its predicted frame time
                        // off the delay, so this is immediate.
                        ctx.request_repaint_after(Duration::from_nanos(1));
                    }
                } else if IDLE.fetch_add(1, Ordering::Relaxed) + 1 >= IDLE_TICKS {
                    let _active = CTX.lock().unwrap();
                    PAUSED.store(true, Ordering::SeqCst);
                    let _: () = unsafe { msg_send![link, setPaused: true] };
                    // A want_frame between the check above and PAUSED
                    // saw PAUSED false and sent no wake: take it here.
                    if WANTED.load(Ordering::SeqCst) {
                        PAUSED.store(false, Ordering::SeqCst);
                        let _: () = unsafe { msg_send![link, setPaused: false] };
                    }
                }
            }

            /// Runs on the link thread, sent by `want_frame` when the link is paused.
            #[method(wake:)]
            fn wake(&self, link: &AnyObject) {
                IDLE.store(0, Ordering::Relaxed);
                PAUSED.store(false, Ordering::SeqCst);
                let _: () = unsafe { msg_send![link, setPaused: false] };
            }

            /// Runs on the link thread, sent by drop.
            #[method(shutdown:)]
            fn shutdown(&self, link: &AnyObject) {
                // The run loop retains a link until it is invalidated.
                let _: () = unsafe { msg_send![link, invalidate] };
                // Set here, not in drop, so the loop cannot end before
                // the link is invalidated.
                STOP.store(true, Ordering::SeqCst);
            }
        }
    );

    pub struct Link {
        link: Retained<AnyObject>,
        ticker: Retained<Ticker>,
        thread: Retained<AnyObject>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl Link {
        /// None before macOS 14, or if the window has no NSView.
        pub fn new(cc: &eframe::CreationContext<'_>) -> Option<Link> {
            let RawWindowHandle::AppKit(h) = HasWindowHandle::window_handle(cc).ok()?.as_raw() else { return None };
            let view = h.ns_view.as_ptr() as *mut AnyObject;
            unsafe {
                let ok: bool = msg_send![view, respondsToSelector: sel!(displayLinkWithTarget:selector:)];
                if !ok {
                    return None;
                }
                let ticker: Retained<Ticker> = msg_send_id![super(Ticker::alloc().set_ivars(())), init];
                let link: Retained<AnyObject> = msg_send_id![view, displayLinkWithTarget: &*ticker, selector: sel!(tick:)];
                // Ask for the display's full rate (120 Hz on ProMotion).
                let range = FrameRateRange { minimum: 60.0, maximum: 120.0, preferred: 120.0 };
                let _: () = msg_send![&link, setPreferredFrameRateRange: range];
                let _: () = msg_send![&link, setPaused: true];
                STOP.store(false, Ordering::SeqCst);
                PAUSED.store(true, Ordering::SeqCst);
                WANTED.store(false, Ordering::SeqCst);
                // The link is created on the main thread (it comes from the
                // view) but scheduled on, and ticks from, the link thread.
                // The thread retains itself an NSThread handle for us to
                // send messages to, and the link and ticker outlive it
                // (drop joins it before releasing them).
                let link_addr = Retained::as_ptr(&link) as usize;
                let (tx, rx) = std::sync::mpsc::channel::<usize>();
                let join = std::thread::Builder::new()
                    .name("display-link".into())
                    .spawn(move || {
                        objc2::rc::autoreleasepool(|_| {
                            let link = &*(link_addr as *const AnyObject);
                            let thread: Retained<AnyObject> = msg_send_id![class!(NSThread), currentThread];
                            let run_loop: Retained<AnyObject> = msg_send_id![class!(NSRunLoop), currentRunLoop];
                            let _: () = msg_send![link, addToRunLoop: &*run_loop, forMode: NSRunLoopCommonModes];
                            // A run loop with no input source returns at
                            // once; the port keeps it (and performSelector
                            // delivery) alive.
                            let port: Retained<AnyObject> = msg_send_id![class!(NSMachPort), port];
                            let _: () = msg_send![&run_loop, addPort: &*port, forMode: NSRunLoopCommonModes];
                            let _ = tx.send(Retained::as_ptr(&thread) as usize);
                            drop(tx);
                            let date_class = class!(NSDate);
                            while !STOP.load(Ordering::SeqCst) {
                                objc2::rc::autoreleasepool(|_| {
                                    let until: Retained<AnyObject> = msg_send_id![date_class, distantFuture];
                                    let mode: &AnyObject = NSDefaultRunLoopMode;
                                    let _: bool = msg_send![&run_loop, runMode: mode, beforeDate: &*until];
                                });
                            }
                            let _ = thread;
                        });
                    })
                    .ok()?;
                let thread_ptr = rx.recv().ok()? as *mut AnyObject;
                // The spawned thread's own retain lives until it exits,
                // which is after we join, so this one is our own.
                let thread = Retained::retain(thread_ptr)?;
                *CTX.lock().unwrap() = Some(cc.egui_ctx.clone());
                Some(Link { link, ticker, thread, join: Some(join) })
            }
        }

        pub fn want_frame(&self) {
            WANTED.store(true, Ordering::SeqCst);
            IDLE.store(0, Ordering::Relaxed);
            // Only the link thread touches the link: ask it to unpause.
            // (It re-checks WANTED after pausing, so one of the two sides
            // always sees the other.)
            if PAUSED.swap(false, Ordering::SeqCst) {
                self.send(sel!(wake:));
            }
        }

        fn send(&self, sel: objc2::runtime::Sel) {
            let _: () = unsafe {
                msg_send![&*self.ticker, performSelector: sel, onThread: &*self.thread, withObject: &*self.link, waitUntilDone: false]
            };
        }

        /// Forgets the last tick's time, so the next stamp is a fresh tick.
        pub fn forget_vsync(&self) {
            VSYNC.store(0, Ordering::Release);
        }

        pub fn frame_vsync(&self) -> Option<f64> {
            match VSYNC.load(Ordering::Acquire) {
                0 => None,
                bits => Some(f64::from_bits(bits)),
            }
        }
    }

    impl Drop for Link {
        fn drop(&mut self) {
            *CTX.lock().unwrap() = None;
            // Invalidate on the link thread; that handler sets STOP, and
            // delivery wakes the run loop, which then ends.
            self.send(sel!(shutdown:));
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }
}
