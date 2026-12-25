//! When a focus-out is a dismissal, and when it is the desktop settling.
//!
//! A popover that will not dismiss is worse than no popover, so losing
//! focus closes this window. That is right on Windows and macOS, where the
//! window we just opened is focused before anyone sees it, and it was the
//! whole of the logic until a Wayland session showed what the unverified
//! path does (2026-09-09, Hyprland 0.56.2, `[R]`):
//!
//! ```text
//! Focused(true)  at +0.020 s   the compositor does focus it
//! Focused(false) at +1.3  s    and something takes it straight back
//! CLOSING                      before a single figure has been read
//! ```
//!
//! So the fault was never "the window is not focused". It is that a
//! focus-out arriving a second after the window appeared is not a person
//! dismissing anything — nobody has read the window yet — and treating it
//! as one made the panel unusable on a desktop where focus follows the
//! pointer (`input:follow_mouse = 1`, this machine's own setting).
//!
//! The decision is here, pure, over three facts — the window was shown,
//! focus came or went, time passed — so it can be tested without a
//! compositor. `main.rs` is the shell: it feeds events in and closes the
//! window when this says to.
//!
//! Three rules, and the third is the one that costs an argument:
//!
//! 1. **A focus-out before the first focus-in is not a dismissal.** It is
//!    the toolkit's own opening move; there is nothing to dismiss.
//! 2. **A focus-out inside the grace is not a dismissal *yet*.** It is
//!    remembered rather than ignored: if the window still does not have
//!    focus when the grace ends, it closes then. Ignoring it outright
//!    would strand a window whose one real focus-out arrived early.
//! 3. **A window that is never focused closes on its own.** Some
//!    compositors will not focus a window the user did not raise, and
//!    "wait for focus forever" is not a fix: this window has no
//!    decorations, no taskbar entry and no close button, its Escape key
//!    needs the keyboard focus it never got, and the tray refuses to open
//!    a second panel while one is open. A window nobody can dismiss and
//!    nobody can reopen is the worst of the three outcomes, so it lingers
//!    — generously, and longer with every click — and then goes.
//!
//! ## The second click away (2026-10-08)
//!
//! Reported on Hyprland 0.56.2, the reporter's and this machine's: the
//! panel stayed open on the first click away and closed on the second,
//! every time. Only rule 1 does that: the gate had heard no focus-in, so
//! it took the first focus-out for the toolkit's opening move, and the
//! click back into the window was the first focus-in it heard. What tao
//! 0.35.3 and GTK 3 say about how that can happen:
//!
//! - **The focus-in handler is there before the window maps `[R]`.** tao
//!   connects `focus-in-event` when it handles `WireUpEvents`, which
//!   `Window::new` queues on the same GLib channel, ahead of the
//!   `Visible(true)` request that `show()` queues; the channel is handled
//!   in order (`event_loop.rs`, `window.rs`). That half of the first guess
//!   is refuted.
//! - **The panel never asked for focus on Linux `[R]`.** tao's
//!   `set_focus()` sends its request only if GTK already shows the window
//!   (`self.window.get_visible()`), and in `main`'s setup the `show()`
//!   before it is still queued, so the request was dropped. Whether the
//!   window is focused when it maps is the compositor's choice alone.
//! - **Asking the window can only recover a dropped event `[R]`.** tao's
//!   `is_focused()` is GTK's `gtk_window_is_active`, and GTK 3 sets that
//!   only in its own `focus-in-event` handler, the emission tao's handler
//!   rides on. A window GTK calls active has had a focus-in that tao saw;
//!   if the gate did not hear it, the event was lost between tao and here.
//!   A compositor that never focused the window shows up as "not active".
//!
//! Which of the two happened on the reporter's desktop cannot be told
//! from here `[I]`. So the shell does both cheap things, on Linux only:
//! it asks the window ([`Event::Seen`]) until the first real focus event,
//! which recovers a lost focus-in, and it asks the compositor for focus
//! once, on its first tick, when none has come (GTK asks through
//! xdg-activation; Hyprland should grant it while `misc:focus_on_activate`
//! is on, as `hyprctl` reports on this machine `[I]`). Every
//! focus change is logged at info, one line each, which tells the two
//! apart on the next report. A real focus event outranks a `Seen`, so an
//! answer read just before a real focus-out cannot strand the window.

