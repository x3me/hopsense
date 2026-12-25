//! Windows and macOS: the tray on the tao event loop, which owns the main
//! thread while the measurement loop runs on its own.
//!
//! The status item is built **inside** the loop, on the first `Init` event,
//! and not before `run` is called. That is a macOS constraint and it is not
//! cosmetic: a status item created on the main thread before the event loop
//! has started is accepted, reports itself as created, and never appears in
//! the menu bar. Three Macs showed `tray: item created` in the log with
//! nothing on screen (2026-09-09). Windows and the Linux ksni backend do not
//! care about the order, which is why only macOS ever showed it.
//!
//! Everything that is not the platform item stays where it was: the
//! measurement thread still starts before the loop, so nothing about probing
//! changes with this.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoop};
use tray_icon::menu::MenuEvent;

use super::{Measurement, Ui};
use crate::config::{AgentConfig, brand};

/// Cadence of the tray's housekeeping pass (panel reap, startup layout logs,
/// anchor publish, light/dark bar check, `open-request.json`, `open_if_asked`,
/// and `should_exit`). Delivered through `EventLoopProxy::send_event` while
/// `tao` rests in `ControlFlow::Wait`, avoiding `tao` 0.37's `WaitUntil`
/// 100 ns repeating `CFRunLoopTimer` spin on macOS.
const TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Background ticker that wakes the event loop at a fixed interval without
/// relying on `ControlFlow::WaitUntil`, coalescing ticks while one is still
/// queued (for instance while a modal dialog is open) and stopping promptly
/// on shutdown via a condvar.
struct WakeTicker {
    stop: Arc<(Mutex<bool>, Condvar)>,
    pending: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl WakeTicker {
    fn start(interval: Duration, wake: impl Fn() -> bool + Send + 'static) -> Self {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let pending = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let pending_t = pending.clone();
        let handle = std::thread::Builder::new()
            .name("tray-tick".into())
            .spawn(move || {
                let (lock, cv) = &*stop_t;
                let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
                while !*stopped {
                    let (guard, _) = cv
                        .wait_timeout(stopped, interval)
                        .unwrap_or_else(|e| e.into_inner());
                    stopped = guard;
                    if *stopped {
                        break;
                    }
                    if !pending_t.swap(true, Ordering::AcqRel) && !wake() {
                        break;
                    }
                }
            });
        let handle = match handle {
            Ok(h) => Some(h),
            Err(e) => {
                log::warn!("tray: no wake ticker thread ({e}); periodic refreshes paused");
                None
            }
        };
        Self {
            stop,
            pending,
            handle,
        }
    }

    fn mark_consumed(&self) {
        self.pending.store(false, Ordering::Release);
    }

    fn stop(&mut self) {
        let (lock, cv) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WakeTicker {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn run(cfg: AgentConfig, state_dir: PathBuf, running: Arc<AtomicBool>, opened: bool) -> i32 {
    let shared = crate::control::Shared::new();
    let brand = brand();
    let mut measurement =
        Measurement::start(cfg, state_dir.clone(), running.clone(), shared.clone());

    #[allow(unused_mut)]
    let mut event_loop: EventLoop<()> = EventLoop::new();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        // A menu-bar item, no Dock icon, no app menu.
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }

    // Wake the loop directly (`CFRunLoopSource` on macOS, `PostMessageW` on
    // Windows) on every menu click, reopen event, or 1 Hz housekeeping tick.
    let proxy = event_loop.create_proxy();
    let (menu_tx, menu_rx) = std::sync::mpsc::channel();
    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
        let _ = menu_tx.send(ev);
        let _ = menu_proxy.send_event(());
    }));
    let tick_proxy = proxy.clone();
    let mut ticker = WakeTicker::start(TICK_INTERVAL, move || tick_proxy.send_event(()).is_ok());

    // Built on `Init` below. `None` also covers a machine with no desktop to
    // draw on: the loop still runs, the measurement still uploads, and the
    // agent is headless rather than dead.
    let mut ui: Option<Ui> = None;
    let brand_name = brand.name.clone();
    let loop_running = running.clone();
    // This copy moved itself out of its disk image: an end asked for, as a
    // Quit is, so it ends with 0 whatever the measurement says.
    let mut moved_away = false;

