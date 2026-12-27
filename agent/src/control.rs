//! What the tray and the loop share: a snapshot the loop publishes for the
//! icon and tooltip, and the controls the tray sets (pause, quit). Plain
//! data behind a mutex; no callbacks across threads.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::version::UpdateNotice;

/// The three legs' typical latency, as the tray shows them. `None` is a
/// leg not measured or withheld (the wrong-direction rule), never a zero.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Legs {
    pub local_ms: Option<f64>,
    /// Gateway → the ISP's edge; `None` when no edge instrument is
    /// configured, which the tray shows by omitting the segment.
    pub isp_ms: Option<f64>,
    pub internet_ms: Option<f64>,
    /// The whole round trip to the internet, the near leg included:
    /// measured even when the router answers no ping and so the split into
    /// `local_ms` and `internet_ms` cannot be made (2026-09-19).
    pub total_ms: Option<f64>,
    /// The local leg is labelled `Wi-Fi` on a wireless interface.
    pub wireless: bool,
    /// The gateway is a phone sharing its connection
    /// (`network.kind == tether`). The stop is the phone rather than a
    /// router, and everything past it is the phone's mobile connection and
    /// the internet beyond, which nothing here can split: no sentence may
    /// name the subscriber's ISP.
    pub tether: bool,
    /// The probes measure through a VPN (`Snapshot::vpn` says which): the
    /// stop past the router is the tunnel, and no sentence may name the
    /// ISP either.
    pub vpn: bool,
    /// The router is not being asked at all: its own address routes into a
    /// tunnel and it cannot be probed on its link (2026-10-11). Without a
    /// figure the near hop is then "not measured", never "silent".
    pub router_unprobed: bool,
    /// The same legs at p95, from the window the index's delay is scored
    /// from: the last flushed minute's row while it is fresh, as the
    /// per-app verdicts read it, and the live window's before the first
    /// minute or after a gap. What the hop to blame is chosen by, as the
    /// per-app verdicts and the device page choose it (`apps::blame`): the
    /// delay that makes the index low is the tail, and a Wi-Fi that retries
    /// moves its tail and not its median. The figures a person reads stay
    /// the live medians above. `None` is a tail not measured or withheld.
    pub local_p95: Option<f64>,
    pub isp_p95: Option<f64>,
    pub internet_p95: Option<f64>,
}

/// The tunnel the probes measure through, as the tray names it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VpnView {
    pub iface: String,
    /// Scored internet instruments through the tunnel, of those whose route
    /// was read: equal on a full tunnel.
    pub via: usize,
    pub probed: usize,
}

/// The last content check on this network.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Speed {
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    pub at: Option<f64>,
    /// Eligible to set the index (`score::speed_scored`).
    pub scored: bool,
    /// How many checks the median above was taken over, so a surface can
    /// say what the figure is rather than guessing that it is the newest
    /// one (2026-09-22, asked on a live panel: "why is last check empty").
    pub samples: i64,
    /// This network's own normal, the p90 of its last thirty days of
    /// checks (`score::speed_from_history`), or `None` until it has enough of
    /// them. What the degradation penalty is measured against, carried
    /// here so the figure that produced a score travels with it.
    pub baseline_down: Option<f64>,
    /// The Speed pillar the index was built from: the median above, judged
    /// against `baseline_down`. `None` when the figure is not eligible to
    /// score, which is also when the index carries no Speed at all.
    ///
    /// Every surface that names a Speed shows this one. The panel used to
    /// derive its own from the last check alone and printed it beside an
    /// index built from this, so the two disagreed whenever a line had
    /// just recovered (2026-09-22).
    pub score: Option<f64>,
}

/// Set by the tray, read by the loop every tick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Control {
    /// Probes stop until this wall time; uploads of what is queued go on.
    pub paused_until: Option<f64>,
    pub quit: bool,
    /// Set when something outside the loop enrolled this device, so the
    /// loop re-reads its identity instead of staying unenrolled until the
    /// process is restarted. The tray's dialog is the only thing that
    /// sets it; the loop clears it when it has acted.
    pub reload_identity: bool,
    /// Set by the tray's "Leave this service" once the person confirmed;
    /// the loop takes it (`Shared::take_leave_request`) and does the leave.
    pub leave: bool,
    /// The person chose Update in the menu: the loop starts the install
    /// (design/updates.md).
    pub update: bool,
}

