//! What the kernel knows about one TCP connection: its smoothed round trip,
//! the segments it sent again, its sending segment size, on kernels from
//! 4.19 the bytes it sent and sent again, and on the receiving side the
//! data segments that arrived (4.6) and those that arrived out of order
//! (5.4). Read on Linux only (`TCP_INFO`); every other platform answers
//! `None`.
//!
//! A kernel answers as much of `struct tcp_info` as it knows and says how
//! much in the length it returns, so a field past that length is one the
//! kernel does not have: it is `None`, never the zero the buffer held.

use std::net::TcpStream;

/// One connection's counters at the moment of reading.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TcpStats {
    /// The kernel's smoothed round-trip time, in milliseconds.
    pub rtt_ms: f64,
    /// Segments sent again over the connection's life.
    pub total_retrans: u32,
    /// The sending maximum segment size, in bytes.
    pub snd_mss: u32,
    /// Bytes sent over the connection's life, retransmissions included;
    /// `None` from a kernel whose answer stops short of the field (< 4.19).
    pub bytes_sent: Option<u64>,
    /// Bytes sent again over the connection's life; `None` as `bytes_sent`.
    pub bytes_retrans: Option<u64>,
    /// Segments carrying data received over the connection's life
    /// (`tcpi_data_segs_in`); `None` from a kernel before 4.6.
    pub data_segs_in: Option<u32>,
    /// Segments received out of order over the connection's life, each
    /// queued until the gap before it filled (`tcpi_rcv_ooopack`); `None`
    /// from a kernel before 5.4.
    pub rcv_ooopack: Option<u32>,
}

