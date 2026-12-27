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

use std::sync::Arc;

/// What a window does about a redraw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// Draw now, for the refresh `refresh`.
    Draw { refresh: u64 },
    /// Redraw at `until`, when the regular frame of this refresh is due.
    WaitUntil { until: Instant },
    /// A frame was already presented during this refresh, or for it; redraw
    /// once the next that may have one starts, at `next`.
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
/// Its cost ends as its present returns, and leaves out what else makes it
/// miss the refresh: the timer wakes the event loop up to a millisecond late,
/// the graphics processor takes about two more to finish the frame, and
/// messages or events being processed when the frame is due hold it back. A
/// frame that misses keeps its drawable for another refresh, and the next one,
/// which may show a key press, waits for it.
///
/// At 60 Hz it is left six milliseconds; at high refresh rates, four are all a
/// short refresh can spare.
///
/// A key press that arrives after the frame waits for the next refresh, so
/// the more room a frame is left, the more of them wait. While the window is
/// being typed in, it is left four milliseconds at any rate.
pub fn least_room(period: Duration, typing: bool) -> Duration {
    let least = Duration::from_millis(4);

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

/// What a display link last told of its display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tick {
    /// How many times the link has ticked.
    pub ticks: u64,
    /// The refresh that began, counted from the first tick. A tick may stand
    /// for several refreshes.
    pub refresh: u64,
    /// When it began.
    pub began: Instant,
    /// How long it lasts.
    pub period: Duration,
}

impl Tick {
    /// The first tick of a link.
    pub fn first(began: Instant, period: Duration) -> Self {
        Self {
            ticks: 1,
            refresh: 0,
            began,
            period,
        }
    }

    /// The tick after this one, of a refresh that `began` then and is told
    /// to last `period`.
    ///
    /// The time it took to come says nothing of its length. A display that
    /// varies its rate now and then tells of a refresh halfway through
    /// another, and one taken for shorter than it is would get two frames.
    ///
    /// The refreshes in between are counted by the length known until now,
    /// as [`refresh_at`] counts on from a tick. Counted by another, a refresh
    /// could be given a number a window has already drawn for.
    pub fn next(self, began: Instant, period: Duration) -> Self {
        Self {
            ticks: self.ticks + 1,
            refresh: self.refresh + refreshes_between(self.began, began, self.period),
            began,
            period,
        }
    }

    /// Whether it comes after the tick `draw_by`, if there is one.
    pub fn is_after(self, draw_by: Option<u64>) -> bool {
        draw_by.is_some_and(|draw_by| self.ticks > draw_by)
    }
}

/// How far apart the frames of a window are held.
#[derive(Debug, Clone, Copy)]
struct Hold {
    between: Duration,
    /// Whether that is a whole number of refreshes.
    is_whole: bool,
}

/// When a window drew, and what its next frame waits for.
#[derive(Debug, Default)]
pub struct Schedule {
    /// The refresh the window last presented during, and the tick then.
    drawn: Option<(u64, u64)>,
    /// The tick by which a waiting redraw is to be drawn; one that comes
    /// after it finds the redraw overdue.
    draw_by: Option<u64>,
    draw_started: Option<Instant>,
    cost: Duration,
    /// Whether a key press or a mouse button event was processed since the
    /// last draw.
    has_input: bool,
    /// When a key was last pressed.
    key_pressed: Option<Instant>,
    /// The least time between two frames by the rate the display states.
    stated: Option<Duration>,
    /// When the next frame is due by that rate, if it is the slower one.
    due: Option<Instant>,
    /// The tick a waiting redraw was last held back at by that rate. Unlike
    /// one past `draw_by`, it is not overdue at the next.
    held_at: Option<u64>,
    /// When the refresh began that a waiting redraw was let through to.
    let_through: Option<Instant>,
}

impl Schedule {
    /// Takes the refresh rate the display states, in millihertz.
    ///
    /// Some displays refresh faster than the rate they are set to. A window
    /// then draws for as many refreshes as were asked for. The stated rate
    /// only chooses which: it never tells when one begins, nor how long it
    /// lasts, and one no display has counts for nothing.
    pub fn hold_to(&mut self, millihertz: Option<u32>) {
        let stated = millihertz
            .filter(|millihertz| (20_000..=1_000_000).contains(millihertz))
            .map(|millihertz| Duration::from_nanos(1_000_000_000_000 / u64::from(millihertz)));

        if self.stated != stated {
            self.stated = stated;
            self.due = None;
        }
    }

