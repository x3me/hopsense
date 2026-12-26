//! The `apps` and `sockets` modules on the loop (`design/apps.md`): the
//! system's TCP table read off the loop while the rule says either runs,
//! and nothing at all while neither does.
//!
//! The reading is a thread's, parked until the loop asks
//! ([`Threaded`]): the kernel's dump and, for `apps`, the walk of `/proc`
//! that names new connections' programs, bounded in time, so a slow walk
//! never holds the loop's probes. The loop asks every
//! [`WATCHED_EVERY_S`] while someone looks at the programs (the window's
//! Apps view, a stream of the `apps` key: `recent::READER_APPS_FILE`) and
//! every [`UNWATCHED_EVERY_S`] otherwise, folds each reading
//! into the programs' rates and totals (`hopsense_core::sockets`), and
//! publishes the newest in `live.json`'s `modules`. Nothing is written to
//! the history, and nothing leaves this computer: both modules are
//! `upload: never`, and no record carries their readings.

use hopsense_core::platform::Route;
use hopsense_core::sockets::{self, Sample, Timing, Traffic};

/// The least time between two asks of the rule: a switch from the panel,
/// a pause or a new configuration is followed at once
/// ([`Apps::recheck`]), one typed at a terminal within this.
pub(crate) const LOOK_EVERY_S: f64 = 10.0;
/// While someone looks at the programs: the reference's cadence.
pub(crate) const WATCHED_EVERY_S: f64 = 3.0;
/// Otherwise, for the totals: a tenth of the reads.
pub(crate) const UNWATCHED_EVERY_S: f64 = 30.0;
/// A reading not back by then is given up, and asked for again.
const ANSWER_WITHIN_S: f64 = 10.0;

/// A reader of the system's TCP table, off the loop.
pub trait Sampler {
    /// Ask for one reading: with the programs' names (`apps`) or without,
    /// and the counters of the route's interface beside it. `now` is the
    /// loop's clock, which a fake stamps its reading with.
    fn ask(&self, now: f64, names: bool, route: Option<Route>);
    /// The reading asked for, once it is done; `None` until then.
    fn take(&self) -> Option<Sample>;
}

/// Whether a reading is due ([`Apps::ask_due`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ask {
    No,
    Now,
    /// Due if someone looks at the programs.
    IfWatched,
}

#[derive(Default)]
pub(crate) struct Apps {
    sampler: Option<Box<dyn Sampler>>,
    /// When the rule was last asked; `None` asks on the next tick.
    looked_at: Option<f64>,
    /// The platform gave no reader: not asked again until the rule
    /// changes its answer.
    refused: bool,
    /// What the rule says, and paused or not.
    pub apps: bool,
    pub sockets: bool,
    paused: bool,
    /// A reading asked for and not yet taken, since then.
    asked: Option<f64>,
    /// When the last reading was asked for.
    last_ask: Option<f64>,
    traffic: Traffic,
    timing: Timing,
    #[cfg(test)]
    pub starts: usize,
}

impl Apps {
    /// Whether the rule is due to be asked.
    pub fn due(&self, now: f64) -> bool {
        self.looked_at
            .is_none_or(|t| now < t || now - t >= LOOK_EVERY_S)
    }

    /// Ask again on the next tick: a choice or the sink's section changed.
    pub fn recheck(&mut self) {
        self.looked_at = None;
    }

    /// Either module runs: a reader is wanted.
    pub fn on(&self) -> bool {
        self.apps || self.sockets
    }

    #[cfg(test)]
    pub fn reading(&self) -> bool {
        self.sampler.is_some()
    }

