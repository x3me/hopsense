//! ICMP echo on Windows through `IcmpSendEcho2` (iphlpapi), the helper
//! handle that needs no privilege and no raw socket, and no listening socket
//! either: replies are solicited, so the firewall never prompts.
//!
//! Written against the documented signatures in `windows` 0.61:
//! <https://learn.microsoft.com/windows/win32/api/icmpapi/nf-icmpapi-icmpsendecho2>.
//! Not compiled on the Linux development machine except through the
//! windows-gnu cross build, which lints it and links its tests; built, run
//! and tested on a real Windows by CI's windows-msvc job, whose loopback
//! test drives this loop. Its bookkeeping is `echo_ring`, tested on every
//! platform.
//!
//! Design: a ring of requests in flight, each with its own event and reply
//! buffer, so the cadence stays absolute while a slow reply is still
//! outstanding (a synchronous `IcmpSendEcho` would stall the schedule by its
//! timeout on every loss). Round trips are timed with our own monotonic clock
//! from send to completion, which is finer than the API's millisecond field.
//! A slot is the system's until it completes the request, as in the paired
//! probe's Windows loop (`pair`): with none free a tick is skipped, and a
//! slot the system never gives back is retired with a new event and buffer,
//! so the system never writes into memory handed to another request.

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::NetworkManagement::IpHelper::{
    ICMP_ECHO_REPLY, IcmpCloseHandle, IcmpCreateFile, IcmpParseReplies, IcmpSendEcho2,
};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::PCWSTR;

use super::echo_ring::{Outcome, REPLY_WORDS, Ring, SLOTS, helper_timeout_ms};
use super::{ProbeControl, pending_grace_s, wall_now};

const PAYLOAD_LEN: usize = 32;
const IP_SUCCESS: u32 = 0;

/// One request's event and reply buffer.
struct Slot {
    event: HANDLE,
    buf: Vec<u64>,
}

pub fn run(target: IpAddr, control: &ProbeControl) -> io::Result<()> {
    let IpAddr::V4(v4) = target else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "IPv6 ICMP is not implemented yet",
        ));
    };
    // SAFETY: a plain API call; the handle is closed below.
    let handle = unsafe { IcmpCreateFile() }.map_err(|e| io::Error::other(e.to_string()))?;
    let mut slots: Vec<Slot> = Vec::with_capacity(SLOTS);
    let mut ring = Ring::new();
    for _ in 0..SLOTS {
        // SAFETY: a manual-reset event with default security; `close`
        // closes it.
        match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
            Ok(event) => slots.push(Slot {
                event,
                buf: vec![0; REPLY_WORDS],
            }),
            Err(e) => {
                close(slots, &ring);
                // SAFETY: opened above, closed once.
                unsafe {
                    let _ = IcmpCloseHandle(handle);
                }
                return Err(io::Error::other(e.to_string()));
            }
        }
    }

    drive(handle, v4, &mut slots, &mut ring, control);

    close(slots, &ring);
    // SAFETY: opened above, closed once.
    unsafe {
        let _ = IcmpCloseHandle(handle);
    }
    Ok(())
}

/// Close the events. A request still held keeps its buffer: the system may
/// yet write its answer there, so that buffer is leaked rather than freed
/// (256 bytes a request, at a stop).
fn close(slots: Vec<Slot>, ring: &Ring) {
    let held = ring.held();
    for (i, slot) in slots.into_iter().enumerate() {
        // SAFETY: created in `run` or `retire` and closed once, here. The
        // system holds its own reference to an event it will still signal.
        unsafe {
            let _ = CloseHandle(slot.event);
        }
        if held.contains(&i) {
            std::mem::forget(slot.buf);
        }
    }
}