    /// The time from one frame to the next by the stated rate, on a display
    /// that refreshes every `period`, if that is the slower of the two.
    fn hold(&self, period: Duration) -> Option<Hold> {
        let stated = self.stated.filter(|stated| *stated > period * 101 / 100)?;
        let refreshes = stated.as_secs_f64() / period.as_secs_f64();
        let whole = refreshes.round();

        // 59.94 Hz stated and 120 told are two refreshes to a frame, which
        // counted to the letter would be three now and then
        Some(if (refreshes - whole).abs() < whole * 0.01 {
            Hold {
                between: period * whole as u32,
                is_whole: true,
            }
        } else {
            Hold {
                between: stated,
                is_whole: false,
            }
        })
    }

    /// When a redraw may be asked for again, if the refresh that `began`
    /// comes too soon for a frame by the stated rate.
    ///
    /// The time a frame is due is set by the last one drawn, and no redraw
    /// that waits for it moves it.
    fn held_until(&self, began: Instant, period: Duration) -> Option<Instant> {
        let _ = self.hold(period)?;
        // A tick may come a little early
        let opens = self.due?.checked_sub(period / 4)?;
        let ahead = opens
            .checked_duration_since(began)
            .filter(|ahead| !ahead.is_zero())?;
        let refreshes = ahead.as_nanos().div_ceil(period.as_nanos().max(1));

        Some(began + Duration::from_nanos_u128(refreshes * period.as_nanos()))
    }

    /// Sets when the next frame is due, after one drawn for the refresh that
    /// `began`.
    ///
    /// The frames keep to a grid, so that one drawn for an odd tick does not
    /// move those after it, and a rate that is no whole part of the display's
    /// is met on average. A frame outside of the grid begins it anew.
    fn next_due(&self, began: Instant, period: Duration) -> Option<Instant> {
        let hold = self.hold(period)?;

        let on_grid = self
            .due
            .filter(|due| began + period / 4 >= *due && began < *due + period * 3 / 4);

        let from = match on_grid {
            // The lengths told are not exact, and add up
            Some(due) if hold.is_whole => {
                if began > due {
                    due + (began - due) / 8
                } else {
                    due - (due - began) / 8
                }
            }
            Some(due) => due,
            None => began,
        };

        Some(from + hold.between)
    }

    /// The tick after which every tick is to ask for the waiting redraw, if
    /// there is one.
    ///
    /// The time a redraw held back named for itself is counted on from a tick
    /// that may have come halfway through a refresh, so each tick asks
    /// whether its refresh is the one.
    pub fn asks_after(&self) -> Option<u64> {
        self.draw_by.or(self.held_at)
    }

    /// The time from one frame to the next, on a display that refreshes every
    /// `period`.
    pub fn frame_period(&self, period: Duration) -> Duration {
        self.hold(period).map_or(period, |hold| hold.between)
    }

    /// Decides whether a redraw requested at `now` draws or waits, given the
    /// last tick of the display link. See [`pace`].
    ///
    /// A redraw is put off once at most. One that another tick finds still
    /// waiting is drawn as soon as a frame may be, whatever the lengths of
    /// the refreshes were said to be: they only place a frame in its refresh.
    pub fn pace(&mut self, now: Instant, tick: Tick) -> Pace {
        let period = tick.period;
        let (refresh, began) = refresh_at(tick.refresh, tick.began, period, now);

        self.held_at = None;

        // One already let through to a refresh is not held back again
        if self.draw_by.is_none() {
            if let Some(next) = self.held_until(began, period) {
                self.held_at = Some(tick.ticks);

                return Pace::WaitRefresh { next };
            }

            self.let_through = Some(began);
        }

        let is_overdue = tick.is_after(self.draw_by);
        let drawn = self
            .drawn
            .filter(|(_, ticks)| !is_overdue || *ticks == tick.ticks)
            .map(|(refresh, _)| refresh);

        let pace = pace(
            now,
            refresh,
            began,
            period,
            drawn,
            late_for(period, self.cost, is_typing(self.key_pressed, now)),
            self.has_input || is_overdue,
        );

        match pace {
            Pace::Draw { refresh } => {
                self.drawn = Some((refresh, tick.ticks));
                // A tick halfway through that refresh begins no other
                let began = self
                    .let_through
                    .take()
                    .filter(|let_through| {
                        began.saturating_duration_since(*let_through) < period * 3 / 4
                    })
                    .unwrap_or(began);
                self.due = self.next_due(began, period);
                self.draw_by = None;
                self.draw_started = Some(now);
                self.has_input = false;
            }
            Pace::WaitUntil { .. } => {
                let _ = self.draw_by.get_or_insert(tick.ticks);
            }
            Pace::WaitRefresh { .. } => {
                let _ = self.draw_by.get_or_insert(tick.ticks + 1);
            }
        }

        pace
    }