/// Published by the loop, read by the tray about once a second.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// Digits or the gauge on a Linux bar (`tray::display`), as chosen.
    pub tray_display: crate::tray::display::TrayDisplay,
    /// The Linux tray icon is to be out of the bar (`settings::tray_icon`,
    /// `Daemon::tray_hidden_now`); never on macOS or Windows.
    pub tray_hidden: bool,
    pub t: f64,
    /// `ok`, `local-down`, `wan-down`, `tunnel-down`, `no-route`,
    /// `captive`, `paused`; empty before the loop's first publication.
    pub state: String,
    /// The 0–100 index, withheld while a leg is confirmed down
    /// (`score::scored_now`) and absent before the first measurement.
    pub index: Option<i64>,
    /// The band word for the index: `excellent`, `good`, …
    pub band: Option<String>,
    /// Whether the live window (the last 30 s) holds any probe sample, a
    /// loss included: false before the first one, and while nothing is
    /// sent at all (a pause, no network).
    pub has_data: bool,
    pub legs: Legs,
    /// `Some` while the probes measure through a VPN.
    pub vpn: Option<VpnView>,
    /// Speed checks are skipped on this connection: a phone hotspot, or one
    /// the platform marked metered. Said beside the speed rather than left
    /// as a blank that reads as a fault.
    pub checks_paused: bool,
    /// Why the newest speed check had no figure, its record's `failure`
    /// (`down:http-429`), while it ran recently enough to have counted:
    /// the rule the panel and the device page say it by. `None` once a
    /// check passes.
    pub speed_failure: Option<String>,
    pub loss: Option<f64>,
    /// The near leg's loss over the last ten minutes on this network
    /// (`score::local_loss`): said in place of a healthy verdict once it is
    /// amber (`verdict::Case::LocalLoss`).
    pub local_loss: Option<hopsense_core::score::LocalLoss>,
    /// When the current confirmed outage began, so the sentence can say
    /// since when; `None` when there is none or the onset is unknown.
    pub outage_since: Option<f64>,
    /// When fresh names stopped resolving while both legs answer (the open
    /// `dns-failing` interval, `probe::dns::FailWatch`); `None` otherwise.
    pub lookups_failing_since: Option<f64>,
    /// Which DNS server fails, while names do and a check has settled it
    /// (`probe::dns_check`); `None` otherwise.
    pub lookups_cause: Option<hopsense_core::probe::dns_check::Finding>,
    /// When every destination of one network the agent asks stopped
    /// answering while another answered (the open `part-unreachable`
    /// interval, `hopsense_core::partial`); `None` otherwise.
    pub part_unreachable_since: Option<f64>,
    /// When this network was confirmed to be answering for the internet
    /// without being it (a sign-in page, `crate::captive`); `None`
    /// otherwise. Outranks the leg states and failing lookups.
    pub captive_since: Option<f64>,
    /// The device's UTC offset, so a clock time reads in its own zone.
    pub tz_offset_s: i32,
    pub speed: Speed,
    /// The last hour of minute rows, the highest round trip (a minute's
    /// internet median) per three-minute bucket.
    pub hour: Vec<crate::tray::verdict::Bucket>,
    /// Drops and outages that fell in that hour, and when the first of the
    /// kind the caption words began: the first outage when there is one,
    /// else the first drop; `None` when that one began before the hour.
    pub hour_drops: usize,
    pub hour_outages: usize,
    pub hour_first_event: Option<f64>,
    /// The latency pillar as the index scored it, from the scored lag
    /// (loss-costed, all-lost anchored). The tray blames a hop only when
    /// this is what made the index low (2026-09-23).
    pub responsiveness: Option<f64>,
    /// The Lag that pillar was scored from, taken apart
    /// (`score::lag_parts`, from `live.json`'s `scored_from`): what says
    /// whether the near leg's own loss is most of it.
    pub scored_lag_parts: Option<hopsense_core::score::LagParts>,
    /// The reliability pillar as the index scored it, so the verdict can
    /// name the pillar that pulled a low index down when delay did not.
    pub reliability: Option<f64>,
    /// The Wi-Fi band the machine is on (`2.4 GHz`, `5 GHz`, `6 GHz`), or
    /// none off Wi-Fi: the band Speed's counted checks ran on, since a band
    /// change leaves the earlier ones out.
    pub wifi_band: Option<String>,
    /// A content check is running: the menu and tooltip say so
    /// (2026-09-23).
    pub checking: bool,
    /// `clear`, `busy`, `congested`, or none.
    pub pressure: Option<String>,
    /// This computer's own traffic beside the line (`crate::own_traffic`),
    /// while there is a reading: none while a speed check runs, and none
    /// until a whole window has been counted after a seam.
    pub own: Option<crate::own_traffic::Reading>,
    pub enrolled: bool,
    /// The last successful upload, if there has ever been one: the icon
    /// stays grey until the first enrolled upload lands.
    pub last_upload_ts: Option<i64>,
    pub tenant: Option<String>,
    /// What this device is enrolled with, in the service's words
    /// (`daemon::META_BADGE`); none before a sink has said.
    pub badge: Option<String>,
    /// Where the sink says this machine is connected, while it is on the
    /// network the words are about (2026-10-08).
    pub network_words: Option<String>,
    pub dashboard_url: Option<String>,
    pub device_id: Option<String>,
    pub sink: Option<String>,
    /// Where this agent asks for its updates (`Daemon::update_origin`):
    /// the sink it is enrolled with, or with no account the brand's update
    /// origin; none for a brand without one.
    pub update_origin: Option<String>,
    pub update: Option<UpdateNotice>,
    pub paused: bool,
    pub too_old: bool,
    pub revoked: bool,
    /// The sink removed this computer and it left (`410 device_removed`,
    /// 2026-10-09): what the tooltip and the menu say in place of "not
    /// enrolled", until it is enrolled again.
    pub removed: Option<hopsense_core::leave::Removal>,
    /// "sink unreachable since … (N failed uploads)" once past the threshold.
    pub unreachable: Option<String>,
    /// A leave is under way: the sink is being told.
    pub leaving: bool,
    /// The machine refuses the probe to its router: the system's own words
    /// for the last refused send (design/blocked-and-no-network.md). While
    /// set, nothing about the connection can be judged, so the index is
    /// withheld and the tray asks for the permission instead.
    pub router_blocked: Option<String>,
    /// The machine refuses every probe to the internet while the router
    /// answers: the system's own words for a refused send. The internet
    /// leg has no sample, so the index is withheld and the tray and the
    /// panel say the internet is not measured (verdict.json 1.21.0).
    pub internet_blocked: Option<String>,
    /// The router probe is refused (router leg unknown, not counted as lost)
    /// while probes to the internet are sent and all lost for at least
    /// `leg::OUTAGE_AFTER_S` (DIAGS-6, 2026-12-05). Says `wan_outage_unknown`
    /// ("No internet", no party, no "since") without opening an event,
    /// changing minute state, charging Reliability, or raising an alert.
    pub internet_silent_unjudged: bool,
    /// "Updated to 0.1.22" for a day after this machine updated itself.
    pub updated: Option<String>,
}