fn drive(
    handle: HANDLE,
    target: Ipv4Addr,
    slots: &mut [Slot],
    ring: &mut Ring,
    control: &ProbeControl,
) {
    let payload: Vec<u8> = (0..PAYLOAD_LEN).map(|i| (i & 0xff) as u8).collect();
    let mut next_send = Instant::now();
    let mut last_pass = crate::awake::awake_now();
    while !control.stopped() {
        let interval = control.interval();
        let grace = pending_grace_s(interval);
        let awake = crate::awake::awake_now();
        if super::thread_stalled(last_pass, awake, interval) {
            // This thread did not run (see `thread_stalled`): what was in
            // flight across it is neither answered nor lost, so it writes
            // nothing. Its requests keep their slots until the system
            // completes them.
            let n = ring.forget();
            if n > 0 {
                log::debug!("icmp to {target}: {n} echo(es) outstanding across a stall, forgotten");
            }
            next_send = Instant::now();
        }
        last_pass = awake;
        if Instant::now() >= next_send {
            send(handle, target, &payload, slots, ring, control, grace);
            let step = Duration::from_secs_f64(interval);
            next_send += step;
            if next_send < Instant::now() {
                next_send = Instant::now() + step;
            }
        }

        // Wait on every request in flight at once, until an answer, the
        // next send or the oldest open request's grace (`reply_wait`): an
        // answer is timed when it arrives, not when a loop gets to it.
        let held = ring.held();
        let to_send = next_send.saturating_duration_since(Instant::now());
        let wait = super::reply_wait(Instant::now(), next_send, ring.next_expiry(grace));
        if held.is_empty() {
            // Nothing in flight: one sleep to the next send, which a stop
            // ends at once. Capped at 100 ms it woke this thread ten times
            // a second between echoes (2026-10-08).
            control.sleep(to_send);
        } else {
            let events: Vec<HANDLE> = held.iter().map(|&i| slots[i].event).collect();
            // SAFETY: every handle is a live event owned by a slot.
            let w = unsafe { WaitForMultipleObjects(&events, false, wait.as_millis() as u32) };
            let k = w.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if w == WAIT_TIMEOUT {
            } else if k < held.len() {
                complete(held[k], slots, ring, control, Instant::now());
            } else {
                // WAIT_FAILED, which live events never give: do not spin.
                control.sleep(wait);
            }
        }

        // The reference's grace rule: an open request older than the grace
        // is lost, stamped at its send. Its slot stays the system's.
        let now = Instant::now();
        for wall in ring.expire(now, grace) {
            control.add(wall, None);
        }
        // A request still held a second past the grace is let go, or every
        // lost echo the system never completes would keep its slot until
        // none were left. One the system did complete meanwhile is read.
        for i in ring.overdue(now, grace) {
            // SAFETY: a live event owned by the slot; a zero wait only looks.
            if unsafe { WaitForSingleObject(slots[i].event, 0) } == WAIT_OBJECT_0 {
                complete(i, slots, ring, control, Instant::now());
            } else if retire(&mut slots[i]) {
                log::debug!("icmp to {target}: a request the system never completed was let go");
                if let Some(wall) = ring.retired(i) {
                    control.add(wall, None);
                }
            }
        }
    }
    for wall in ring.stop() {
        control.add(wall, None);
    }
}

/// One tick: an echo in a free slot, awaited for `grace` less a quarter
/// second ([`helper_timeout_ms`]), or none when the system still holds every
/// slot. A skipped tick is not sent, so it is neither answered nor
/// lost, and no request in flight is taken to make room.
fn send(
    handle: HANDLE,
    target: Ipv4Addr,
    payload: &[u8],
    slots: &mut [Slot],
    ring: &mut Ring,
    control: &ProbeControl,
    grace: f64,
) {
    let wall = wall_now();
    let Some(i) = ring.free() else {
        log::debug!("icmp to {target}: every request slot is still in flight; tick skipped");
        return;
    };
    // The system waits for the answer as long as every other backend does,
    // from the interval in force at this send: an echo answered after a
    // second is a round trip, not a loss.
    match request(
        handle,
        &mut slots[i],
        target,
        payload,
        helper_timeout_ms(grace),
    ) {
        Ok(at) => {
            control.transmitted();
            ring.sent(i, at, wall);
        }
        Err(reason) => {
            // The request was refused before it reached the wire, so
            // nothing was asked and nothing can be called lost. A reply
            // that never comes back arrives as a completed request with a
            // failure status instead, and that one is a loss.
            if control.refused(wall, &reason) {
                log::warn!(
                    "icmp to {target}: the send was refused ({reason}); this machine is not \
                     putting probes on the wire, so the leg reads unknown — it is not packet \
                     loss and not the router"
                );
            } else {
                log::debug!("icmp send to {target}: {reason}");
            }
        }
    }
}