    /// Follow the rule's answer: a reader made through `start` when either
    /// module runs and none is there, dropped with everything it read when
    /// neither does. A pause keeps the totals and reads nothing.
    pub fn follow(
        &mut self,
        now: f64,
        apps: bool,
        sockets: bool,
        paused: bool,
        start: impl FnOnce() -> Option<Box<dyn Sampler>>,
    ) {
        self.looked_at = Some(now);
        let was = (self.apps, self.sockets);
        self.apps = apps;
        self.sockets = sockets;
        if self.paused != paused {
            self.paused = paused;
            self.traffic.forget_interval();
        }
        if !self.on() {
            if self.sampler.take().is_some() {
                log::info!("apps: stopped reading the system's connections");
            }
            self.refused = false;
            self.asked = None;
            self.last_ask = None;
            self.traffic = Traffic::default();
            self.timing = Timing::default();
            return;
        }
        if !apps && was.0 {
            // Names and totals go with the module.
            self.traffic = Traffic::default();
        }
        if !sockets && was.1 {
            self.timing = Timing::default();
        }
        if self.sampler.is_none() && (!self.refused || was != (apps, sockets)) {
            #[cfg(test)]
            {
                self.starts += 1;
            }
            self.sampler = start();
            self.refused = self.sampler.is_none();
            if self.sampler.is_some() {
                log::info!(
                    "apps: reading the system's connections ({})",
                    match (apps, sockets) {
                        (true, true) => "programs and timing",
                        (true, false) => "programs",
                        _ => "timing",
                    }
                );
            }
        }
    }

    /// A seam (a pause, a sleep, a step of the clock): the next reading is
    /// a baseline.
    pub fn lose_sight(&mut self) {
        self.traffic.forget_interval();
    }

    /// Whether a reading is due now. [`Ask::IfWatched`] once the shorter
    /// cadence has passed: whether someone reads is a mark to look at, so
    /// it is looked at only then.
    pub fn ask_due(&self, now: f64) -> Ask {
        if self.sampler.is_none() || self.paused || self.asked.is_some() {
            return Ask::No;
        }
        match self.last_ask {
            None => Ask::Now,
            Some(t) if now < t => Ask::Now,
            Some(t) if now - t >= UNWATCHED_EVERY_S => Ask::Now,
            Some(t) if now - t >= WATCHED_EVERY_S => Ask::IfWatched,
            Some(_) => Ask::No,
        }
    }

    /// Ask for a reading.
    pub fn ask(&mut self, now: f64, route: Option<Route>) {
        if let Some(s) = &self.sampler {
            s.ask(now, self.apps, route);
            self.asked = Some(now);
            self.last_ask = Some(now);
        }
    }

    /// Take a reading that is back, and fold it in.
    pub fn poll(&mut self, now: f64) {
        let Some(since) = self.asked else {
            return;
        };
        let Some(sampler) = &self.sampler else {
            return;
        };
        match sampler.take() {
            Some(sample) => {
                self.asked = None;
                if self.paused {
                    return;
                }
                if !sample.whole() {
                    log::debug!(
                        "apps: a reading not whole ({}): no rate until the next whole one",
                        if sample.failed { "failed" } else { "cut short" }
                    );
                }
                if let Some(w) = sample.walk.filter(|w| w.cut) {
                    log::info!(
                        "apps: the walk for programs' names stopped at its limit ({} processes, {:.0} ms); the rest are looked for later",
                        w.processes,
                        w.elapsed_ms
                    );
                }
                if self.apps {
                    self.traffic.fold(&sample);
                }
                if self.sockets {
                    // A table that could not be read is no figure; a cut
                    // one is still a fair sample of connections to time.
                    self.timing = if sample.failed {
                        Timing::default()
                    } else {
                        sockets::timing(sample.t, &sample.socks)
                    };
                }
            }
            None if now - since > ANSWER_WITHIN_S || now < since => self.asked = None,
            None => {}
        }
    }

    /// `live.json`'s `modules.apps`, while the module runs.
    pub fn apps_reading(&self) -> Option<sockets::Apps> {
        self.apps.then(|| self.traffic.reading.clone())
    }

