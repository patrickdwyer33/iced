//! A display link on the main run loop.

use crate::core::time::{Duration, Instant};
use crate::core::window::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::Tick;

use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSView;
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes};
use objc2_quartz_core::{CACurrentMediaTime, CADisplayLink};

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

/// The refreshes without a redraw after which the link pauses, so that an
/// idle window does not wake the event loop at every refresh.
pub const IDLE_REFRESHES: u32 = 120;

/// A display link that reports the refreshes of the display a window is on
/// from the main run loop.
///
/// It follows the window across displays, and pauses while the window is
/// hidden or idle.
pub struct Link {
    raw: Retained<CADisplayLink>,
    state: Rc<State>,
}

struct State {
    window: Weak<winit::window::Window>,
    tick: Cell<Option<Tick>>,
    /// The tick by which a waiting redraw is to be drawn. The ones after it
    /// ask for the redraw again.
    draw_by: Cell<Option<u64>>,
    idle: Cell<u32>,
}

impl Link {
    /// Starts a display link for the given window, if its view offers one.
    pub fn new(window: &Arc<winit::window::Window>) -> Option<Self> {
        let main_thread = MainThreadMarker::new()?;
        let handle = window.window_handle().ok()?;

        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return None;
        };

        // SAFETY: The handle of a live window points to its `NSView`, and
        // we are on the main thread.
        let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };

        // Views offer display links since macOS 14
        if !view
            .class()
            .responds_to(sel!(displayLinkWithTarget:selector:))
        {
            return None;
        }

        let state = Rc::new(State {
            window: Arc::downgrade(window),
            draw_by: Cell::new(None),
            tick: Cell::new(None),
            idle: Cell::new(0),
        });

        let target = Target::new(main_thread, state.clone());

        // SAFETY: `Target` implements `tick:`, which takes the link.
        let raw = unsafe { view.displayLinkWithTarget_selector(&target, sel!(tick:)) };

        // SAFETY: The main run loop is used on the main thread.
        unsafe {
            raw.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes);
        }

        Some(Self { raw, state })
    }

    /// Has the ticks after `draw_by` ask the window to redraw.
    pub fn draw_by(&self, draw_by: Option<u64>) {
        self.state.draw_by.set(draw_by);
    }

    /// What the link last told, if it has ticked.
    pub fn last_tick(&self) -> Option<Tick> {
        self.state.tick.get()
    }

    /// What the link last told, if it has ticked, and keeps it ticking.
    pub fn keep_ticking(&self) -> Option<Tick> {
        self.state.idle.set(0);

        if self.raw.isPaused() {
            self.raw.setPaused(false);
        }

        self.last_tick()
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.raw.invalidate();
    }
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and `Target` does
    // not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "IcedDisplayLinkTarget"]
    #[ivars = Rc<State>]
    struct Target;

    impl Target {
        #[unsafe(method(tick:))]
        fn tick(&self, link: &CADisplayLink) {
            let state = self.ivars();

            // The link says when the refresh began, however late this runs
            let age = (CACurrentMediaTime() - link.timestamp()).max(0.0);
            let began = Instant::now()
                .checked_sub(Duration::from_secs_f64(age))
                .unwrap_or_else(Instant::now);

            // How long the refresh really lasts, which on some displays is
            // another time than the usual one
            let length = link.targetTimestamp() - link.timestamp();
            let period = [length, link.duration()]
                .into_iter()
                .find(|length| (0.001..1.0).contains(length))
                .map_or(Duration::from_millis(16), Duration::from_secs_f64);

            // A tick may stand for several refreshes, if the event loop was
            // busy during the others
            let tick = match state.tick.get() {
                Some(tick) => tick.next(began, period),
                None => Tick::first(began, period),
            };
            state.tick.set(Some(tick));

            // The time a waiting redraw was put off to may be as wrong as
            // the length told, so the tick asks for it. The event loop
            // redraws once this returns
            if tick.is_after(state.draw_by.get())
                && let Some(window) = state.window.upgrade()
            {
                window.request_redraw();
            }

            let idle = state.idle.get() + 1;
            state.idle.set(idle);

            if idle >= IDLE_REFRESHES {
                link.setPaused(true);
            }
        }
    }
);

impl Target {
    fn new(main_thread: MainThreadMarker, state: Rc<State>) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(state);

        // SAFETY: `NSObject`'s `init` is always safe to call.
        unsafe { msg_send![super(this), init] }
    }
}
