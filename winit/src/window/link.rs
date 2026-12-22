//! Frames paced by the display's own refreshes, through a display link.
//!
//! With vertical synchronization on, the display hands a window one
//! drawable per refresh, and a present that asks for a second one waits for
//! the next refresh on the event loop's thread. A frame that waited gets its
//! drawable right after a refresh, so the frame drawn next, during that same
//! refresh, waits as well, and so does every frame after it.
//!
//! Presenting at most once per refresh avoids the wait altogether. The
//! regular frame of a refresh is drawn late in it, leaving only the time a
//! frame takes, so that input arriving earlier is drawn at once in its place
//! and reaches the screen at the very next refresh.
//!
//! A display link on the main run loop tells when the display refreshes;
//! the event loop's timers do the waking. With such a link, the system
//! delivers key presses and clicks in step with the display, holding each
//! until the next refresh begins, so input is at most about a refresh old
//! when it is drawn.
#![allow(unsafe_code)]

mod main_loop;

use crate::core::time::{Duration, Instant};

/// What a window does about a redraw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// Draw now, for the refresh `refresh`.
    Draw { refresh: u64 },
    /// Redraw at `until`, when the regular frame of this refresh is due.
    WaitUntil { until: Instant },
    /// A frame was already presented during this refresh; redraw once the
    /// next one starts, at `next`.
    WaitRefresh { next: Instant },
}

/// Decides whether a redraw requested at `now` draws or waits, so that a
/// window presents at most once per refresh of the display.
///
/// The current refresh is the `refresh`-th, and `began` then. `drawn` is the
/// refresh the window last presented during. The regular frame of a refresh
/// is drawn `late` after it began; a redraw that shows `input` is drawn at
/// once in its place.
pub fn pace(
    now: Instant,
    refresh: u64,
    began: Instant,
    period: Duration,
    drawn: Option<u64>,
    late: Duration,
    input: bool,
) -> Pace {
    if drawn.is_some_and(|drawn| drawn >= refresh) {
        return Pace::WaitRefresh {
            next: began + period,
        };
    }

    // The drawable of the last frame only comes back some time after the
    // refresh that put it on screen; a frame begun before that waits for
    // the display, input or not
    let due = if input {
        began + earliest(period).min(late)
    } else {
        began + late
    };

    if now >= due {
        Pace::Draw { refresh }
    } else {
        Pace::WaitUntil { until: due }
    }
}

/// How long after a refresh began a frame may be drawn at the earliest.
///
/// The drawable takes a couple of milliseconds to come back, whatever the
/// refresh rate.
pub fn earliest(period: Duration) -> Duration {
    Duration::from_micros(2500).min(period * 3 / 10)
}

/// The refresh of the display that `now` falls in and when it began, given
/// that the `tick`-th refresh began at `ticked_at` and that the display
/// refreshes every `period`.
///
/// A display link only ticks while the event loop runs and its window is
/// visible, so its last tick may be some refreshes old.
pub fn refresh_at(tick: u64, ticked_at: Instant, period: Duration, now: Instant) -> (u64, Instant) {
    let elapsed = now.saturating_duration_since(ticked_at);
    let refreshes = elapsed.as_nanos() / period.as_nanos().max(1);

    (
        tick + refreshes as u64,
        ticked_at + Duration::from_nanos_u128(refreshes * period.as_nanos()),
    )
}

/// The refreshes from one that began at `last` to one that began at `began`,
/// for a display that refreshes every `period`: one at least.
pub fn refreshes_between(last: Instant, began: Instant, period: Duration) -> u64 {
    let elapsed = began.saturating_duration_since(last).as_nanos();
    let period = period.as_nanos().max(1);

    (((elapsed + period / 2) / period) as u64).max(1)
}

/// How long after a key press a window is taken to be typed in.
const TYPING: Duration = Duration::from_secs(1);

/// Whether a window whose last key press was at `pressed` is being typed in
/// at `now`.
pub fn is_typing(pressed: Option<Instant>, now: Instant) -> bool {
    pressed.is_some_and(|pressed| now.saturating_duration_since(pressed) < TYPING)
}

/// How long after a refresh began its regular frame is drawn, for a window
/// whose frames take `cost` to draw and present, and that is being typed in
/// or not.
///
/// The frame is left twice its cost and a millisecond before the next
/// refresh, and at least the [`least_room`]; it is never drawn before the
/// [`earliest`] time.
pub fn late_for(period: Duration, cost: Duration, typing: bool) -> Duration {
    let room = (cost * 2 + Duration::from_millis(1)).max(least_room(period, typing));

    period.saturating_sub(room).max(earliest(period))
}

/// The least time a frame is left before the next refresh.
///
/// Its cost ends as its present returns, and leaves out two things that make
/// it miss the refresh: the graphics processor may take a few milliseconds
/// more to finish it, and messages or events being processed when the frame
/// is due hold it back. At 60 Hz it is left six milliseconds; at high
/// refresh rates, three are all a short refresh can spare.
///
/// A key press that arrives after the frame waits for the next refresh, so
/// the more room a frame is left, the more of them wait. While the window is
/// being typed in, it is left three milliseconds at any rate.
pub fn least_room(period: Duration, typing: bool) -> Duration {
    let least = Duration::from_millis(3);

    if typing {
        least
    } else {
        (period * 36 / 100).max(least)
    }
}