    /// `live.json`'s `modules.sockets`, while the module runs.
    pub fn sockets_reading(&self) -> Option<Timing> {
        self.sockets.then(|| self.timing.clone())
    }
}

// ------------------------------------------------------------ the reader

/// The reader on Linux: one named thread, parked on a condition variable
/// until the loop asks, which wakes it for that one reading; it ends when
/// the reader is dropped. No timer of its own, so a module turned on costs
/// a wakeup a reading and nothing between.
#[cfg(target_os = "linux")]
pub(crate) struct Threaded {
    inner: std::sync::Arc<Slot>,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
struct Slot {
    state: std::sync::Mutex<SlotState>,
    wake: std::sync::Condvar,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
struct SlotState {
    asked: Option<(bool, Option<Route>)>,
    done: Option<Sample>,
    closed: bool,
}

#[cfg(target_os = "linux")]
impl Threaded {
    pub fn start() -> Option<Threaded> {
        let inner = std::sync::Arc::new(Slot::default());
        let worker = inner.clone();
        let spawned = std::thread::Builder::new()
            .name("apps".into())
            .spawn(move || {
                let mut owners = hopsense_core::platform::procsock::Owners::default();
                let mut said_refused = false;
                loop {
                    let (names, route) = {
                        let Ok(mut g) = worker.state.lock() else {
                            return;
                        };
                        while g.asked.is_none() && !g.closed {
                            g = match worker.wake.wait(g) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        }
                        if g.closed {
                            return;
                        }
                        match g.asked.take() {
                            Some(a) => a,
                            None => continue,
                        }
                    };
                    let sample = read(names, route.as_ref(), &mut owners, &mut said_refused);
                    if let Ok(mut g) = worker.state.lock() {
                        g.done = Some(sample);
                    }
                }
            });
        match spawned {
            Ok(_) => Some(Threaded { inner }),
            Err(e) => {
                log::warn!("apps: no thread to read with ({e})");
                None
            }
        }
    }
}

/// One reading: the dump, the interface's counters at the same moment,
/// then the programs' names when asked.
#[cfg(target_os = "linux")]
fn read(
    names: bool,
    route: Option<&Route>,
    owners: &mut hopsense_core::platform::procsock::Owners,
    said_refused: &mut bool,
) -> Sample {
    use hopsense_core::platform::{self, procsock, sockdiag};
    use hopsense_core::sockets::{Owner, Sock};
    let started = std::time::Instant::now();
    let table = procsock::tcp_table(sockdiag::MAX_SOCKETS);
    let dump_ms = started.elapsed().as_secs_f64() * 1000.0;
    let (mut rows, truncated) = match table {
        Ok(t) => {
            *said_refused = false;
            t
        }
        Err(e) => {
            if !*said_refused {
                log::warn!("apps: the system's connections could not be read: {e}");
                *said_refused = true;
            }
            // A reading of nothing, never an empty table: nothing is named
            // and the fold counts nothing from it.
            return Sample {
                t: hopsense_core::probe::wall_now(),
                failed: true,
                dump_ms,
                ..Sample::default()
            };
        }
    };
    // A loopback connection, or one the kernel gave no figures for, counts
    // nowhere: its program is never looked for.
    rows.retain(|r| !r.loopback && r.info.is_some());
    let counters = route
        .and_then(platform::counters)
        .map(|c| (c.rx_bytes, c.tx_bytes));
    let t = hopsense_core::probe::wall_now();
    let (owners, walk) = if names {
        let (o, w) = owners.name(&rows);
        (o, Some(w))
    } else {
        // SAFETY: getuid cannot fail.
        let me = unsafe { libc::getuid() };
        let o = rows
            .iter()
            .map(|r| {
                if r.uid == me {
                    Owner::Unnamed
                } else {
                    Owner::OtherUser
                }
            })
            .collect();
        (o, None)
    };
    let socks = rows
        .iter()
        .zip(owners)
        .filter_map(|(r, o)| Sock::of(r, o))
        .collect();
    Sample {
        t,
        socks,
        truncated,
        failed: false,
        counters,
        dump_ms,
        walk,
    }
}

#[cfg(target_os = "linux")]
impl Sampler for Threaded {
    fn ask(&self, _now: f64, names: bool, route: Option<Route>) {
        if let Ok(mut g) = self.inner.state.lock() {
            g.asked = Some((names, route));
            g.done = None;
            self.inner.wake.notify_one();
        }
    }