/// How long after the window appears a focus-out is the desktop settling
/// rather than a person leaving.
///
/// Two seconds is a human number, not a compositor one: the window is
/// opened by a click on a tray icon, and nobody reads a verdict, three
/// hops and an hour of history and decides to dismiss it inside two
/// seconds. Measured from the moment the window is shown.
pub const GRACE_S: f64 = 2.0;

/// How long a window that was never focused stays before closing itself.
///
/// Only ever reached on a compositor that refuses focus to a window the
/// application raised; on Windows and macOS focus arrives in milliseconds
/// and this is dead code. A minute is far longer than the glance the panel
/// is for, and every click pushes it back.
pub const LINGER_S: f64 = 60.0;

/// How long after the window last moved under a drag a focus-out is the
/// drag rather than a person leaving.
///
/// The panel can be dragged by its header (2026-09-14). On Windows and
/// macOS a window keeps focus while it is dragged; an X11 window manager
/// may take it for the length of its pointer grab and hand it back on
/// release, and nothing promises a Wayland compositor will not do the
/// same. A focus-out that arrives while the window is being moved is
/// therefore remembered rather than obeyed, as rule 2 does for the
/// desktop settling: focus that comes back keeps the window, focus that
/// stays away closes it once the window has been still this long.
pub const MOVE_GRACE_S: f64 = 2.0;

/// What the shell should do with the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Stay,
    Close,
}

/// What happened. Everything the gate is allowed to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The window was put on screen. The clock starts here, not at
    /// process start: a slow webview must not eat the grace.
    Shown,
    /// The compositor gave (`true`) or took (`false`) keyboard focus.
    Focus(bool),
    /// Time passed and nothing else happened.
    Tick,
    /// Somebody pressed one of the window's own buttons. Proof that a
    /// person is there, which only matters while focus has never arrived.
    Used,
    /// Somebody is dragging the window: they pressed on its header, or it
    /// moved under that drag. Proof of a person, like `Used`, and a
    /// focus-out within [`MOVE_GRACE_S`] of it is not a dismissal yet.
    Moved,
    /// The shell asked the window whether it has keyboard focus, because
    /// no focus event has reached the gate yet, and this is the answer
    /// (2026-10-08). A [`Event::Focus`] is the compositor's own word and
    /// supersedes it: once one has arrived, `Seen` changes nothing, so an
    /// answer read just before a real focus-out can never undo it. Until
    /// then a `Seen(true)` counts as the first focus-in, and a `Seen(false)`
    /// after it as a focus-out.
    Seen(bool),
}

/// The decision, as state plus one function.
///
/// `now` is monotonic seconds from any origin the shell likes — the shell
/// uses time since process start. Never a wall clock: a clock correction
/// mid-glance would either close the window or strand it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Gate {
    /// When the window went on screen. `None` until it has.
    shown_at: Option<f64>,
    /// The last time a person did something in the window, or the window
    /// was shown. The linger is measured from here.
    used_at: f64,
    /// The last time the window moved under a drag, if it ever has.
    moved_at: Option<f64>,
    focused_once: bool,
    has_focus: bool,
    /// A real focus event has arrived; from then on the shell's own
    /// answers ([`Event::Seen`]) are not needed and not taken.
    reported: bool,
    closed: bool,
}

impl Gate {
    pub fn step(&mut self, event: Event, now: f64) -> Act {
        if self.closed {
            // Said once, said for good: a second Close must not read as a
            // new decision, and nothing revives a closed window.
            return Act::Close;
        }
        match event {
            Event::Shown => {
                self.shown_at = Some(now);
                self.used_at = now;
                Act::Stay
            }
            Event::Focus(on) => {
                self.reported = true;
                self.focus(on, now)
            }
            Event::Seen(_) if self.reported => Act::Stay,
            Event::Seen(on) => self.focus(on, now),
            Event::Used => {
                self.used_at = now;
                Act::Stay
            }
            Event::Moved => {
                self.used_at = now;
                self.moved_at = Some(now);
                Act::Stay
            }
            Event::Tick => self.settle(now),
        }
    }