/// The kernel's counters for `sock`, or `None` off Linux or when the read
/// fails.
#[cfg(target_os = "linux")]
pub fn tcp_stats(sock: &TcpStream) -> Option<TcpStats> {
    use std::os::fd::AsRawFd;

    // SAFETY: tcp_info is plain integers, for which all-zero is valid.
    let mut info: libc::tcp_info = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::tcp_info>() as libc::socklen_t;
    // SAFETY: the descriptor is borrowed from a live stream for the call, and
    // the kernel writes at most `len` bytes into `info`, which is that size.
    let rc = unsafe {
        libc::getsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_INFO,
            &mut info as *mut libc::tcp_info as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    stats_of(&info, len as usize)
}

/// The counters in `info`, of which the kernel filled the first `len`
/// bytes: `None` when that stops short of the fields every answer must
/// have, and each field a newer kernel added `None` when it stops short of
/// that field.
#[cfg(target_os = "linux")]
fn stats_of(info: &libc::tcp_info, len: usize) -> Option<TcpStats> {
    // A kernel that filled less than the fields read here answered nothing.
    let needed = std::mem::offset_of!(libc::tcp_info, tcpi_total_retrans) + 4;
    if len < needed {
        return None;
    }
    // Fields a newer kernel added count only when its answer reaches them.
    let covers = |offset: usize, size: usize| len >= offset + size;
    macro_rules! newer {
        ($field:ident) => {
            covers(
                std::mem::offset_of!(libc::tcp_info, $field),
                std::mem::size_of_val(&info.$field),
            )
            .then_some(info.$field)
        };
    }
    Some(TcpStats {
        rtt_ms: f64::from(info.tcpi_rtt) / 1000.0,
        total_retrans: info.tcpi_total_retrans,
        snd_mss: info.tcpi_snd_mss,
        bytes_sent: newer!(tcpi_bytes_sent),
        bytes_retrans: newer!(tcpi_bytes_retrans),
        data_segs_in: newer!(tcpi_data_segs_in),
        rcv_ooopack: newer!(tcpi_rcv_ooopack),
    })
}

/// The kernel's counters for `sock`, or `None` off Linux or when the read
/// fails.
#[cfg(not(target_os = "linux"))]
pub fn tcp_stats(_sock: &TcpStream) -> Option<TcpStats> {
    None
}

/// The bytes written to `sock` that its peer has not yet acknowledged,
/// sent or not (Linux `SIOCOUTQ`): what was written less this has reached
/// the other end. `None` off Linux or when the read fails.
#[cfg(target_os = "linux")]
pub fn unacked(sock: &TcpStream) -> Option<u64> {
    use std::os::fd::AsRawFd;

    let mut queued: libc::c_int = 0;
    // SAFETY: the descriptor is borrowed from a live stream for the call,
    // and SIOCOUTQ (TIOCOUTQ) writes one int into `queued`.
    let rc = unsafe { libc::ioctl(sock.as_raw_fd(), libc::TIOCOUTQ, &mut queued) };
    (rc == 0).then(|| u64::try_from(queued).ok()).flatten()
}

/// The bytes written to `sock` that its peer has not yet acknowledged, or
/// `None` off Linux or when the read fails.
#[cfg(not(target_os = "linux"))]
pub fn unacked(_sock: &TcpStream) -> Option<u64> {
    None
}

/// The most `sock` holds for its reader, received or on its way (its
/// receive buffer, `SO_RCVBUF`): a sender cannot have more in flight than
/// the window it was offered, which the buffer bounds. `None` off Unix or
/// when the read fails.
#[cfg(unix)]
pub fn receive_buffer(sock: &TcpStream) -> Option<u64> {
    use std::os::fd::AsRawFd;

    let mut size: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: the descriptor is borrowed from a live stream for the call,
    // and the kernel writes at most `len` bytes, one int, into `size`.
    let rc = unsafe {
        libc::getsockopt(
            sock.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            &mut size as *mut libc::c_int as *mut libc::c_void,
            &mut len,
        )
    };
    (rc == 0).then(|| u64::try_from(size).ok()).flatten()
}

/// The most `sock` holds for its reader, or `None` off Unix.
#[cfg(not(unix))]
pub fn receive_buffer(_sock: &TcpStream) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn tcp_stats_reads_a_live_loopback_connection() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        // A listener in the test only, never in the agent.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let reader = std::thread::spawn(move || {
            let (mut server, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            server.read_to_end(&mut got).unwrap();
            got.len()
        });
        let mut client = TcpStream::connect(addr).unwrap();
        let data = vec![0x5a_u8; 1 << 20];
        client.write_all(&data).unwrap();
        client.flush().unwrap();
        // write_all returns once the bytes are queued, not sent: read the
        // counters only after the server has the whole megabyte.
        client.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(reader.join().unwrap(), data.len());

        let stats = tcp_stats(&client).expect("TCP_INFO on a live socket");
        assert!(stats.rtt_ms >= 0.0, "rtt {}", stats.rtt_ms);
        assert!(stats.snd_mss > 0, "mss {}", stats.snd_mss);
        // Every kernel this runs on is 4.19 or newer, so both are answered.
        let sent = stats.bytes_sent.expect("tcpi_bytes_sent from kernel 4.19");
        assert!(sent >= 1_000_000, "bytes sent {sent}");
        assert!(stats.bytes_retrans.is_some(), "tcpi_bytes_retrans");
        // And 5.4 or newer: the receiving counters are answered, and on
        // loopback nothing arrives out of order.
        assert!(stats.data_segs_in.is_some(), "tcpi_data_segs_in from 4.6");
        assert_eq!(stats.rcv_ooopack, Some(0), "tcpi_rcv_ooopack from 5.4");
        // Everything reached the server, so nothing stays unacknowledged.
        // The server's last ACK can still be on its way when its read
        // returns (a loaded machine: CI's runners, or this one under
        // other builds), so wait for it, up to two seconds.
        let waited = std::time::Instant::now();
        while unacked(&client) != Some(0) && waited.elapsed() < std::time::Duration::from_secs(2) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(unacked(&client), Some(0));
        assert!(receive_buffer(&client).is_some_and(|b| b > 0));
    }

    /// A buffer as the kernel fills it: every field set to a value of its
    /// own, so a field read from past the kernel's length would show.
    #[cfg(target_os = "linux")]
    fn filled() -> libc::tcp_info {
        // SAFETY: tcp_info is plain integers, for which all-zero is valid.
        let mut info: libc::tcp_info = unsafe { std::mem::zeroed() };
        info.tcpi_rtt = 4_800;
        info.tcpi_total_retrans = 7;
        info.tcpi_snd_mss = 1448;
        info.tcpi_bytes_sent = 10_000_000;
        info.tcpi_bytes_retrans = 14_000;
        info.tcpi_data_segs_in = 6_906;
        info.tcpi_rcv_ooopack = 29;
        info
    }

    /// The kernel ABI the parser reads (`include/uapi/linux/tcp.h`): the
    /// offsets each field has had since it was added, so a libc that moved
    /// one fails here rather than reading the wrong counter.
    #[cfg(target_os = "linux")]
    #[test]
    fn tcp_info_offsets_are_the_kernels() {
        use std::mem::offset_of;
        assert_eq!(offset_of!(libc::tcp_info, tcpi_total_retrans), 100);
        assert_eq!(offset_of!(libc::tcp_info, tcpi_data_segs_in), 152);
        assert_eq!(offset_of!(libc::tcp_info, tcpi_bytes_sent), 200);
        assert_eq!(offset_of!(libc::tcp_info, tcpi_bytes_retrans), 208);
        assert_eq!(offset_of!(libc::tcp_info, tcpi_reord_seen), 220);
        assert_eq!(offset_of!(libc::tcp_info, tcpi_rcv_ooopack), 224);
    }

    /// Each kernel's answer, by the length it returns: a field past it is
    /// absent, never the buffer's value and never zero.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_shorter_answer_from_an_older_kernel_leaves_newer_fields_absent() {
        let info = filled();
        let full = std::mem::size_of::<libc::tcp_info>();
        let s = stats_of(&info, full).unwrap();
        assert_eq!(s.rtt_ms, 4.8);
        assert_eq!((s.total_retrans, s.snd_mss), (7, 1448));
        assert_eq!(
            (s.bytes_sent, s.bytes_retrans),
            (Some(10_000_000), Some(14_000))
        );
        assert_eq!((s.data_segs_in, s.rcv_ooopack), (Some(6_906), Some(29)));

        // 5.3: the answer ends with tcpi_reord_seen, before tcpi_rcv_ooopack.
        let s = stats_of(&info, 224).unwrap();
        assert_eq!(s.rcv_ooopack, None);
        assert_eq!(s.data_segs_in, Some(6_906));
        assert_eq!(s.bytes_retrans, Some(14_000));

        // 4.10 to 4.17: ends with tcpi_sndbuf_limited, before tcpi_delivered
        // (4.18) and tcpi_bytes_sent (4.19).
        let s = stats_of(&info, 192).unwrap();
        assert_eq!(
            (s.bytes_sent, s.bytes_retrans, s.rcv_ooopack),
            (None, None, None)
        );
        assert_eq!(s.data_segs_in, Some(6_906));

        // 4.2: ends with tcpi_segs_in, before tcpi_data_segs_in.
        let s = stats_of(&info, 144).unwrap();
        assert_eq!((s.data_segs_in, s.rcv_ooopack), (None, None));
        assert_eq!(s.total_retrans, 7);

        // One byte short of a field is short of it.
        assert_eq!(stats_of(&info, 227).unwrap().rcv_ooopack, None);
        assert_eq!(stats_of(&info, 228).unwrap().rcv_ooopack, Some(29));

        // Short of tcpi_total_retrans: nothing at all.
        assert_eq!(stats_of(&info, 103), None);
        assert_eq!(stats_of(&info, 0), None);
    }

    /// Bytes written that the other end never reads stay unacknowledged
    /// only as far as its window allows; what the queue says is never more
    /// than was written.
    #[cfg(target_os = "linux")]
    #[test]
    fn unacked_is_at_most_what_was_written() {
        use std::io::Write;
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_server, _) = listener.accept().unwrap();
        client.set_nonblocking(true).unwrap();
        let piece = vec![0u8; 64 * 1024];
        let mut written = 0u64;
        // Until the server's window and the client's buffer are both full.
        while let Ok(n) = (&client).write(&piece) {
            written += n as u64;
        }
        let queued = unacked(&client).expect("SIOCOUTQ on a live socket");
        assert!(queued > 0 && queued <= written, "{queued} of {written}");
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn tcp_stats_is_none_off_linux() {
        use std::io::Write;
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.write_all(b"x").unwrap();
        assert!(tcp_stats(&client).is_none());
    }
}