/// The usual cost of a frame, after a frame that took `sample`.
///
/// It falls quickly and rises slowly. Now and then a present waits for the
/// display through no fault of the frame, and a cost that followed those
/// would draw the next frames earlier, leaving input less of each refresh.
/// A window whose frames really grow slower is followed within some tens of
/// frames.
pub fn next_cost(cost: Duration, sample: Duration) -> Duration {
    if sample >= cost {
        cost + (sample - cost) / 16
    } else {
        cost - (cost - sample) / 4
    }
}

/// The pacing of the frames of a window by the refreshes of its display.
pub struct Pacer {
    link: main_loop::Link,
    drawn: Option<u64>,
    draw_started: Option<Instant>,
    cost: Duration,
    /// Whether a key press or a mouse button event was processed since the
    /// last draw.
    has_input: bool,
    /// When a key was last pressed.
    key_pressed: Option<Instant>,
}

impl Pacer {
    /// Starts pacing the frames of the given window, if the system can tell
    /// when its display refreshes.
    pub fn new(window: &winit::window::Window) -> Option<Self> {
        Some(Self {
            link: main_loop::Link::new(window)?,
            drawn: None,
            draw_started: None,
            cost: Duration::ZERO,
            has_input: false,
            key_pressed: None,
        })
    }

    /// Notes input for the next frame to show.
    pub fn notice_input(&mut self) {
        self.has_input = true;
    }

    /// Notes a key press at `now`, after which the window is taken to be
    /// typed in for a while.
    pub fn notice_key(&mut self, now: Instant) {
        self.has_input = true;
        self.key_pressed = Some(now);
    }

    /// Decides whether a redraw requested at `now` draws or waits. See
    /// [`pace`].
    pub fn pace(&mut self, now: Instant, period: Duration) -> Pace {
        let Some((tick, ticked_at)) = self.refresh() else {
            // The display has yet to tell when it refreshes
            self.draw_started = Some(now);
            self.has_input = false;

            return Pace::Draw { refresh: 0 };
        };

        let (refresh, began) = refresh_at(tick, ticked_at, period, now);

        let pace = pace(
            now,
            refresh,
            began,
            period,
            self.drawn,
            late_for(period, self.cost, is_typing(self.key_pressed, now)),
            self.has_input,
        );

        if let Pace::Draw { refresh } = pace {
            self.drawn = Some(refresh);
            self.draw_started = Some(now);
            self.has_input = false;
        }

        pace
    }

    /// Notes that the frame being drawn was presented at `now`.
    ///
    /// A present that waited for the display returns during a later
    /// refresh, and counts against that one: nothing else is drawn during
    /// it, and the frames after it do not wait.
    pub fn presented(&mut self, now: Instant, period: Duration) {
        if let Some(started) = self.draw_started.take() {
            self.cost = next_cost(self.cost, now.saturating_duration_since(started));
        }

        if let Some((tick, ticked_at)) = self.refresh() {
            let (refresh, _) = refresh_at(tick, ticked_at, period, now);

            self.drawn = Some(self.drawn.map_or(refresh, |drawn| drawn.max(refresh)));
        }
    }