    /// Focus came (`true`) or went, by either word for it.
    fn focus(&mut self, on: bool, now: f64) -> Act {
        if on {
            self.focused_once = true;
            self.has_focus = true;
            Act::Stay
        } else {
            self.has_focus = false;
            self.settle(now)
        }
    }

    /// Whether the window has been focused at least once, for the log line
    /// that says which of the two worlds this desktop is.
    pub fn was_focused(&self) -> bool {
        self.focused_once
    }

    /// Whether the shell should ask the window about its focus
    /// ([`Event::Seen`]): only until the first real focus event, and never
    /// once the window is closed.
    pub fn asks(&self) -> bool {
        !self.reported && !self.closed
    }

    /// Seconds the window has been on screen, or 0 before it is.
    ///
    /// A `now` behind `shown_at` cannot happen with a monotonic clock and
    /// is floored anyway, so a shell that passes something else gets a
    /// window that closes late rather than one that closes instantly.
    fn age(&self, now: f64) -> Option<f64> {
        self.shown_at.map(|shown| (now - shown).max(0.0))
    }

    /// The whole rule, applied whenever the answer could have changed.
    fn settle(&mut self, now: f64) -> Act {
        let Some(age) = self.age(now) else {
            // Not on screen yet. Nothing that happens before the window
            // exists can dismiss it.
            return Act::Stay;
        };
        if self.has_focus {
            return Act::Stay;
        }
        if let Some(moved) = self.moved_at
            && (now - moved).max(0.0) < MOVE_GRACE_S
        {
            // Being dragged, or just let go: settled by a later tick.
            return Act::Stay;
        }
        if self.focused_once {
            // The ordinary path, and the only one Windows and macOS take:
            // focus was ours and is not any more.
            if age >= GRACE_S {
                self.closed = true;
                return Act::Close;
            }
            return Act::Stay;
        }
        // Focus never arrived. Rule 3.
        if (now - self.used_at).max(0.0) >= LINGER_S {
            self.closed = true;
            return Act::Close;
        }
        Act::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window is on screen and focused, and stays that way.
    fn opened(t: f64) -> Gate {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, t), Act::Stay);
        assert_eq!(g.step(Event::Focus(true), t + 0.02), Act::Stay);
        g
    }

    /// The bug this file exists for: on Wayland the window is focused and
    /// then loses focus about a second later, and the panel closed before
    /// anything was on screen long enough to read.
    #[test]
    fn a_focus_out_a_second_after_showing_is_not_a_dismissal() {
        let mut g = opened(0.0);
        assert_eq!(g.step(Event::Focus(false), 1.3), Act::Stay);
        // And the ticks through the rest of the grace agree.
        assert_eq!(g.step(Event::Tick, 1.5), Act::Stay);
        assert_eq!(g.step(Event::Tick, 1.99), Act::Stay);
    }

    /// And the other half, which is why the early focus-out is remembered
    /// rather than ignored: nothing else will arrive to close the window,
    /// so the tick at the end of the grace has to.
    #[test]
    fn an_early_focus_out_still_closes_the_window_when_the_grace_ends() {
        let mut g = opened(0.0);
        assert_eq!(g.step(Event::Focus(false), 0.5), Act::Stay);
        assert_eq!(g.step(Event::Tick, GRACE_S), Act::Close);
    }

    /// A window that got focus back inside the grace is a window nobody
    /// left: the desktop wobbled and settled on us.
    #[test]
    fn focus_that_comes_back_inside_the_grace_leaves_the_window_open() {
        let mut g = opened(0.0);
        assert_eq!(g.step(Event::Focus(false), 0.9), Act::Stay);
        assert_eq!(g.step(Event::Focus(true), 1.1), Act::Stay);
        for t in [2.0, 5.0, 60.0, 600.0] {
            assert_eq!(g.step(Event::Tick, t), Act::Stay, "at {t}");
        }
    }

    /// The behaviour that must survive this change: on Windows and macOS
    /// clicking away closes the panel.
    #[test]
    fn a_real_focus_out_after_the_grace_closes_the_window() {
        let mut g = opened(0.0);
        assert_eq!(g.step(Event::Tick, 1.0), Act::Stay);
        assert_eq!(g.step(Event::Focus(false), 4.0), Act::Close);
    }

    /// Rule 1: the focus-out the toolkit itself produces, before the
    /// window has ever been focused, closes nothing.
    #[test]
    fn a_focus_out_before_the_first_focus_in_is_not_a_dismissal() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 0.0), Act::Stay);
        assert_eq!(g.step(Event::Focus(false), 0.001), Act::Stay);
        assert_eq!(g.step(Event::Tick, GRACE_S + 1.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, 30.0), Act::Stay);
        assert!(!g.was_focused());
        // Focus arriving late is still focus, and the ordinary rule
        // resumes from there.
        assert_eq!(g.step(Event::Focus(true), 31.0), Act::Stay);
        assert_eq!(g.step(Event::Focus(false), 32.0), Act::Close);
    }

    /// Rule 3, and the reason it is not "wait for focus forever": this
    /// window has no decorations, no taskbar entry and no close button,
    /// and its Escape key needs the focus it never got.
    #[test]
    fn a_window_that_is_never_focused_closes_itself_rather_than_becoming_unclosable() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 100.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, 100.0 + LINGER_S - 0.1), Act::Stay);
        assert_eq!(g.step(Event::Tick, 100.0 + LINGER_S), Act::Close);
    }

    /// And a person who is plainly using it is not thrown out mid-click.
    #[test]
    fn using_an_unfocused_window_pushes_the_linger_back() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 0.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, LINGER_S - 1.0), Act::Stay);
        assert_eq!(g.step(Event::Used, LINGER_S - 1.0), Act::Stay);
        // The old deadline passes and the window is still there.
        assert_eq!(g.step(Event::Tick, LINGER_S + 1.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, 2.0 * LINGER_S - 1.5), Act::Stay);
        assert_eq!(g.step(Event::Tick, 2.0 * LINGER_S - 1.0), Act::Close);
    }

    /// Events that arrive before the window is on screen decide nothing:
    /// the grace is measured from the window, not from the process, so a
    /// webview that takes a second to start does not eat it.
    #[test]
    fn nothing_before_the_window_is_shown_can_close_it() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Focus(false), 0.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, 5.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, 5_000.0), Act::Stay);
        assert_eq!(g.step(Event::Shown, 5_000.0), Act::Stay);
        assert_eq!(g.step(Event::Focus(true), 5_000.1), Act::Stay);
        assert_eq!(g.step(Event::Tick, 5_001.0), Act::Stay);
        assert_eq!(g.step(Event::Focus(false), 5_003.0), Act::Close);
    }

    /// Once closed, closed: a late tick or a focus event from a window
    /// that is on its way out must not read as a new decision, and
    /// nothing revives it.
    #[test]
    fn a_closed_window_stays_closed() {
        let mut g = opened(0.0);
        assert_eq!(g.step(Event::Focus(false), 10.0), Act::Close);
        assert_eq!(g.step(Event::Focus(true), 10.1), Act::Close);
        assert_eq!(g.step(Event::Used, 10.2), Act::Close);
        assert_eq!(g.step(Event::Tick, 10.3), Act::Close);
    }

    /// A clock that goes backwards must not close the window instantly.
    /// The shell passes a monotonic clock, so this is a guard on the
    /// arithmetic rather than an expected input.
    #[test]
    fn time_going_backwards_never_closes_the_window() {
        let mut g = opened(100.0);
        assert_eq!(g.step(Event::Focus(false), 50.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, 0.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, 100.0 + GRACE_S), Act::Close);
    }

    /// The bug a drag would bring: a window manager that takes focus for
    /// the length of its move grab, and a gate that reads that focus-out,
    /// long after the grace, as the person leaving. The panel would close
    /// in the person's hand.
    #[test]
    fn dragging_the_window_by_its_header_does_not_close_it() {
        let mut g = opened(0.0);
        assert_eq!(g.step(Event::Moved, 30.0), Act::Stay, "the press");
        assert_eq!(g.step(Event::Focus(false), 30.05), Act::Stay, "the grab");
        for t in [30.5, 31.0, 31.5, 32.0, 32.5] {
            assert_eq!(g.step(Event::Moved, t), Act::Stay, "moving at {t}");
            assert_eq!(g.step(Event::Tick, t + 0.1), Act::Stay, "ticking at {t}");
        }
        // Let go: the window manager hands focus back.
        assert_eq!(g.step(Event::Focus(true), 32.7), Act::Stay);
        for t in [35.0, 60.0, 600.0] {
            assert_eq!(g.step(Event::Tick, t), Act::Stay, "at {t}");
        }
        // And clicking away afterwards still dismisses it.
        assert_eq!(g.step(Event::Focus(false), 601.0), Act::Close);
    }

    /// The other half, as rule 2 has it: a focus-out during a drag is
    /// remembered, so a window whose focus never comes back still closes
    /// once it has been still for the move grace.
    #[test]
    fn a_focus_out_during_a_drag_that_never_comes_back_closes_once_the_window_is_still() {
        let mut g = opened(0.0);
        assert_eq!(g.step(Event::Moved, 10.0), Act::Stay);
        assert_eq!(g.step(Event::Focus(false), 10.1), Act::Stay);
        assert_eq!(g.step(Event::Moved, 11.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, 11.0 + MOVE_GRACE_S - 0.1), Act::Stay);
        assert_eq!(g.step(Event::Tick, 11.0 + MOVE_GRACE_S), Act::Close);
    }

    /// A drag is a person: on a compositor that never focuses the window,
    /// it pushes the linger back just as a button does.
    #[test]
    fn dragging_an_unfocused_window_pushes_the_linger_back() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 0.0), Act::Stay);
        assert_eq!(g.step(Event::Moved, LINGER_S - 1.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, LINGER_S + 1.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, 2.0 * LINGER_S - 1.0), Act::Close);
    }

    /// The Hyprland report (2026-10-08): the panel stayed open on the first
    /// click away and closed on the second, because the gate never heard
    /// the first focus-in and took the first focus-out for the toolkit's
    /// opening move. The shell now asks the window; a focus it finds is
    /// the first focus-in, and the first real focus-out dismisses.
    #[test]
    fn a_focus_the_window_has_but_no_event_reported_makes_the_first_click_away_close_it() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 0.0), Act::Stay);
        assert_eq!(g.step(Event::Seen(false), 0.2), Act::Stay);
        assert_eq!(g.step(Event::Seen(true), 0.4), Act::Stay);
        assert!(g.was_focused());
        for t in [0.6, 1.0, 5.0, 9.8] {
            assert_eq!(g.step(Event::Seen(true), t), Act::Stay, "at {t}");
            assert_eq!(g.step(Event::Tick, t), Act::Stay, "at {t}");
        }
        assert_eq!(g.step(Event::Focus(false), 10.0), Act::Close);
    }

    /// Rule 2 holds for a focus the shell found: the desktop settling a
    /// second after the window appeared is still not a person leaving.
    #[test]
    fn a_found_focus_still_gives_the_desktop_its_grace() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 0.0), Act::Stay);
        assert_eq!(g.step(Event::Seen(true), 0.2), Act::Stay);
        assert_eq!(g.step(Event::Focus(false), 1.3), Act::Stay);
        assert_eq!(g.step(Event::Tick, GRACE_S - 0.01), Act::Stay);
        // And focus that comes back inside the grace keeps the window.
        assert_eq!(g.step(Event::Focus(true), 1.995), Act::Stay);
        for t in [2.0, 5.0, 60.0] {
            assert_eq!(g.step(Event::Tick, t), Act::Stay, "at {t}");
        }
        // Where it does not come back, the grace's end closes it.
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 0.0), Act::Stay);
        assert_eq!(g.step(Event::Seen(true), 0.2), Act::Stay);
        assert_eq!(g.step(Event::Seen(false), 1.3), Act::Stay);
        assert_eq!(g.step(Event::Tick, GRACE_S), Act::Close);
    }

    /// The same toolkit that dropped the focus-in can drop the focus-out:
    /// a focus the shell found and then finds gone is a focus-out.
    #[test]
    fn a_found_focus_that_is_found_gone_after_the_grace_closes_the_window() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 0.0), Act::Stay);
        assert_eq!(g.step(Event::Seen(true), 0.2), Act::Stay);
        assert_eq!(g.step(Event::Seen(true), 4.8), Act::Stay);
        assert_eq!(g.step(Event::Seen(false), 5.0), Act::Close);
    }

    /// The race the asking opens: the shell reads the window's focus on
    /// one thread while the real events arrive on another, so an answer
    /// can reach the gate after a newer event. A real event wins, always:
    /// a stale "focused" after a real focus-out must not leave a window
    /// nobody is looking at believing it has focus, with no event left
    /// that would ever close it.
    #[test]
    fn an_answer_that_arrives_after_a_real_focus_event_changes_nothing() {
        // Stale "focused" after the toolkit's own opening focus-out.
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 0.0), Act::Stay);
        assert_eq!(g.step(Event::Focus(false), 0.001), Act::Stay);
        assert!(!g.asks());
        assert_eq!(g.step(Event::Seen(true), 0.2), Act::Stay);
        assert!(!g.was_focused(), "a stale answer counted as focus");
        assert_eq!(g.step(Event::Tick, 30.0), Act::Stay);
        assert_eq!(g.step(Event::Tick, LINGER_S), Act::Close, "rule 3 still");
        // Stale "not focused" after a real focus-in.
        let mut g = opened(0.0);
        assert_eq!(g.step(Event::Seen(false), 5.0), Act::Stay);
        for t in [6.0, 60.0] {
            assert_eq!(g.step(Event::Tick, t), Act::Stay, "at {t}");
        }
        assert_eq!(g.step(Event::Focus(false), 61.0), Act::Close);
    }

    /// Asking finds nothing on a compositor that never focuses the window:
    /// rule 3 decides, exactly as it did before the shell asked.
    #[test]
    fn a_window_found_unfocused_every_time_lingers_and_then_goes() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 0.0), Act::Stay);
        let mut t = 0.2;
        while t < LINGER_S - 0.1 {
            assert_eq!(g.step(Event::Seen(false), t), Act::Stay, "at {t}");
            t += 0.2;
        }
        assert!(g.asks());
        assert_eq!(g.step(Event::Seen(false), LINGER_S), Act::Close);
        assert!(!g.asks(), "a closed window is not asked about");
    }

    /// Nothing the shell finds before the window is on screen decides
    /// anything, as for the events themselves.
    #[test]
    fn nothing_found_before_the_window_is_shown_can_close_it() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Seen(true), 0.0), Act::Stay);
        assert_eq!(g.step(Event::Seen(false), 5.0), Act::Stay);
        assert_eq!(g.step(Event::Shown, 5.0), Act::Stay);
        assert_eq!(g.step(Event::Seen(true), 5.2), Act::Stay);
        assert_eq!(
            g.step(Event::Seen(false), 6.0),
            Act::Stay,
            "inside the grace"
        );
        assert_eq!(g.step(Event::Tick, 5.0 + GRACE_S), Act::Close);
    }

    /// The whole Windows and macOS sequence, in order, as one sentence.
    #[test]
    fn the_ordinary_desktop_opens_stays_and_closes_when_the_person_leaves() {
        let mut g = Gate::default();
        assert_eq!(g.step(Event::Shown, 0.0), Act::Stay);
        assert_eq!(g.step(Event::Focus(true), 0.01), Act::Stay);
        for t in 1..40 {
            assert_eq!(g.step(Event::Tick, f64::from(t) * 0.25), Act::Stay);
        }
        assert_eq!(g.step(Event::Focus(false), 10.0), Act::Close);
    }
}