#[derive(Default)]
pub struct Shared {
    pub control: Mutex<Control>,
    pub snapshot: Mutex<Snapshot>,
    /// How a leave the tray asked for went, for the tray to say once.
    pub leave_notice: Mutex<Option<hopsense_core::leave::Outcome>>,
    /// Rung when the tray icon is to come or go (`Snapshot::tray_hidden`
    /// moved, or the loop's first publication) and when the loop ends: a
    /// Linux tray out of the bar sleeps on it instead of waking every
    /// second (`Shared::wait_tray`). A count, so a ring between two waits
    /// is never missed.
    tray_bell: (Mutex<u64>, Condvar),
}

#[cfg_attr(
    not(any(
        windows,
        target_os = "macos",
        all(target_os = "linux", feature = "tray-linux")
    )),
    allow(dead_code)
)]
impl Shared {
    pub fn new() -> Arc<Shared> {
        Arc::new(Shared::default())
    }
    pub fn control(&self) -> Control {
        self.control.lock().map(|c| c.clone()).unwrap_or_default()
    }
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().map(|s| s.clone()).unwrap_or_default()
    }
    pub fn publish(&self, s: Snapshot) {
        let moved = match self.snapshot.lock() {
            Ok(mut g) => {
                let moved = g.t == 0.0 || g.tray_hidden != s.tray_hidden;
                *g = s;
                moved
            }
            Err(_) => false,
        };
        if moved {
            self.ring_tray();
        }
    }

    /// Whether the Linux tray icon is to be in the bar: the loop's word
    /// once it has published, `!hidden_at_start` (the store's, read by the
    /// tray as it starts) before.
    #[cfg_attr(
        not(all(target_os = "linux", feature = "tray-linux")),
        allow(dead_code)
    )]
    pub fn tray_wanted(&self, hidden_at_start: bool) -> bool {
        match self.snapshot.lock() {
            Ok(s) if s.t != 0.0 => !s.tray_hidden,
            _ => !hidden_at_start,
        }
    }

    /// Wake a tray waiting in [`Shared::wait_tray`].
    pub fn ring_tray(&self) {
        let (count, bell) = &self.tray_bell;
        if let Ok(mut n) = count.lock() {
            *n = n.wrapping_add(1);
        }
        bell.notify_all();
    }

    /// How many times the tray's bell has rung, to wait from.
    #[cfg_attr(
        not(all(target_os = "linux", feature = "tray-linux")),
        allow(dead_code)
    )]
    pub fn tray_rings(&self) -> u64 {
        self.tray_bell.0.lock().map(|n| *n).unwrap_or(0)
    }

    /// Sleep until the bell rings after `seen` or `at_most` passes; the
    /// count to wait from next.
    #[cfg_attr(
        not(all(target_os = "linux", feature = "tray-linux")),
        allow(dead_code)
    )]
    pub fn wait_tray(&self, seen: u64, at_most: Duration) -> u64 {
        let (count, bell) = &self.tray_bell;
        let Ok(n) = count.lock() else {
            return seen;
        };
        match bell.wait_timeout_while(n, at_most, |n| *n == seen) {
            Ok((n, _)) => *n,
            Err(e) => *e.into_inner().0,
        }
    }
    pub fn pause_for(&self, now: f64, seconds: f64) {
        if let Ok(mut c) = self.control.lock() {
            c.paused_until = Some(now + seconds);
        }
    }
    pub fn resume(&self) {
        if let Ok(mut c) = self.control.lock() {
            c.paused_until = None;
        }
    }
    pub fn quit(&self) {
        if let Ok(mut c) = self.control.lock() {
            c.quit = true;
        }
    }

    /// Tell the loop that this device was enrolled from outside it.
    ///
    /// Without this the loop keeps the identity it read at startup, and a
    /// subscriber who enrols from the tray measures into a local history
    /// that is never uploaded until they quit and start the agent again —
    /// which on macOS means finding it in Applications, and nobody would.
    ///
    /// Called from the enrolment dialog, which macOS alone has today
    /// (`tray::ENROL_DIALOG`); the flag itself is read by the loop on
    /// every platform.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn request_identity_reload(&self) {
        if let Ok(mut c) = self.control.lock() {
            c.reload_identity = true;
        }
    }

    /// Read and clear the flag. The loop calls this; a second caller
    /// would swallow the request.
    pub fn take_identity_reload(&self) -> bool {
        match self.control.lock() {
            Ok(mut c) => std::mem::take(&mut c.reload_identity),
            Err(_) => false,
        }
    }

    /// Ask the loop to leave the service, after the tray's confirmation.
    // Only the trays with a dialog of their own ask here; the Linux tray
    // sends the person to the panel, which asks with a request file.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub fn request_leave(&self) {
        if let Ok(mut c) = self.control.lock() {
            c.leave = true;
        }
        self.set_leaving(true);
    }

    /// Ask the loop to install the offered update now, for a person who
    /// chose Update in the menu, or, with nothing newer known ("Check for
    /// updates"), to ask the sink first. The loop is the one place installs
    /// start from, so a click can no longer collide with the schedule's own
    /// run.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn request_update(&self) {
        if let Ok(mut c) = self.control.lock() {
            c.update = true;
        }
    }

    /// Read and clear the menu's update request. The loop calls this.
    pub fn take_update_request(&self) -> bool {
        match self.control.lock() {
            Ok(mut c) => std::mem::take(&mut c.update),
            Err(_) => false,
        }
    }

    /// Read and clear the tray's leave request. The loop calls this.
    pub fn take_leave_request(&self) -> bool {
        match self.control.lock() {
            Ok(mut c) => std::mem::take(&mut c.leave),
            Err(_) => false,
        }
    }

    /// Mark a leave as under way (or done) in the published snapshot at
    /// once, so the item greys on the click rather than a tick later.
    pub fn set_leaving(&self, leaving: bool) {
        if let Ok(mut s) = self.snapshot.lock() {
            s.leaving = leaving;
        }
    }

    pub fn set_leave_notice(&self, outcome: hopsense_core::leave::Outcome) {
        if let Ok(mut n) = self.leave_notice.lock() {
            *n = Some(outcome);
        }
    }

    /// The tray's leave outcome, once.
    // Only the trays with a dialog of their own ask here; the Linux tray
    // sends the person to the panel, which asks with a request file.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub fn take_leave_notice(&self) -> Option<hopsense_core::leave::Outcome> {
        self.leave_notice.lock().ok().and_then(|mut n| n.take())
    }

    /// Put an enrolment into the published snapshot at once, so the menu
    /// redraws on the click rather than on the loop's next publication.
    /// Everything measured is left exactly as the loop published it.
    ///
    /// The dialog's other half, and macOS-only for the same reason.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn mark_enrolled(
        &self,
        device_id: &str,
        sink: &str,
        tenant: &str,
        dashboard_url: Option<&str>,
    ) {
        if let Ok(mut s) = self.snapshot.lock() {
            s.enrolled = true;
            s.removed = None;
            s.device_id = Some(device_id.to_string());
            s.sink = Some(sink.to_string());
            s.tenant = Some(tenant.to_string());
            if let Some(url) = dashboard_url {
                s.dashboard_url = Some(url.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The menu's Update is one request, taken once by the loop: a second
    /// reader (or the next tick) finds nothing, so one click starts one
    /// install (design/updates.md).
    /// The tray's bell rings when the icon is to come or go and on the
    /// loop's first publication, never on a publication that changes
    /// neither, so a hidden tray sleeps through the loop's every two
    /// seconds.
    #[test]
    fn the_tray_bell_rings_only_when_the_icon_moves() {
        let shared = Shared::new();
        let at = |t: f64, hidden: bool| Snapshot {
            t,
            tray_hidden: hidden,
            ..Default::default()
        };
        let start = shared.tray_rings();
        shared.publish(at(1.0, false));
        let first = shared.tray_rings();
        assert_eq!(first, start + 1, "the first publication");
        shared.publish(at(3.0, false));
        assert_eq!(shared.tray_rings(), first, "nothing moved");
        assert_eq!(
            shared.wait_tray(first, Duration::from_millis(20)),
            first,
            "a wait with no ring times out"
        );
        let bell = shared.clone();
        let waiter = std::thread::spawn(move || bell.wait_tray(first, Duration::from_secs(30)));
        std::thread::sleep(Duration::from_millis(20));
        let asked = std::time::Instant::now();
        shared.publish(at(5.0, true));
        assert_eq!(waiter.join().unwrap(), first + 1);
        assert!(
            asked.elapsed() < Duration::from_secs(5),
            "woken, not timed out"
        );
        // A ring before the wait is not missed.
        shared.ring_tray();
        assert_eq!(
            shared.wait_tray(first + 1, Duration::from_secs(30)),
            first + 2
        );
    }

    #[test]
    fn an_update_request_is_taken_once() {
        let shared = Shared::new();
        assert!(!shared.take_update_request());
        shared.request_update();
        shared.request_update();
        assert!(shared.take_update_request());
        assert!(!shared.take_update_request());
    }
}