    fn refresh(&self) -> Option<(u64, Instant)> {
        self.link.refresh()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: Duration = Duration::from_nanos(1_000_000_000_000 / 60_000);
    const LATE: Duration = Duration::from_millis(10);

    #[test]
    fn a_regular_frame_is_drawn_late_in_its_refresh() {
        let began = Instant::now();

        assert_eq!(
            pace(
                began + Duration::from_millis(2),
                5,
                began,
                PERIOD,
                Some(4),
                LATE,
                false
            ),
            Pace::WaitUntil {
                until: began + LATE
            }
        );
        assert_eq!(
            pace(began + LATE, 5, began, PERIOD, Some(4), LATE, false),
            Pace::Draw { refresh: 5 }
        );
    }

    #[test]
    fn a_first_frame_is_drawn_at_once_when_late() {
        let began = Instant::now();

        assert_eq!(
            pace(began + LATE, 0, began, PERIOD, None, LATE, false),
            Pace::Draw { refresh: 0 }
        );
    }

    #[test]
    fn input_takes_the_place_of_the_regular_frame_of_its_refresh() {
        let began = Instant::now();
        let now = began + Duration::from_millis(3);

        // A key before the regular frame is drawn at once, in its place...
        assert_eq!(
            pace(now, 5, began, PERIOD, Some(4), LATE, true),
            Pace::Draw { refresh: 5 }
        );

        // ...and nothing else is presented during that refresh, not even
        // for a second key.
        for input in [false, true] {
            assert_eq!(
                pace(began + LATE, 5, began, PERIOD, Some(5), LATE, input),
                Pace::WaitRefresh {
                    next: began + PERIOD
                }
            );
        }
    }

    #[test]
    fn input_is_not_drawn_before_the_earliest_time() {
        let began = Instant::now();

        assert_eq!(
            pace(
                began + Duration::from_millis(1),
                5,
                began,
                PERIOD,
                Some(4),
                LATE,
                true
            ),
            Pace::WaitUntil {
                until: began + earliest(PERIOD)
            }
        );
    }

    #[test]
    fn a_present_that_waited_takes_the_refresh_it_returned_in() {
        let began = Instant::now();

        // A frame drawn for refresh 5 whose present returned during 6...
        let (returned, _) = refresh_at(5, began, PERIOD, began + PERIOD + PERIOD / 10);
        assert_eq!(returned, 6);

        // ...leaves refresh 6 without a frame, and the frame of 7 does not
        // wait.
        assert_eq!(
            pace(
                began + PERIOD + LATE,
                6,
                began + PERIOD,
                PERIOD,
                Some(returned),
                LATE,
                false
            ),
            Pace::WaitRefresh {
                next: began + PERIOD * 2
            }
        );
        assert_eq!(
            pace(
                began + PERIOD * 2 + LATE,
                7,
                began + PERIOD * 2,
                PERIOD,
                Some(returned),
                LATE,
                false
            ),
            Pace::Draw { refresh: 7 }
        );
    }

    #[test]
    fn refreshes_are_counted_on_from_the_last_tick() {
        let ticked_at = Instant::now();

        assert_eq!(
            refresh_at(5, ticked_at, PERIOD, ticked_at + PERIOD / 2),
            (5, ticked_at)
        );
        assert_eq!(
            refresh_at(5, ticked_at, PERIOD, ticked_at + PERIOD * 3 + PERIOD / 2),
            (8, ticked_at + PERIOD * 3)
        );
    }

    #[test]
    fn a_tick_stands_for_the_refreshes_since_the_last() {
        let last = Instant::now();

        assert_eq!(refreshes_between(last, last + PERIOD, PERIOD), 1);
        assert_eq!(
            refreshes_between(last, last + PERIOD - PERIOD / 10, PERIOD),
            1
        );
        assert_eq!(
            refreshes_between(last, last + PERIOD * 3 + PERIOD / 10, PERIOD),
            3
        );
        assert_eq!(refreshes_between(last, last, PERIOD), 1);
    }

    #[test]
    fn a_frame_is_left_twice_its_cost_before_the_refresh() {
        let cost = Duration::from_millis(4);

        assert_eq!(
            late_for(PERIOD, cost, false),
            PERIOD - Duration::from_millis(9)
        );
        // A fast frame is still left the least room...
        assert_eq!(
            late_for(PERIOD, Duration::from_millis(1), false),
            PERIOD - least_room(PERIOD, false)
        );
        // ...and a slow one is never drawn before the earliest time.
        assert_eq!(late_for(PERIOD, PERIOD, false), earliest(PERIOD));
    }

    #[test]
    fn a_frame_is_left_time_for_the_graphics_processor() {
        // Six milliseconds at 60 Hz...
        assert!(PERIOD / 3 < least_room(PERIOD, false));
        assert!(least_room(PERIOD, false) <= Duration::from_millis(6));
        // ...and three where a refresh is short.
        assert_eq!(least_room(PERIOD / 2, false), Duration::from_millis(3));
        assert_eq!(least_room(PERIOD / 4, false), Duration::from_millis(3));
    }

    #[test]
    fn a_frame_is_drawn_later_while_the_window_is_typed_in() {
        let pressed = Instant::now();

        assert!(!is_typing(None, pressed));
        assert!(is_typing(Some(pressed), pressed + TYPING / 2));
        assert!(!is_typing(Some(pressed), pressed + TYPING));

        assert_eq!(
            late_for(PERIOD, Duration::ZERO, true),
            PERIOD - Duration::from_millis(3)
        );
        assert!(late_for(PERIOD, Duration::ZERO, false) < late_for(PERIOD, Duration::ZERO, true));
    }

    #[test]
    fn the_earliest_time_is_the_same_at_any_refresh_rate() {
        assert_eq!(earliest(PERIOD), Duration::from_micros(2500));
        assert_eq!(earliest(PERIOD * 2), Duration::from_micros(2500));
        assert_eq!(earliest(PERIOD / 4), PERIOD / 4 * 3 / 10);
    }

    #[test]
    fn the_cost_of_a_frame_follows_its_usual_frames() {
        let usual = Duration::from_millis(1);
        let waited = Duration::from_millis(9);

        // One frame in fifty that waited for the display barely shows...
        let mut cost = usual;
        for frame in 0..500 {
            cost = next_cost(cost, if frame % 50 == 0 { waited } else { usual });
            assert!(cost < usual * 2);
        }

        // ...and frames that grew slower are followed.
        for _ in 0..60 {
            cost = next_cost(cost, waited);
        }
        assert!(cost > waited - Duration::from_millis(1));
    }
}