    fn take(&self) -> Option<Sample> {
        self.inner.state.lock().ok()?.done.take()
    }
}

#[cfg(target_os = "linux")]
impl Drop for Threaded {
    fn drop(&mut self) {
        if let Ok(mut g) = self.inner.state.lock() {
            g.closed = true;
            self.inner.wake.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hopsense_core::sockets::{Owner, Sock};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct Table {
        socks: Vec<Sock>,
        asked: Vec<(f64, bool)>,
        pending: Option<f64>,
        alive: usize,
        /// The next reading fails.
        fail: bool,
    }

    struct Fake(Rc<RefCell<Table>>);
    impl Sampler for Fake {
        fn ask(&self, now: f64, names: bool, _route: Option<Route>) {
            let mut t = self.0.borrow_mut();
            t.asked.push((now, names));
            t.pending = Some(now);
        }
        fn take(&self) -> Option<Sample> {
            let mut t = self.0.borrow_mut();
            let at = t.pending.take()?;
            Some(Sample {
                t: at,
                socks: t.socks.clone(),
                failed: std::mem::take(&mut t.fail),
                ..Sample::default()
            })
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            self.0.borrow_mut().alive -= 1;
        }
    }

    fn starter(t: &Rc<RefCell<Table>>) -> impl FnOnce() -> Option<Box<dyn Sampler>> + use<> {
        let t = t.clone();
        move || {
            t.borrow_mut().alive += 1;
            Some(Box::new(Fake(t)) as Box<dyn Sampler>)
        }
    }

    fn firefox(cookie: u64, down: u64) -> Sock {
        Sock {
            cookie,
            owner: Owner::Program("firefox".into()),
            acked: 0,
            received: down,
            srtt_ms: None,
            min_rtt_ms: None,
            retrans: 0,
        }
    }

    #[test]
    fn it_reads_only_while_the_rule_says_either_runs() {
        let table = Rc::new(RefCell::new(Table::default()));
        let mut a = Apps::default();
        a.follow(0.0, false, false, false, || panic!("started while off"));
        assert!(!a.reading() && a.apps_reading().is_none() && a.sockets_reading().is_none());
        a.follow(10.0, true, false, false, starter(&table));
        assert!(a.reading() && a.apps_reading().is_some() && a.sockets_reading().is_none());
        assert_eq!(table.borrow().alive, 1);
        // The same answer starts nothing more.
        a.follow(20.0, true, true, false, || panic!("started twice"));
        assert!(a.sockets_reading().is_some());
        a.follow(30.0, false, false, false, || panic!("started while off"));
        assert_eq!(table.borrow().alive, 0, "the reader is dropped");
        assert!(a.apps_reading().is_none());
    }

    #[test]
    fn the_cadence_follows_whether_someone_reads() {
        let table = Rc::new(RefCell::new(Table::default()));
        let mut a = Apps::default();
        a.follow(0.0, true, true, false, starter(&table));
        assert_eq!(a.ask_due(0.0), Ask::Now, "the first whoever reads");
        a.ask(0.0, None);
        assert_eq!(a.ask_due(1.0), Ask::No, "one at a time");
        a.poll(0.5);
        assert_eq!(a.ask_due(2.0), Ask::No);
        assert_eq!(
            a.ask_due(3.0),
            Ask::IfWatched,
            "every 3 s while someone reads"
        );
        assert_eq!(a.ask_due(30.0), Ask::Now, "every 30 s whoever reads");
        // Paused: nothing is read.
        a.follow(31.0, true, true, true, || panic!("started again"));
        assert_eq!(a.ask_due(100.0), Ask::No);
    }

    #[test]
    fn a_reading_is_folded_and_a_pause_counts_nothing() {
        let table = Rc::new(RefCell::new(Table::default()));
        let mut a = Apps::default();
        a.follow(0.0, true, false, false, starter(&table));
        table.borrow_mut().socks = vec![firefox(1, 0)];
        a.ask(0.0, None);
        a.poll(0.0);
        table.borrow_mut().socks = vec![firefox(1, 9000)];
        a.ask(3.0, None);
        a.poll(3.0);
        let r = a.apps_reading().unwrap();
        assert_eq!(r.top[0].down_bytes_per_s, Some(3000.0));
        assert_eq!(
            table.borrow().asked,
            vec![(0.0, true), (3.0, true)],
            "names asked for apps"
        );
        // Paused, then resumed: what moved across it is not counted.
        a.follow(4.0, true, false, true, || None);
        a.follow(60.0, true, false, false, || None);
        table.borrow_mut().socks = vec![firefox(1, 900_000)];
        a.ask(60.0, None);
        a.poll(60.0);
        let r = a.apps_reading().unwrap();
        assert_eq!(r.interval_s, None);
        assert_eq!(r.top[0].down_total_bytes, 9000);
    }

    /// A failed read is no figure: no rate, no timing, and the next
    /// reading a baseline.
    #[test]
    fn a_failed_read_says_nothing_and_the_next_is_a_baseline() {
        let table = Rc::new(RefCell::new(Table::default()));
        let mut a = Apps::default();
        a.follow(0.0, true, true, false, starter(&table));
        let timed = |c, down| Sock {
            srtt_ms: Some(20.0),
            min_rtt_ms: Some(10.0),
            acked: 5_000,
            ..firefox(c, down)
        };
        let read = |a: &mut Apps, t: f64, down: u64, fail: bool| {
            let mut tb = table.borrow_mut();
            tb.socks = vec![timed(1, down), timed(2, down), timed(3, down)];
            tb.fail = fail;
            drop(tb);
            a.ask(t, None);
            a.poll(t);
        };
        read(&mut a, 0.0, 1_000_000, false);
        read(&mut a, 3.0, 1_003_000, false);
        assert_eq!(
            a.apps_reading().unwrap().top[0].down_bytes_per_s,
            Some(3_000.0)
        );
        assert!(a.sockets_reading().unwrap().rtt_p50_ms.is_some());
        read(&mut a, 6.0, 0, true);
        assert_eq!(a.apps_reading().unwrap().top[0].down_bytes_per_s, None);
        assert_eq!(a.sockets_reading().unwrap(), Timing::default());
        read(&mut a, 9.0, 1_009_000, false);
        let r = a.apps_reading().unwrap();
        assert_eq!((r.interval_s, r.top[0].down_total_bytes), (None, 9_000));
        read(&mut a, 12.0, 1_012_000, false);
        let r = a.apps_reading().unwrap();
        assert_eq!(r.top[0].down_bytes_per_s, Some(3_000.0));
        assert_eq!(r.top[0].down_total_bytes, 18_000);
    }

    #[test]
    fn a_reading_never_answered_is_given_up() {
        let table = Rc::new(RefCell::new(Table::default()));
        let mut a = Apps::default();
        a.follow(0.0, false, true, false, starter(&table));
        a.ask(0.0, None);
        table.borrow_mut().pending = None;
        a.poll(5.0);
        assert_eq!(a.ask_due(5.0), Ask::No);
        a.poll(11.0);
        assert_eq!(a.ask_due(11.0), Ask::IfWatched);
        assert_eq!(
            table.borrow().asked[0],
            (0.0, false),
            "no names for timing alone"
        );
    }
}