/// Put one echo on the wire: `Ok` with the moment it left, or the system's
/// refusal when nothing was sent.
fn request(
    icmp: HANDLE,
    slot: &mut Slot,
    dst: Ipv4Addr,
    payload: &[u8],
    timeout_ms: u32,
) -> Result<Instant, String> {
    // SAFETY: a live event, not in use by any request.
    unsafe {
        let _ = ResetEvent(slot.event);
    }
    let at = Instant::now();
    // SAFETY: the payload outlives the call, and the reply buffer belongs to
    // the slot, which stays held until the event fires, or is given a new
    // buffer while this one is leaked (`retire`, `close`), so the system
    // never writes to memory that was given back. Completion signals
    // `slot.event`.
    let rc = unsafe {
        IcmpSendEcho2(
            icmp,
            Some(slot.event),
            None,
            None,
            u32::from_ne_bytes(dst.octets()),
            payload.as_ptr() as *const _,
            payload.len() as u16,
            None,
            slot.buf.as_mut_ptr() as *mut _,
            (slot.buf.len() * 8) as u32,
            timeout_ms,
        )
    };
    let last = unsafe { GetLastError() };
    if rc == 0 && last == ERROR_IO_PENDING {
        return Ok(at);
    }
    if rc > 0 {
        // Answered before the call returned (a loopback reply): signal the
        // event so the answer is read like any other.
        unsafe {
            let _ = SetEvent(slot.event);
        }
        return Ok(at);
    }
    Err(format!("IcmpSendEcho2 failed (error {})", last.0))
}

/// Free a slot whose request the system still holds. Should the system
/// complete it after all, it would write into this buffer and signal this
/// event, so the slot gets new ones: the old buffer is leaked and the old
/// event's handle closed (the system keeps its own reference to an event it
/// will signal). Without a new event the slot stays held, and `false`.
fn retire(slot: &mut Slot) -> bool {
    // SAFETY: a manual-reset event with default security, owned by the slot
    // from here on and closed by `close`.
    let Ok(fresh) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
        return false;
    };
    let old = std::mem::replace(&mut slot.event, fresh);
    // SAFETY: our handle to the old event, closed once.
    unsafe {
        let _ = CloseHandle(old);
    }
    std::mem::forget(std::mem::replace(&mut slot.buf, vec![0; REPLY_WORDS]));
    true
}

/// Slot `i`'s event fired: read the answer, free the slot and write the
/// sample, if the request's was still open.
fn complete(i: usize, slots: &mut [Slot], ring: &mut Ring, control: &ProbeControl, at: Instant) {
    let slot = &mut slots[i];
    // SAFETY: the request completed, so the buffer is ours again.
    let n =
        unsafe { IcmpParseReplies(slot.buf.as_mut_ptr() as *mut _, (slot.buf.len() * 8) as u32) };
    let outcome = if n == 0 {
        // Timed out, or failed without an answer attached.
        Outcome::NoEcho
    } else {
        // SAFETY: at least one reply, at the start of an 8-byte-aligned
        // buffer large enough for it.
        let reply = unsafe { &*(slot.buf.as_ptr() as *const ICMP_ECHO_REPLY) };
        if reply.Status == IP_SUCCESS {
            Outcome::Echo {
                system_ms: reply.RoundTripTime as f64,
            }
        } else {
            // An ICMP error about our echo.
            Outcome::NoEcho
        }
    };
    if let Some((wall, rtt)) = ring.completed(i, at, wall_now(), outcome) {
        control.add(wall, rtt);
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use crate::series::Series;

    /// The real loop against loopback: started at a benched cadence and
    /// sped up at once, as the bench does when it seats an instrument.
    /// Every echo is answered and timed, none is lost, nothing is refused,
    /// and the loop stops when asked. This is `IcmpSendEcho2` itself, and
    /// CI's windows-msvc job is where it runs.
    #[test]
    fn echoes_to_loopback_are_answered_timed_and_the_loop_stops() {
        let series = Arc::new(Mutex::new(Series::new(60.0)));
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let mut probe = super::super::spawn_icmp(
            "loopback",
            lo,
            None,
            series.clone(),
            2.0,
            Arc::new(AtomicBool::new(false)),
        )
        .expect("the ICMP helper opens without privilege");
        probe.set_interval(0.2);
        let deadline = Instant::now() + Duration::from_secs(10);
        while series.lock().unwrap().len() < 15 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(probe.blocked().is_none(), "{:?}", probe.blocked());
        let stopping = Instant::now();
        probe.stop();
        assert!(
            stopping.elapsed() < Duration::from_secs(2),
            "stopped in {:?}",
            stopping.elapsed()
        );
        let samples = series.lock().unwrap().all();
        assert!(samples.len() >= 15, "{} echoes in 10 s", samples.len());
        // The last may have been in flight at the stop, and is then a loss.
        let answered: Vec<f64> = samples[..samples.len() - 1]
            .iter()
            .map(|s| s.rtt.expect("loopback answers every echo"))
            .collect();
        assert!(
            answered.iter().all(|&r| (0.0..100.0).contains(&r)),
            "{answered:?}"
        );
    }
}