    // The loop ends the process with the code it is left with, so the
    // measurement's is carried: 1 from a loop that could not start is what
    // launchd and the Windows logon task restart on (`tray_exit_code`).
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
                // macOS's "opened again" by a handler of our own, before
                // anything below can put a dialog up (`mac_reopen`).
                #[cfg(target_os = "macos")]
                if !super::mac_reopen::install(proxy.clone()) {
                    log::warn!("tray: no reopen handler of our own; tao's event is the way in");
                }
                // The one place the item may be built.
                ui = Ui::new(
                    shared.clone(),
                    running.clone(),
                    state_dir.clone(),
                    brand_name.clone(),
                );
                if ui.is_none() {
                    log::warn!("tray: no item; running headless");
                }
                // Opened from its disk image: offer the move once the item
                // is up, and end this copy if it was moved (`macinstall`).
                #[cfg(target_os = "macos")]
                let moved = super::offer_move(&brand_name);
                #[cfg(not(target_os = "macos"))]
                let moved = false;
                if moved {
                    moved_away = true;
                    running.store(false, Ordering::Relaxed);
                }
                // A person opened the app: a window answers it, not only an
                // icon in the menu bar.
                // A copy that moved itself does not: the moved copy opens,
                // and answers.
                if opened && !moved {
                    match ui.as_mut() {
                        Some(ui) => ui.ask_to_open("opened"),
                        None => log::info!("opened, with no menu-bar item to show a window from"),
                    }
                }
                // Run the first pass immediately so startup logs, initial
                // anchor, `opened`, and `moved_away` exit do not wait 1 s.
                let _ = proxy.send_event(());
            }
            // Opened again while it runs, through tao: only where the
            // handler above was not installed, since it replaces AppKit's,
            // which is what calls tao (macOS; never sent elsewhere).
            Event::Reopen { .. } => {
                if let Some(ui) = ui.as_mut() {
                    ui.ask_to_open("opened again, through tao");
                    let _ = proxy.send_event(());
                }
            }
            Event::UserEvent(()) => {
                ticker.mark_consumed();
                if let Some(ui) = ui.as_mut() {
                    // Opened again while it runs: from Finder, Launchpad,
                    // Spotlight or another `open` of this bundle, before this
                    // pass refreshes, so the window opens on it.
                    #[cfg(target_os = "macos")]
                    if super::mac_reopen::take() {
                        ui.ask_to_open("opened again");
                    }
                    while let Ok(ev) = menu_rx.try_recv() {
                        ui.on_menu_event(ev.id().0.as_str());
                    }
                    ui.refresh();
                    if ui.should_exit() {
                        ticker.stop();
                        let code = measurement.join();
                        *control_flow = ControlFlow::ExitWithCode(crate::tray_exit_code(
                            ui.quitting || moved_away,
                            code,
                        ));
                    }
                } else if !loop_running.load(Ordering::Relaxed) {
                    // Headless: nothing can press Quit, so the signal
                    // handler and the measurement thread decide the end.
                    ticker.stop();
                    let code = measurement.join();
                    *control_flow =
                        ControlFlow::ExitWithCode(crate::tray_exit_code(moved_away, code));
                }
            }
            Event::LoopDestroyed => {
                ticker.stop();
                measurement.join();
            }
            _ => {}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// `tao` 0.37's `ControlFlow::WaitUntil` installs a repeating
    /// `CFRunLoopTimer` with a 100 ns interval on macOS, so any coalesced
    /// wakeup spins `__CFRunLoopDoTimer` hundreds of thousands of times in
    /// userspace (~0.18% of a core). The tray loop must stay in
    /// `ControlFlow::Wait` and wake via `EventLoopProxy::send_event`.
    #[test]
    fn tao_loop_uses_wait_not_wait_until() {
        let src = include_str!("tao_loop.rs");
        let code: String = src
            .split("#[cfg(test)]")
            .next()
            .unwrap_or(src)
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !code.contains("ControlFlow::WaitUntil"),
            "tao_loop must not use ControlFlow::WaitUntil (100 ns CFRunLoopTimer spin on macOS)"
        );
        assert!(
            code.contains("ControlFlow::Wait"),
            "tao_loop must rest in ControlFlow::Wait"
        );
        assert!(
            !code.contains("Event::NewEvents(_) | Event::UserEvent"),
            "tao_loop must not refresh on stray Event::NewEvents(_)"
        );
    }

    #[test]
    fn wake_ticker_coalesces_until_consumed_and_stops_promptly() {
        let (tx, rx) = mpsc::channel();
        let mut ticker = WakeTicker::start(Duration::from_millis(10), move || tx.send(()).is_ok());

        // First tick arrives.
        rx.recv_timeout(Duration::from_secs(2))
            .expect("first wake tick");
        // While unconsumed (e.g. a modal dialog is open), further ticks coalesce.
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            rx.try_recv().is_err(),
            "unconsumed ticks must coalesce instead of piling up"
        );
        // Once consumed, the next tick arrives.
        ticker.mark_consumed();
        rx.recv_timeout(Duration::from_secs(2))
            .expect("next wake tick after consumption");
        ticker.stop();

        // Stopping a long-interval ticker wakes its condvar immediately.
        let mut long_ticker = WakeTicker::start(Duration::from_secs(3600), || true);
        long_ticker.stop();

        // A closed wake target terminates the worker cleanly.
        let (done_tx, done_rx) = mpsc::channel();
        let mut closed = WakeTicker::start(Duration::from_millis(10), move || {
            let _ = done_tx.send(());
            false
        });
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("closed-loop wake attempt");
        closed.stop();
    }
}