    /// Notes that the frame being drawn was presented at `now`.
    ///
    /// A present that waited for the display returns during a later
    /// refresh, and counts against that one: nothing else is drawn during
    /// it, and the frames after it do not wait.
    pub fn presented(&mut self, now: Instant, tick: Option<Tick>) {
        if let Some(started) = self.draw_started.take() {
            self.cost = next_cost(self.cost, now.saturating_duration_since(started));
        }

        if let Some(tick) = tick {
            let (refresh, _) = refresh_at(tick.refresh, tick.began, tick.period, now);

            self.drawn = Some((
                self.drawn.map_or(refresh, |(drawn, _)| drawn.max(refresh)),
                tick.ticks,
            ));
        }
    }
}

/// The pacing of the frames of a window by the refreshes of its display.
pub struct Pacer {
    link: main_loop::Link,
    schedule: Schedule,
    /// When the rate the display states was last read.
    rate_read: Option<Instant>,
}

/// How long a rate the display stated is taken to hold.
///
/// Nothing tells of a display set to another mode under an open window. To
/// read the mode takes some tens of microseconds.
const RATE_HOLDS: Duration = Duration::from_secs(1);

impl Pacer {
    /// Starts pacing the frames of the given window, if the system can tell
    /// when its display refreshes.
    pub fn new(window: &Arc<winit::window::Window>) -> Option<Self> {
        Some(Self {
            link: main_loop::Link::new(window)?,
            schedule: Schedule::default(),
            rate_read: None,
        })
    }

    /// Notes input for the next frame to show.
    pub fn notice_input(&mut self) {
        self.schedule.has_input = true;
    }

    /// Notes a key press at `now`, after which the window is taken to be
    /// typed in for a while.
    pub fn notice_key(&mut self, now: Instant) {
        self.schedule.has_input = true;
        self.schedule.key_pressed = Some(now);
    }

    /// Whether the rate the display states is to be read again at `now`.
    pub fn needs_rate(&self, now: Instant) -> bool {
        self.rate_read
            .is_none_or(|read| now.saturating_duration_since(read) >= RATE_HOLDS)
    }

    /// Takes the rate the display states, in millihertz, as read at `now`.
    /// See [`Schedule::hold_to`].
    pub fn hold_to(&mut self, millihertz: Option<u32>, now: Instant) {
        self.rate_read = Some(now);
        self.schedule.hold_to(millihertz);
    }

    /// The time from one frame of the window to the next: a refresh of the
    /// display, as its link last told, or longer where the display states a
    /// slower rate.
    pub fn period(&self) -> Option<Duration> {
        self.link
            .last_tick()
            .map(|tick| self.schedule.frame_period(tick.period))
    }

    /// Decides whether a redraw requested at `now` draws or waits. See
    /// [`Schedule::pace`].
    pub fn pace(&mut self, now: Instant) -> Pace {
        let Some(tick) = self.link.keep_ticking() else {
            // The display has yet to tell when it refreshes
            self.schedule.draw_started = Some(now);
            self.schedule.has_input = false;

            return Pace::Draw { refresh: 0 };
        };

        let pace = self.schedule.pace(now, tick);
        self.link.draw_by(self.schedule.asks_after());

        pace
    }

    /// Notes that the frame being drawn was presented at `now`.
    pub fn presented(&mut self, now: Instant) {
        let tick = self.link.keep_ticking();

        self.schedule.presented(now, tick);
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
        // ...and four where a refresh is short.
        assert_eq!(least_room(PERIOD / 2, false), Duration::from_millis(4));
        assert_eq!(least_room(PERIOD / 4, false), Duration::from_millis(4));
    }

    #[test]
    fn a_frame_begun_late_is_done_before_its_refresh_while_typed_in() {
        let woken_late = Duration::from_micros(1000);
        let cost = Duration::from_micros(1100);
        let graphics = Duration::from_micros(1800);

        for rate in [60, 120] {
            let begun = late_for(hz(rate), cost, true) + woken_late;

            assert!(begun + cost + graphics <= hz(rate), "at {rate} Hz");
        }
    }

    #[test]
    fn a_frame_is_drawn_later_while_the_window_is_typed_in() {
        let pressed = Instant::now();

        assert!(!is_typing(None, pressed));
        assert!(is_typing(Some(pressed), pressed + TYPING / 2));
        assert!(!is_typing(Some(pressed), pressed + TYPING));

        assert_eq!(
            late_for(PERIOD, Duration::ZERO, true),
            PERIOD - Duration::from_millis(4)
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

    #[test]
    fn a_refresh_is_never_given_a_number_a_window_drew_for() {
        let start = Instant::now();

        // While the link is paused a window counts on from its last tick,
        // and the link counts the same time once it ticks again
        for (before, after) in [(120, 60), (60, 120), (120, 24), (24, 120), (60, 60)] {
            let tick = Tick::first(start, hz(before));
            let began = start + hz(before) * (10 * before);
            let (drawn, _) = refresh_at(tick.refresh, tick.began, tick.period, began - hz(1000));
            let next = tick.next(began, hz(after));

            assert_eq!(next.refresh, drawn + 1, "{before} Hz and then {after}");
        }
    }

    /// What a display does in a test: when each of its refreshes begins, how
    /// late its link tells of it, and how long the link says it lasts.
    type Refresh = (Duration, Duration, Duration);

    /// `seconds` of a display that refreshes every `period`, whose link says
    /// a refresh lasts `told`.
    fn steady(period: Duration, told: Duration, seconds: u32) -> Vec<Refresh> {
        let refreshes = Duration::from_secs(seconds.into()).as_nanos() / period.as_nanos();

        (0..refreshes as u32)
            .map(|refresh| (period * refresh, Duration::ZERO, told))
            .collect()
    }

    /// A frame a window drew: when, how long its redraw waited, and how
    /// many ticks came meanwhile.
    #[derive(Debug, Clone, Copy)]
    struct Drawn {
        at: Duration,
        waited: Duration,
        ticks: u64,
    }

    /// The frames of a window that wants a redraw whenever `wants` says so,
    /// on a display that refreshes as told. Its link pauses when idle.
    ///
    /// The pacer is asked as the event loop asks it: when a redraw is wanted
    /// that was not before, at the time it named itself, and by a tick that
    /// finds the redraw overdue.
    fn frames(refreshes: &[Refresh], wants: impl Fn(Duration) -> bool) -> Vec<Drawn> {
        frames_held(refreshes, |_| None, wants, &[])
    }

    /// The [`frames`] on a display that states a rate, in millihertz, with
    /// keys pressed at the times of `presses`. The system tells of a press as
    /// the next refresh begins.
    fn frames_held(
        refreshes: &[Refresh],
        states: impl Fn(Duration) -> Option<u32>,
        wants: impl Fn(Duration) -> bool,
        presses: &[Duration],
    ) -> Vec<Drawn> {
        const STEP: Duration = Duration::from_micros(50);

        let start = Instant::now();
        let last = refreshes.last().expect("some refreshes").0;
        let mut told = refreshes.iter().peekable();
        let mut schedule = Schedule::default();
        let mut tick: Option<Tick> = None;
        let mut idle = 0;
        let mut wanted: Option<(Duration, u64)> = None;
        let mut redraw_at: Option<Instant> = None;
        let mut frames = Vec::new();
        let mut now = Duration::ZERO;
        let mut presses = presses.iter().peekable();

        while now < last {
            schedule.hold_to(states(now));
            let mut is_pressed = false;

            let mut asks = redraw_at.take_if(|at| *at <= start + now).is_some();

            while let Some((began, _, period)) =
                told.next_if(|(began, late, _)| *began + *late <= now)
            {
                // A paused link tells of the refreshes that begin once it
                // ticks again
                if idle < main_loop::IDLE_REFRESHES {
                    let began = start + *began;
                    let next = match tick {
                        Some(tick) => tick.next(began, *period),
                        None => Tick::first(began, *period),
                    };

                    idle += 1;
                    asks |= next.is_after(schedule.asks_after());
                    tick = Some(next);

                    while presses.next_if(|press| **press <= now).is_some() {
                        is_pressed = true;
                    }
                }
            }

            if let Some(tick) = tick {
                if is_pressed {
                    schedule.has_input = true;
                    schedule.key_pressed = Some(start + now);
                    asks = true;
                }

                if wanted.is_none() && (is_pressed || wants(now)) {
                    wanted = Some((now, tick.ticks));
                    asks = true;
                }

                if asks && let Some((asked, ticks)) = wanted {
                    idle = 0;

                    match schedule.pace(start + now, tick) {
                        Pace::Draw { .. } => {
                            frames.push(Drawn {
                                at: now,
                                waited: now - asked,
                                ticks: tick.ticks - ticks,
                            });
                            wanted = None;
                            redraw_at = None;
                            now += STEP * 10;
                            schedule.presented(start + now, Some(tick));
                        }
                        Pace::WaitUntil { until } => redraw_at = Some(until),
                        Pace::WaitRefresh { next } => redraw_at = Some(next),
                    }
                }
            }

            now += STEP;
        }

        frames
    }

    /// The times of the [`frames`].
    fn draws(refreshes: &[Refresh], wants: impl Fn(Duration) -> bool) -> Vec<Duration> {
        frames(refreshes, wants)
            .into_iter()
            .map(|frame| frame.at)
            .collect()
    }

    fn hz(hz: u32) -> Duration {
        Duration::from_secs(1) / hz
    }

    fn longest_gap(draws: &[Duration]) -> Duration {
        draws
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .max()
            .unwrap_or(Duration::MAX)
    }

    #[test]
    fn a_window_draws_once_per_refresh_at_any_rate() {
        for rate in [30, 60, 120] {
            let draws = draws(&steady(hz(rate), hz(rate), 2), |_| true);

            assert!(
                (2 * rate as usize - 2..=2 * rate as usize).contains(&draws.len()),
                "{} draws in 2 s at {rate} Hz",
                draws.len()
            );
            assert!(longest_gap(&draws) < hz(rate) * 3 / 2);
        }
    }

    #[test]
    fn a_window_keeps_drawing_when_the_refreshes_are_shorter_than_told() {
        // Every tick comes before the frame of the last one was due, and
        // finds it overdue: a frame every other refresh at the least
        for (rate, told) in [(120, 60), (120, 10), (60, 1)] {
            let draws = draws(&steady(hz(rate), hz(told), 2), |_| true);

            assert!(
                longest_gap(&draws) <= hz(rate) * 2 + Duration::from_millis(1),
                "{:?} without a draw at {rate} Hz, told {told}",
                longest_gap(&draws)
            );
        }
    }

    #[test]
    fn a_window_keeps_drawing_when_the_refreshes_are_longer_than_told() {
        let draws = draws(&steady(hz(60), hz(120), 2), |_| true);

        assert!(longest_gap(&draws) <= hz(60) * 2);
    }

    #[test]
    fn a_window_follows_a_rate_that_changes() {
        for (before, after) in [(60, 120), (120, 60), (120, 24), (24, 120)] {
            let mut refreshes = steady(hz(before), hz(before), 2);
            let changed = refreshes.last().expect("some refreshes").0 + hz(before);

            refreshes.extend(
                steady(hz(after), hz(after), 2)
                    .into_iter()
                    .map(|(began, late, told)| (changed + began, late, told)),
            );

            let draws = draws(&refreshes, |_| true);
            let after_change: Vec<_> = draws
                .iter()
                .copied()
                .filter(|draw| *draw > changed)
                .collect();

            assert!(longest_gap(&draws) <= hz(before.min(after)) * 2);
            assert!(
                after_change.len() as u32 >= 2 * after - 3,
                "{} draws in 2 s at {after} Hz, after {before}",
                after_change.len()
            );
        }
    }

    #[test]
    fn a_window_draws_again_after_being_idle() {
        // The rate changes as well while the link is paused
        for (before, after) in [(120, 120), (60, 60), (120, 60), (60, 120), (120, 24)] {
            let mut refreshes = steady(hz(before), hz(before), 3);
            let changed = refreshes.last().expect("some refreshes").0 + hz(before);

            refreshes.extend(
                steady(hz(after), hz(after), 30)
                    .into_iter()
                    .map(|(began, late, told)| (changed + began, late, told)),
            );

            // It draws for a second and rests for twenty-five; then something
            // under the pointer changes, a scroll follows half a second
            // later, and an animation runs from there
            let hover = Duration::from_secs(26);
            let scroll = Duration::from_millis(26_500);
            let animation = Duration::from_secs(27);
            let draws = draws(&refreshes, |now| {
                now < Duration::from_secs(1)
                    || (hover..hover + hz(after) * 3).contains(&now)
                    || (scroll..scroll + Duration::from_millis(300)).contains(&now)
                    || now >= animation
            });

            for asked in [hover, scroll, animation] {
                let drawn = draws.iter().find(|draw| **draw >= asked).expect("a draw");

                assert!(
                    *drawn - asked <= hz(after) * 2,
                    "asked at {asked:?} and drawn at {drawn:?}, {before} Hz and then {after}"
                );
            }

            let animated: Vec<_> = draws
                .into_iter()
                .filter(|draw| *draw >= animation)
                .collect();

            // The first may be drawn early in its refresh and the second late
            assert!(longest_gap(&animated) <= hz(after) * 2);
            assert!(longest_gap(&animated[3..]) < hz(after) * 11 / 10);
        }
    }

    #[test]
    fn a_window_keeps_drawing_when_ticks_come_late_and_unevenly() {
        for rate in [60, 120] {
            let refreshes: Vec<_> = steady(hz(rate), hz(rate), 3)
                .into_iter()
                .enumerate()
                // Busy for a while now and then, a link leaves out refreshes
                .filter(|(at, _)| at % 23 < 19)
                .map(|(at, (began, _, told))| (began, hz(rate) * (at as u32 * 7 % 10) / 10, told))
                .collect();
            let draws = draws(&refreshes, |_| true);

            assert!(
                longest_gap(&draws) <= hz(rate) * 2 + Duration::from_millis(1),
                "{:?} without a draw at {rate} Hz",
                longest_gap(&draws)
            );
        }
    }

    /// The refreshes with a tick more halfway through one in `every`.
    fn with_halves(refreshes: &[Refresh], every: usize) -> Vec<Refresh> {
        refreshes
            .iter()
            .enumerate()
            .flat_map(|(at, &(began, late, told))| {
                let halfway = (at % every == every - 1).then_some((began + told / 2, late, told));

                std::iter::once((began, late, told)).chain(halfway)
            })
            .collect()
    }

    /// How many frames the refresh with the most of them got, on a display
    /// that refreshes every `period`.
    fn most_in_a_refresh(draws: &[Duration], period: Duration) -> usize {
        draws
            .chunk_by(|a, b| a.as_nanos() / period.as_nanos() == b.as_nanos() / period.as_nanos())
            .map(<[Duration]>::len)
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn a_tick_halfway_through_a_refresh_brings_it_no_second_frame() {
        // One tick more in every so many, which is 4 to 15 a second
        for every in [30, 12, 8] {
            let refreshes = with_halves(&steady(hz(120), hz(120), 4), every);
            let draws = draws(&refreshes, |_| true);

            assert_eq!(most_in_a_refresh(&draws, hz(120)), 1, "one in {every}");
            assert!(longest_gap(&draws) <= hz(120) * 2);
        }
    }

    #[test]
    fn a_refresh_that_moves_by_half_of_one_gets_one_frame() {
        let mut refreshes = Vec::new();
        let mut began = Duration::ZERO;

        for refresh in 1..=480 {
            refreshes.push((began, Duration::ZERO, hz(120)));
            began += if refresh % 12 == 0 {
                hz(120) / 2
            } else {
                hz(120)
            };
        }

        let draws = draws(&refreshes, |_| true);

        for pair in refreshes.windows(2) {
            let refresh = pair[0].0..pair[1].0;
            let drawn = draws.iter().filter(|draw| refresh.contains(*draw)).count();

            assert!(drawn <= 1, "{drawn} frames in {refresh:?}");
        }
        assert!(longest_gap(&draws) <= hz(120) * 2);
    }

    #[test]
    fn a_refresh_said_to_begin_a_little_late_gets_one_frame() {
        for seed in 1..=20_u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut random = |below: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % below
            };

            let refreshes: Vec<_> = steady(hz(120), hz(120), 4)
                .into_iter()
                .map(|(began, late, told)| {
                    let off = if random(6) == 0 { random(2_000) } else { 0 };

                    (began + Duration::from_micros(off), late, told)
                })
                .collect();
            let draws = draws(&refreshes, |_| true);

            assert_eq!(most_in_a_refresh(&draws, hz(120)), 1, "seed {seed}");
            assert!(longest_gap(&draws) <= hz(120) * 2);
        }
    }

    #[test]
    fn a_redraw_waits_for_two_ticks_at_most_whatever_the_link_tells() {
        // Lengths of no meaning, of rates that change, with ticks late,
        // uneven and left out
        for seed in 1..=60_u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut random = |below: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % below
            };

            let mut refreshes = Vec::new();
            let mut began = Duration::ZERO;
            let mut rate = 60;

            while began < Duration::from_secs(4) {
                if random(100) == 0 {
                    rate = [24, 48, 60, 90, 120, 144][random(6) as usize];
                }
                if random(12) > 0 {
                    let late = hz(rate) * random(8) as u32 / 10;
                    let told = Duration::from_micros(1_000 + random(998_000));

                    refreshes.push((began, late, told));
                }
                began += hz(rate);
            }

            // It animates half of the time, and now and then wants a frame
            let frames = frames(&refreshes, |now| {
                now.as_millis() / 350 % 2 == 0 || now.as_millis() % 90 == 0
            });
            let worst = frames
                .iter()
                .max_by_key(|frame| frame.ticks)
                .expect("a frame");

            assert!(worst.ticks <= 2, "{worst:?} of seed {seed}");
        }
    }

    #[test]
    fn a_press_is_drawn_in_its_refresh_or_the_next_whatever_the_link_tells() {
        for (rate, told) in [
            (60, 60),
            (120, 120),
            (120, 60),
            (120, 24),
            (120, 2),
            (60, 120),
        ] {
            // A window at rest but for one redraw in a while
            let frames = frames(&steady(hz(rate), hz(told), 4), |now| {
                now.as_millis() % 331 == 0
            });

            assert!(
                frames.iter().all(|frame| frame.waited <= hz(rate) * 2),
                "{:?} at {rate} Hz, told {told}",
                frames.iter().max_by_key(|frame| frame.waited)
            );
        }
    }

    /// The refreshes of `period` between each frame and the one before.
    fn refreshes_apart(draws: &[Duration], period: Duration) -> Vec<u128> {
        let refresh = |at: Duration| at.as_nanos() / period.as_nanos();

        draws
            .windows(2)
            .map(|pair| refresh(pair[1]) - refresh(pair[0]))
            .collect()
    }

    fn times(frames: Vec<Drawn>) -> Vec<Duration> {
        frames.into_iter().map(|frame| frame.at).collect()
    }

    #[test]
    fn a_window_draws_no_faster_than_the_rate_stated() {
        for (stated, least, most) in [
            (60_000, 2, 2),
            (59_940, 2, 2),
            (50_000, 2, 3),
            (48_000, 2, 3),
            (47_950, 2, 3),
            (40_000, 3, 3),
            (100_000, 1, 2),
        ] {
            let draws = times(frames_held(
                &steady(hz(120), hz(120), 10),
                |_| Some(stated),
                |_| true,
                &[],
            ));
            let apart = refreshes_apart(&draws, hz(120));

            assert!(
                apart.iter().all(|apart| (least..=most).contains(apart)),
                "{apart:?} refreshes apart at {stated}"
            );

            let expected = stated as usize / 100;
            assert!(
                (expected - 3..=expected + 2).contains(&draws.len()),
                "{} draws in 10 s at {stated}",
                draws.len()
            );
        }
    }

    #[test]
    fn a_rate_stated_that_is_not_the_slower_one_changes_nothing() {
        // As fast, a hair slower, faster, and ones no display has
        for (rate, stated) in [
            (120, 120_000),
            (120, 119_880),
            (60, 60_000),
            (60, 59_940),
            (60, 120_000),
            (120, 0),
            (120, 1),
            (120, 10_000),
            (120, u32::MAX),
        ] {
            let refreshes = with_halves(&steady(hz(rate), hz(rate), 2), 7);
            let held = times(frames_held(&refreshes, |_| Some(stated), |_| true, &[]));

            assert_eq!(held, draws(&refreshes, |_| true), "{rate} Hz, {stated}");
        }
    }

    #[test]
    fn a_tick_halfway_through_a_refresh_moves_no_frame_to_another() {
        let refreshes = steady(hz(120), hz(120), 4);

        for every in [30, 13, 12, 8, 7] {
            let with_more = with_halves(&refreshes, every);

            let apart = |refreshes: &[Refresh]| {
                let draws = times(frames_held(refreshes, |_| Some(60_000), |_| true, &[]));

                refreshes_apart(&draws, hz(120))
            };

            assert_eq!(apart(&with_more), apart(&refreshes), "one in {every}");
        }
    }

    #[test]
    fn ticks_halfway_through_any_refreshes_hold_no_frame_back() {
        // 14 more a second, which may come close to each other
        for seed in 1..=20_u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut random = |below: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % below
            };

            let mut refreshes = Vec::new();
            for (began, late, told) in steady(hz(120), hz(120), 10) {
                refreshes.push((began, late, told));

                if random(120) < 14 {
                    refreshes.push((began + told / 2, late, told));
                }
            }

            let draws = times(frames_held(&refreshes, |_| Some(60_000), |_| true, &[]));
            let apart = refreshes_apart(&draws, hz(120));

            assert!(
                apart.iter().all(|apart| *apart == 2),
                "{} of {} frames out of their place, seed {seed}",
                apart.iter().filter(|apart| **apart != 2).count(),
                apart.len()
            );
        }
    }

    #[test]
    fn refreshes_said_to_begin_late_move_no_frame_to_another() {
        for seed in 1..=20_u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut random = |below: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % below
            };

            let refreshes: Vec<_> = steady(hz(120), hz(120), 10)
                .into_iter()
                .map(|(began, late, told)| {
                    let off = if random(6) == 0 { random(2_500) } else { 0 };

                    (began + Duration::from_micros(off), late, told)
                })
                .collect();
            let draws = times(frames_held(&refreshes, |_| Some(60_000), |_| true, &[]));
            let apart = refreshes_apart(&draws, hz(120));

            assert!(apart.iter().all(|apart| *apart == 2), "seed {seed}");
        }
    }

    #[test]
    fn a_window_follows_a_stated_rate_that_changes() {
        let changed = Duration::from_secs(2);
        let count = |from: u32, to: u32| {
            let draws = times(frames_held(
                &steady(hz(120), hz(120), 4),
                |now| Some(if now < changed { from } else { to }),
                |_| true,
                &[],
            ));

            assert!(longest_gap(&draws) <= hz(120) * 3);
            draws.iter().filter(|draw| **draw > changed).count()
        };

        assert!((117..=121).contains(&count(120_000, 60_000)));
        assert!((237..=241).contains(&count(60_000, 120_000)));
    }

    #[test]
    fn a_key_waits_no_longer_than_on_a_display_of_the_rate_stated() {
        // While something animates, and in a window at rest
        for animates in [true, false] {
            let presses: Vec<_> = (0..40)
                .map(|press| Duration::from_micros(100_000 + press * 90_770))
                .collect();

            // From each press to the refresh that shows its frame
            let worst = |rate: u32| {
                let draws = times(frames_held(
                    &steady(hz(rate), hz(rate), 4),
                    |_| Some(60_000),
                    |_| animates,
                    &presses,
                ));

                presses
                    .iter()
                    .map(|press| {
                        let told = hz(rate) * press.as_nanos().div_ceil(hz(rate).as_nanos()) as u32;
                        let drawn = draws.iter().find(|draw| **draw >= told).expect("a draw");
                        let shown = drawn.as_nanos().div_ceil(hz(rate).as_nanos()) as u32;

                        hz(rate) * shown - *press
                    })
                    .max()
                    .expect("a press")
            };

            assert!(
                worst(120) <= worst(60),
                "{:?} and {:?}",
                worst(120),
                worst(60)
            );
        }
    }

    #[test]
    fn a_stated_rate_never_stops_a_window() {
        // Rates of no meaning that change at any time, told by a link that
        // is late, uneven, leaves out ticks and may tell a wrong length
        for seed in 1..=60_u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut random = |below: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % below
            };

            let mut refreshes = Vec::new();
            for (at, (began, _, told)) in steady(hz(120), hz(120), 4).into_iter().enumerate() {
                let late = Duration::from_micros(random(3_000));
                let told = if random(4) == 0 {
                    Duration::from_micros(1_000 + random(998_000))
                } else {
                    told
                };

                if random(12) > 0 || at == 0 {
                    refreshes.push((began, late, told));
                }
                if random(10) == 0 {
                    refreshes.push((began + hz(120) / 2, late, told));
                }
            }

            let rates: Vec<_> = (0..20)
                .map(|_| match random(3) {
                    0 => 24_000 + random(200_000) as u32,
                    1 => random(20_000) as u32,
                    _ => 60_000,
                })
                .collect();

            let frames = frames_held(
                &refreshes,
                |now| rates.get(now.as_millis() as usize / 200).copied(),
                |now| now.as_millis() / 350 % 2 == 0 || now.as_millis() % 90 == 0,
                &[],
            );
            let worst = frames
                .iter()
                .max_by_key(|frame| frame.waited)
                .expect("a frame");

            // Two refreshes of the slowest rate that counts
            assert!(worst.waited <= hz(24) * 2, "{worst:?} of seed {seed}");
        }
    }
}
