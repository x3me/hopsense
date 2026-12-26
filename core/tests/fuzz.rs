//! Parsers over arbitrary bytes: they never panic, never produce a negative
//! round trip, and never answer a sequence number they were not asked about.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use hopsense_core::probe::{Pending, ProbeControl};
use hopsense_core::series::Series;
use proptest::prelude::*;

fn control() -> ProbeControl {
    ProbeControl::new(
        Arc::new(Mutex::new(Series::default())),
        0.5,
        Arc::new(AtomicBool::new(false)),
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// The `dns-common` answer parser over arbitrary datagrams: never a
    /// panic, never a read past the buffer, and an answer only when the
    /// id is the one asked and the header says it is a response with a
    /// record in it.
    #[test]
    fn dns_common_answer_parser_survives_anything(
        bytes in prop::collection::vec(any::<u8>(), 0..600),
        id in any::<u16>(),
        at in 0usize..600,
    ) {
        use hopsense_core::probe::dns_common::{Answer, Fault, parse_answer, read_name};
        let _ = read_name(&bytes, at);
        match parse_answer(&bytes, id, "www.example") {
            Ok(Answer { records, .. }) => {
                prop_assert!(bytes.len() >= 12);
                prop_assert_eq!(u16::from_be_bytes([bytes[0], bytes[1]]), id);
                prop_assert!(bytes[2] & 0x80 != 0, "a response");
                prop_assert_eq!(bytes[3] & 0x0F, 0, "RCODE 0");
                prop_assert!(records >= 1);
            }
            Err(Fault::Truncated) => {}
            Err(Fault::WrongId) => {
                prop_assert!(bytes.len() >= 12);
                prop_assert_ne!(u16::from_be_bytes([bytes[0], bytes[1]]), id);
            }
            Err(_) => {}
        }
    }

    /// A query built for any id and any name parses back as its own
    /// question, and echoed as a response with one record it is an answer.
    #[test]
    fn dns_common_query_round_trips_through_its_own_parser(
        id in any::<u16>(),
        labels in prop::collection::vec("[a-z0-9-]{1,63}", 1..5),
    ) {
        use hopsense_core::probe::dns_common::{build_query, parse_answer, read_name, Fault};
        let name = labels.join(".");
        let q = build_query(id, &name);
        let (read, end) = read_name(&q, 12).unwrap();
        prop_assert_eq!(&read, &name);
        prop_assert_eq!(end, q.len() - 4);
        prop_assert_eq!(parse_answer(&q, id, &name), Err(Fault::NotAResponse));
        let mut a = q.clone();
        a[2] |= 0x80;
        a[7] = 1;
        a.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 203, 0, 113, 1]);
        let answer = parse_answer(&a, id, &name).unwrap();
        prop_assert_eq!(answer.records, 1);
        prop_assert_eq!(answer.addr, Some(std::net::Ipv4Addr::new(203, 0, 113, 1)));
        prop_assert_eq!(parse_answer(&a, id.wrapping_add(1), &name), Err(Fault::WrongId));
        prop_assert_eq!(parse_answer(&a, id, "other.example"), Err(Fault::WrongQuestion));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ping_fallback_parser_survives_anything(bytes in prop::collection::vec(any::<u8>(), 0..300)) {
        use hopsense_core::probe::ping_cmd::{Line, Parser, parse_line};
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let _ = parse_line(&text);
        let c = control();
        let mut p = Parser::new(0.5);
        for line in text.split_inclusive('\n') {
            p.consume(line, &c);
            if let Line::Reply { rtt_ms, .. } = parse_line(line) {
                prop_assert!(rtt_ms >= 0.0 && rtt_ms.is_finite());
            }
        }
        p.flush(&c);
        for s in c.series.lock().unwrap().all() {
            if let Some(r) = s.rtt { prop_assert!(r >= 0.0); }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ping_fallback_parser_reads_well_formed_lines(t in 0.0f64..2.0e9, seq in 0u32..100000, rtt in 0.0f64..10000.0) {
        use hopsense_core::probe::ping_cmd::{Line, parse_line};
        let line = format!("[{t:.6}] 64 bytes from 203.0.113.1: icmp_seq={seq} ttl=57 time={rtt:.3} ms\n");
        match parse_line(&line) {
            Line::Reply { t: pt, seq: ps, rtt_ms } => {
                prop_assert!((pt - t).abs() < 1e-3);
                prop_assert_eq!(ps, seq);
                prop_assert!((rtt_ms - rtt).abs() < 1e-3);
            }
            other => prop_assert!(false, "not parsed as a reply: {:?}", other),
        }
        let pending = format!("[{t:.6}] no answer yet for icmp_seq={seq}\n");
        let is_pending = matches!(parse_line(&pending), Line::Pending { .. });
        prop_assert!(is_pending);
    }

    #[cfg(unix)]
    #[test]
    fn icmp_reply_parser_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
        let _ = hopsense_core::probe::icmp_unix::parse_reply(&bytes);
    }

    /// The trace's error-queue parser (`trace@1`) over arbitrary control
    /// buffers and payloads: never a panic or a read past either, and an
    /// answer only for a quoted echo request, with its own sequence number.
    #[test]
    fn trace_errqueue_parser_survives_anything(
        control in prop::collection::vec(any::<u8>(), 0..160),
        payload in prop::collection::vec(any::<u8>(), 0..40),
    ) {
        use hopsense_core::pathtrace::parse_errqueue;
        if let Some(q) = parse_errqueue(&control, &payload) {
            prop_assert!(payload.len() >= 8);
            prop_assert_eq!(payload[0], 8, "a quoted echo request");
            prop_assert_eq!(q.seq, u16::from_be_bytes([payload[6], payload[7]]));
        }
    }

    /// A well-formed `IP_RECVERR` message for any router, sequence number,
    /// type and code reads back as itself when it is time exceeded or
    /// unreachable from ICMP, and as nothing otherwise.
    #[test]
    fn trace_errqueue_parser_reads_what_the_kernel_writes(
        from in any::<[u8; 4]>(),
        seq in any::<u16>(),
        origin in 0u8..5,
        icmp_type in prop::sample::select(vec![0u8, 3, 5, 11, 12]),
        code in any::<u8>(),
        junk in prop::collection::vec(any::<u8>(), 0..3),
    ) {
        use hopsense_core::pathtrace::{echo_request, parse_errqueue, Heard, IP_RECVERR, SOL_IP, SO_EE_ORIGIN_ICMP};
        const WORD: usize = std::mem::size_of::<usize>();
        let header = (WORD + 8).div_ceil(WORD) * WORD;
        let mut data = vec![0u8; 32];
        data[4] = origin;
        data[5] = icmp_type;
        data[6] = code;
        data[16..18].copy_from_slice(&2u16.to_ne_bytes());
        data[20..24].copy_from_slice(&from);
        data.extend_from_slice(&junk);
        let mut control = Vec::new();
        control.extend_from_slice(&(header + data.len()).to_ne_bytes());
        control.extend_from_slice(&SOL_IP.to_ne_bytes());
        control.extend_from_slice(&IP_RECVERR.to_ne_bytes());
        control.resize(header, 0);
        control.extend_from_slice(&data);
        let quote = echo_request(0, seq, &[0; 8]);
        let got = parse_errqueue(&control, &quote[..8]);
        let expect = match (origin == SO_EE_ORIGIN_ICMP, icmp_type) {
            (true, 11) => Some(Heard::TimeExceeded),
            (true, 3) => Some(Heard::Unreachable(code)),
            _ => None,
        };
        prop_assert_eq!(got.map(|q| q.heard), expect);
        if let Some(q) = got {
            prop_assert_eq!(q.seq, seq);
            prop_assert_eq!(q.from, std::net::Ipv4Addr::from(from));
        }
    }

    #[test]
    fn pending_answers_only_known_sequences(
        pushed in prop::collection::vec(any::<u16>(), 0..40), asked in prop::collection::vec(any::<u16>(), 0..40)
    ) {
        let mut p = Pending::new();
        let now = std::time::Instant::now();
        let mut open: Vec<u16> = Vec::new();
        for (i, &s) in pushed.iter().enumerate() {
            p.push(s, now, 1000.0 + i as f64);
            open.push(s);
        }
        for &q in &asked {
            let known = open.iter().position(|&s| s == q);
            let got = p.take(q);
            prop_assert_eq!(got.is_some(), known.is_some(), "seq {} answered without being pending", q);
            if let Some(pos) = known { open.remove(pos); }
        }
        prop_assert_eq!(p.len(), open.len());
        let c = control();
        p.drain_as_lost(&c);
        let all = c.series.lock().unwrap().all();
        prop_assert_eq!(all.len(), open.len());
        prop_assert!(all.iter().all(|s| s.rtt.is_none()));
    }

    /// The BSD routing socket and sysctl dump parsers never panic on arbitrary
    /// bytes, only emit non-zero interface indices and /0 or /32 dump rows,
    /// and never accept an `RTM_GET` reply for another `(pid, seq)`.
    #[test]
    fn bsd_route_parsers_survive_anything(
        bytes in prop::collection::vec(any::<u8>(), 0..600),
        pid in any::<i32>(),
        seq in any::<i32>(),
        ip in any::<[u8; 4]>(),
        idx in any::<u16>(),
    ) {
        use hopsense_core::platform::bsd_route::{
            choose_default_route, parse_arp_dump, parse_iflist2_link, parse_iflist2_links,
            parse_route_answer,
            parse_route_dump,
        };
        let rows = parse_route_dump(&bytes);
        for row in &rows {
            prop_assert_ne!(row.iface_index, 0);
            prop_assert!(row.prefix_len == 0 || row.prefix_len == 32);
        }
        let _ = choose_default_route(&rows, |i| Some((format!("if{i}"), i % 3 == 0)));
        if let Some(ans) = parse_route_answer(&bytes, pid, seq) {
            prop_assert_ne!(ans.index, 0);
            prop_assert_eq!(parse_route_answer(&bytes, pid.wrapping_add(1), seq), None);
            prop_assert_eq!(parse_route_answer(&bytes, pid, seq.wrapping_add(1)), None);
        }
        let _ = parse_arp_dump(&bytes, std::net::Ipv4Addr::from(ip), u32::from(idx));
        let _ = parse_iflist2_link(&bytes, idx);
        let _ = parse_iflist2_links(&bytes);
    }

    /// `route_get_request` produces a valid 4-byte-aligned `RTM_GET` message
    /// that round-trips when echoed with an interface index, and synthetic
    /// `NET_RT_DUMP` default/host rows parse back intact (including trimmed
    /// BSD `/0` netmasks).
    #[test]
    fn bsd_route_request_and_dump_round_trip(
        v4 in any::<[u8; 4]>(),
        v6 in any::<[u8; 16]>(),
        use_v6 in any::<bool>(),
        pid in any::<i32>(),
        seq in any::<i32>(),
        iface_index in 1u16..=u16::MAX,
        is_host in any::<bool>(),
        gw in proptest::option::of(any::<[u8; 4]>()),
        has_gw_flag in any::<bool>(),
        cloned in any::<bool>(),
        scoped in any::<bool>(),
        mask_sa_len in prop_oneof![Just(0u8), Just(4u8), Just(8u8)],
    ) {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
        use hopsense_core::platform::bsd_route::{
            AF_INET, DumpRoute, RTA_DST, RTA_GATEWAY, RTA_NETMASK, RTF_GATEWAY, RTF_HOST,
            RTF_IFSCOPE, RTF_UP, RTF_WASCLONED, RTM_ADDRS_AT, RTM_FLAGS_AT, RTM_GET,
            RTM_INDEX_AT, RTM_MSGLEN, RTM_PID_AT, RTM_SEQ_AT, RTM_TYPE_AT, RTM_VERSION,
            RTM_VERSION_AT, RT_MSGHDR_LEN, parse_route_answer, parse_route_dump,
            route_get_request, roundup,
        };
        let dest = if use_v6 {
            IpAddr::V6(Ipv6Addr::from(v6))
        } else {
            IpAddr::V4(Ipv4Addr::from(v4))
        };
        let mut req = route_get_request(dest, pid, seq);
        prop_assert_eq!(req.len() % 4, 0);
        prop_assert_eq!(
            u16::from_ne_bytes([req[RTM_MSGLEN], req[RTM_MSGLEN + 1]]) as usize,
            req.len()
        );
        prop_assert_eq!(req[RTM_VERSION_AT], RTM_VERSION);
        prop_assert_eq!(req[RTM_TYPE_AT], RTM_GET);
        prop_assert_eq!(
            i32::from_ne_bytes(req[RTM_PID_AT..RTM_PID_AT + 4].try_into().unwrap()),
            pid
        );
        prop_assert_eq!(
            i32::from_ne_bytes(req[RTM_SEQ_AT..RTM_SEQ_AT + 4].try_into().unwrap()),
            seq
        );
        req[RTM_INDEX_AT..RTM_INDEX_AT + 2].copy_from_slice(&iface_index.to_ne_bytes());
        let ans = parse_route_answer(&req, pid, seq).unwrap();
        prop_assert_eq!(ans.index, u32::from(iface_index));
        prop_assert_eq!(parse_route_answer(&req, pid.wrapping_add(1), seq), None);
        prop_assert_eq!(parse_route_answer(&req, pid, seq.wrapping_add(1)), None);

        let mut flags = RTF_UP;
        if is_host {
            flags |= RTF_HOST;
        }
        if has_gw_flag {
            flags |= RTF_GATEWAY;
        }
        if cloned {
            flags |= RTF_WASCLONED;
        }
        if scoped {
            flags |= RTF_IFSCOPE;
        }
        let mut addrs = RTA_DST;
        let mut body = Vec::new();
        let mut dst_sa = [0u8; 16];
        dst_sa[0] = 16;
        dst_sa[1] = AF_INET;
        if is_host {
            dst_sa[4..8].copy_from_slice(&v4);
        }
        body.extend_from_slice(&dst_sa);
        if let Some(gw_octets) = gw {
            addrs |= RTA_GATEWAY;
            let mut gw_sa = [0u8; 16];
            gw_sa[0] = 16;
            gw_sa[1] = AF_INET;
            gw_sa[4..8].copy_from_slice(&gw_octets);
            body.extend_from_slice(&gw_sa);
        }
        if !is_host {
            addrs |= RTA_NETMASK;
            let mut mask_sa = vec![0u8; roundup(usize::from(mask_sa_len))];
            mask_sa[0] = mask_sa_len;
            body.extend_from_slice(&mask_sa);
        }
        let total = RT_MSGHDR_LEN + body.len();
        let mut dump = vec![0u8; RT_MSGHDR_LEN];
        dump[RTM_MSGLEN..RTM_MSGLEN + 2].copy_from_slice(&(total as u16).to_ne_bytes());
        dump[RTM_VERSION_AT] = RTM_VERSION;
        dump[RTM_TYPE_AT] = RTM_GET;
        dump[RTM_INDEX_AT..RTM_INDEX_AT + 2].copy_from_slice(&iface_index.to_ne_bytes());
        dump[RTM_FLAGS_AT..RTM_FLAGS_AT + 4].copy_from_slice(&flags.to_ne_bytes());
        dump[RTM_ADDRS_AT..RTM_ADDRS_AT + 4].copy_from_slice(&addrs.to_ne_bytes());
        dump.extend_from_slice(&body);

        let want_prefix = if is_host { 32 } else { 0 };
        let want_gw = gw
            .filter(|_| has_gw_flag || want_prefix == 0)
            .map(|o| IpAddr::V4(Ipv4Addr::from(o)));
        prop_assert_eq!(
            parse_route_dump(&dump),
            vec![DumpRoute {
                iface_index: u32::from(iface_index),
                prefix_len: want_prefix,
                gateway: want_gw,
                cloned,
                scoped,
            }]
        );
    }

    /// The `nl80211` generic-netlink parsers (`GETFAMILY`, `GET_SCAN` multipart
    /// dump, and `GET_STATION`) never panic on arbitrary byte sequences, never
    /// emit a reserved family id (`< GENL_MIN_ID`), and always return finite
    /// non-negative link rates.
    #[test]
    fn nl80211_parsers_survive_anything(
        pkt1 in prop::collection::vec(any::<u8>(), 0..512),
        pkt2 in prop::collection::vec(any::<u8>(), 0..512),
        family_id in any::<u16>(),
        seq in any::<u32>(),
    ) {
        use hopsense_core::platform::nl80211::{
            GENL_MIN_ID, MsgReply, build_link_info, parse_family_id, parse_scan_packet,
            parse_station_packet,
        };
        if let MsgReply::Value(id) = parse_family_id(&pkt1, seq) {
            prop_assert!(id >= GENL_MIN_ID);
        }
        let mut found = None;
        let mut interrupted = false;
        let _ = parse_scan_packet(&pkt1, family_id, seq, &mut found, &mut interrupted);
        let _ = parse_scan_packet(&pkt2, family_id, seq, &mut found, &mut interrupted);
        let sta = match parse_station_packet(&pkt1, family_id, seq) {
            MsgReply::Value(s) => {
                if let Some(r) = s.rssi_dbm {
                    prop_assert!((-128..=127).contains(&r));
                }
                if let Some(tx) = s.tx_mbps {
                    prop_assert!(tx.is_finite() && tx >= 0.0);
                }
                if let Some(rx) = s.rx_mbps {
                    prop_assert!(rx.is_finite() && rx >= 0.0);
                }
                Some(s)
            }
            MsgReply::Continue | MsgReply::Error(_) => None,
        };
        if let Some(bss) = found {
            let info = build_link_info(bss, sta);
            prop_assert_eq!(info.source, "nl80211");
            prop_assert_eq!(info.bssid.as_ref().map(String::len), Some(17));
        }
    }

    /// The `mlme` group's notifications (the `kicks` module): whatever a
    /// datagram holds, at most `MLME_PER_PACKET` are read, never a panic;
    /// a frame believed whole says its own sender, receiver and reason;
    /// and the ring that keeps them stays bounded, a kick only ever being
    /// the access point's own frame.
    #[test]
    fn the_wifi_notices_parser_survives_anything(
        raw in prop::collection::vec(any::<u8>(), 0..2048),
        frame in prop::collection::vec(any::<u8>(), 0..64),
        cmd in 0u8..80,
        family_id in hopsense_core::platform::nl80211::GENL_MIN_ID..=u16::MAX,
        times in prop::collection::vec(0.0f64..1e4, 0..200),
    ) {
        use hopsense_core::platform::nl80211::{
            MLME_PER_PACKET, Mlme, NL80211_ATTR_FRAME, mlme_message, parse_mlme_packet,
        };
        let mut out = Vec::new();
        parse_mlme_packet(&raw, family_id, &mut out);
        prop_assert!(out.len() <= MLME_PER_PACKET);
        let msg = mlme_message(family_id, cmd, &[(NL80211_ATTR_FRAME, &frame)]);
        let mut one = Vec::new();
        parse_mlme_packet(&msg, family_id, &mut one);
        prop_assert!(one.len() <= 1);
        if let Some(Mlme::Ended { sa, da, reason, .. }) = one.first().copied() {
            prop_assert!(frame.len() >= 26);
            prop_assert_eq!(&da[..], &frame[4..10]);
            prop_assert_eq!(&sa[..], &frame[10..16]);
            prop_assert_eq!(reason, u16::from_le_bytes([frame[24], frame[25]]));
        }
        let mut ring = hopsense_core::kicks::Frames::default();
        let ap = [2, 0, 0, 0, 0, 1];
        for (i, t) in times.iter().enumerate() {
            let sa = if i % 3 == 0 { ap } else { [2, 0, 0, 0, 0, 9] };
            let da = if i % 3 == 0 { [2, 0, 0, 0, 0, 9] } else { ap };
            ring.note(*t, if i % 2 == 0 { Mlme::Ended { frame: hopsense_core::platform::nl80211::Ending::Deauth, sa, da, reason: i as u16 } } else { Mlme::Next });
        }
        prop_assert!(ring.len() <= hopsense_core::kicks::MAX_FRAMES);
        if let Some(seen) = ring.seen(ap, 1e4, 2e4) {
            prop_assert!(seen.follow_s.is_none_or(|f| f >= 0.0));
            let cause = hopsense_core::kicks::blame(&seen, None);
            prop_assert_eq!(cause.by == hopsense_core::kicks::By::Ap, seen.by_ap);
        }
    }

    /// The `sock_diag` dump's parser (the `apps` and `sockets` modules):
    /// whatever a datagram holds, never a panic and never more connections
    /// than asked for; a message built as the kernel builds one says its
    /// own cookie, user and inode, and `tcp_info`'s fields as far as its
    /// length reaches, a round trip never timed being no figure.
    #[test]
    fn the_sock_diag_parser_survives_anything(
        raw in prop::collection::vec(any::<u8>(), 0..2048),
        seq in any::<u32>(),
        max in 0usize..6,
        cookie in any::<u64>(),
        inode in any::<u32>(),
        uid in any::<u32>(),
        dst in prop::array::uniform16(any::<u8>()),
        v6 in any::<bool>(),
        info_len in 0usize..300,
        rtt in any::<u32>(),
        acked in any::<u64>(),
        received in any::<u64>(),
    ) {
        use hopsense_core::platform::sockdiag::{
            AF_INET, AF_INET6, Row, TcpInfo, diag_message, done_message, loopback, parse_packet,
            Step,
        };
        let mut out = Vec::new();
        let _ = parse_packet(&raw, seq, &mut out, max);
        prop_assert!(out.len() <= max);
        prop_assert!(out.iter().all(|r| !r.loopback), "a loopback row is never kept");
        // Room for every row it could hold: a cut is never whole, and a
        // whole read was never cut.
        let mut all = Vec::new();
        if parse_packet(&raw, seq, &mut all, usize::MAX) == Step::Done && all.len() > max {
            prop_assert_ne!(parse_packet(&raw, seq, &mut Vec::new(), max), Step::Done);
        }
        let row = Row {
            cookie,
            inode,
            uid,
            state: 1,
            loopback: false,
            info: Some(TcpInfo {
                rtt_us: Some(rtt),
                min_rtt_us: None,
                bytes_acked: Some(acked),
                bytes_received: Some(received),
                bytes_retrans: None,
            }),
        };
        let family = if v6 { AF_INET6 } else { AF_INET };
        let mut msg = diag_message(seq, &row, dst, family, info_len);
        msg.extend(done_message(seq));
        let mut one = Vec::new();
        prop_assert_eq!(parse_packet(&msg, seq, &mut one, 10), Step::Done);
        if loopback(family, &dst) {
            prop_assert!(one.is_empty(), "loopback is never kept");
            return Ok(());
        }
        prop_assert_eq!(one.len(), 1);
        let got = one[0];
        prop_assert_eq!((got.cookie, got.inode, got.uid), (cookie, inode, uid));
        let info = got.info.expect("an attribute was sent");
        prop_assert_eq!(info.min_rtt_us, None, "never timed is no figure");
        if info_len >= 72 {
            prop_assert_eq!(info.rtt_us, (rtt != 0 && rtt != u32::MAX).then_some(rtt));
        } else {
            prop_assert_eq!(info.rtt_us, None);
        }
        prop_assert_eq!(info.bytes_acked, (info_len >= 128).then_some(acked));
        prop_assert_eq!(info.bytes_received, (info_len >= 136).then_some(received));
    }

    /// Whatever the table says, the fold stays bounded and never says a
    /// rate below zero, and a program's name is always one short clean
    /// line.
    #[test]
    fn the_programs_fold_stays_bounded_and_honest(
        steps in prop::collection::vec(
            (0.0f64..200.0, prop::collection::vec((0u64..40, 0u8..12, any::<u32>(), any::<u32>(), any::<bool>()), 0..30), any::<Option<(u32, u32)>>()),
            1..12,
        ),
        name in prop::collection::vec(any::<u8>(), 0..80),
    ) {
        use hopsense_core::sockets::{self as s, Owner, Sample, Sock, Traffic};
        let mut t = Traffic::default();
        let mut at = 1000.0;
        for (dt, socks, counters) in steps {
            at += dt;
            let socks: Vec<Sock> = socks
                .into_iter()
                .map(|(cookie, who, acked, received, timed)| Sock {
                    cookie,
                    owner: match who {
                        0 => Owner::OtherUser,
                        1 => Owner::Unnamed,
                        n => Owner::Program(format!("p{n}")),
                    },
                    acked: u64::from(acked),
                    received: u64::from(received),
                    srtt_ms: timed.then_some(f64::from(acked % 500) + 1.0),
                    min_rtt_ms: timed.then_some(f64::from(received % 500) + 1.0),
                    retrans: 0,
                })
                .collect();
            let sample = Sample {
                t: at,
                socks,
                counters: counters.map(|(rx, tx)| (u64::from(rx), u64::from(tx))),
                ..Sample::default()
            };
            t.fold(&sample);
            let r = &t.reading;
            prop_assert!(r.top.len() <= s::TOP);
            for a in &r.top {
                prop_assert!(a.down_bytes_per_s.is_none_or(|v| v >= 0.0 && v.is_finite()));
                prop_assert!(a.up_bytes_per_s.is_none_or(|v| v >= 0.0 && v.is_finite()));
                prop_assert!(a.hist.len() <= s::HIST_MAX);
                prop_assert_eq!(a.name.is_none(), a.other_user);
            }
            if let Some(o) = r.other {
                prop_assert!(o.down_bytes_per_s >= 0.0 && o.up_bytes_per_s >= 0.0);
            }
            let timing = s::timing(at, &sample.socks);
            if let (Some(q), Some(r)) = (timing.queue_p50_ms, timing.rtt_p50_ms) {
                prop_assert!(q >= 0.0 && q <= r);
            }
        }
        if let Some(n) = s::program_name(&name) {
            prop_assert!(!n.is_empty() && n.chars().count() <= 15);
            prop_assert!(!n.chars().any(char::is_control));
        }
    }

    /// The `nl80211` request builders emit aligned netlink frames with the
    /// asked type, flags, sequence, and command, and well-formed `NEWFAMILY`,
    /// `NEW_SCAN_RESULTS` + `DONE`, and `NEW_STATION` replies round-trip.
    #[test]
    fn nl80211_builders_and_replies_round_trip(
        // Generic-netlink family ids start at GENL_MIN_ID (0x10); ids 0..0x10
        // are reserved core netlink message types (NLMSG_NOOP = 1, ERROR = 2,
        // DONE = 3, OVERRUN = 4) that parse_scan_packet skips or treats as
        // control frames (2026-12-05).
        family_id in hopsense_core::platform::nl80211::GENL_MIN_ID..=u16::MAX,
        seq in any::<u32>(),
        ifindex in any::<u32>(),
        bssid_raw in any::<[u8; 6]>(),
        freq_mhz in proptest::option::of(2400u32..7125),
        signal_dbm in proptest::option::of(-110i32..=0),
        sta_rssi in proptest::option::of(-120i8..=0),
        tx_tenth in proptest::option::of(0u32..500_000),
        rx_tenth in proptest::option::of(0u32..500_000),
        width_choice in 0u8..7,
        phy_choice in 0u8..5,
        interrupted_flag in any::<bool>(),
        (load, retries) in (
            proptest::option::of((any::<u16>(), any::<u8>())),
            proptest::option::of(any::<u32>()),
        ),
    ) {
        use hopsense_core::platform::nl80211::{
            BssInfo, BssLoad, CTRL_ATTR_FAMILY_ID, CTRL_CMD_GETFAMILY, CTRL_CMD_NEWFAMILY, DumpStep,
            GENL_ID_CTRL, GENLMSGHDR_LEN, MsgReply, NL80211_ATTR_BSS, NL80211_ATTR_STA_INFO,
            NL80211_BSS_BSSID, NL80211_BSS_FREQUENCY, NL80211_BSS_INFORMATION_ELEMENTS,
            NL80211_BSS_SIGNAL_MBM, NL80211_BSS_STATUS,
            NL80211_BSS_STATUS_ASSOCIATED, NL80211_CMD_GET_SCAN, NL80211_CMD_GET_STATION,
            NL80211_CMD_NEW_SCAN_RESULTS, NL80211_CMD_NEW_STATION, NL80211_RATE_INFO_10_MHZ_WIDTH,
            NL80211_RATE_INFO_160_MHZ_WIDTH, NL80211_RATE_INFO_320_MHZ_WIDTH,
            NL80211_RATE_INFO_40_MHZ_WIDTH, NL80211_RATE_INFO_5_MHZ_WIDTH,
            NL80211_RATE_INFO_80_MHZ_WIDTH, NL80211_RATE_INFO_BITRATE32,
            NL80211_RATE_INFO_EHT_MCS, NL80211_RATE_INFO_HE_MCS, NL80211_RATE_INFO_MCS,
            NL80211_RATE_INFO_VHT_MCS, NL80211_STA_INFO_RX_BITRATE, NL80211_STA_INFO_SIGNAL,
            NL80211_STA_INFO_TX_BITRATE, NL80211_STA_INFO_TX_RETRIES, NLM_F_DUMP, NLM_F_DUMP_INTR, NLM_F_REQUEST, NLMSG_DONE,
            NLMSG_HDRLEN, StationLink, build_link_info, format_mac, get_family_request,
            get_scan_request, get_station_request, parse_family_id, parse_scan_packet,
            parse_station_packet,
        };
        const NLA_F_NESTED: u16 = 1 << 15;
        fn push_nla(out: &mut Vec<u8>, ty: u16, payload: &[u8]) {
            let len = 4 + payload.len();
            out.extend_from_slice(&(len as u16).to_ne_bytes());
            out.extend_from_slice(&ty.to_ne_bytes());
            out.extend_from_slice(payload);
            let pad = ((len + 3) & !3) - len;
            out.resize(out.len() + pad, 0);
        }
        fn genl_frame(msg_type: u16, flags: u16, seq: u32, cmd: u8, attrs: &[u8]) -> Vec<u8> {
            let total = NLMSG_HDRLEN + GENLMSGHDR_LEN + attrs.len();
            let mut out = Vec::with_capacity(total);
            out.extend_from_slice(&(total as u32).to_ne_bytes());
            out.extend_from_slice(&msg_type.to_ne_bytes());
            out.extend_from_slice(&flags.to_ne_bytes());
            out.extend_from_slice(&seq.to_ne_bytes());
            out.extend_from_slice(&0u32.to_ne_bytes());
            out.push(cmd);
            out.push(1);
            out.extend_from_slice(&0u16.to_ne_bytes());
            out.extend_from_slice(attrs);
            out
        }

        // Synthetic locally-administered unicast BSSID.
        let mut bssid = bssid_raw;
        bssid[0] = (bssid[0] & 0xfe) | 0x02;

        // Check all three request builders' netlink/genl headers.
        for (pkt, want_ty, want_flags, want_cmd) in [
            (get_family_request(seq), GENL_ID_CTRL, NLM_F_REQUEST, CTRL_CMD_GETFAMILY),
            (
                get_scan_request(family_id, seq, ifindex),
                family_id,
                NLM_F_REQUEST | NLM_F_DUMP,
                NL80211_CMD_GET_SCAN,
            ),
            (
                get_station_request(family_id, seq, ifindex, bssid),
                family_id,
                NLM_F_REQUEST,
                NL80211_CMD_GET_STATION,
            ),
        ] {
            prop_assert_eq!(pkt.len() % 4, 0);
            prop_assert_eq!(
                u32::from_ne_bytes(pkt[0..4].try_into().unwrap()) as usize,
                pkt.len()
            );
            prop_assert_eq!(u16::from_ne_bytes([pkt[4], pkt[5]]), want_ty);
            prop_assert_eq!(u16::from_ne_bytes([pkt[6], pkt[7]]), want_flags);
            prop_assert_eq!(u32::from_ne_bytes(pkt[8..12].try_into().unwrap()), seq);
            prop_assert_eq!(pkt[NLMSG_HDRLEN], want_cmd);
        }

        // NEWFAMILY reply round-trip.
        let mut fam_attrs = Vec::new();
        push_nla(&mut fam_attrs, CTRL_ATTR_FAMILY_ID, &family_id.to_ne_bytes());
        let fam_pkt = genl_frame(GENL_ID_CTRL, 0, seq, CTRL_CMD_NEWFAMILY, &fam_attrs);
        prop_assert_eq!(parse_family_id(&fam_pkt, seq), MsgReply::Value(family_id));
        prop_assert_eq!(parse_family_id(&fam_pkt, seq.wrapping_add(1)), MsgReply::Continue);

        // NEW_SCAN_RESULTS + NLMSG_DONE round-trip.
        let mut bss_attrs = Vec::new();
        push_nla(&mut bss_attrs, NL80211_BSS_BSSID, &bssid);
        push_nla(
            &mut bss_attrs,
            NL80211_BSS_STATUS,
            &NL80211_BSS_STATUS_ASSOCIATED.to_ne_bytes(),
        );
        if let Some(f) = freq_mhz {
            push_nla(&mut bss_attrs, NL80211_BSS_FREQUENCY, &f.to_ne_bytes());
        }
        if let Some(s) = signal_dbm {
            push_nla(&mut bss_attrs, NL80211_BSS_SIGNAL_MBM, &(s * 100).to_ne_bytes());
        }
        if let Some((stations, utilisation)) = load {
            let [lo, hi] = stations.to_le_bytes();
            let ies = [0, 1, b'x', 11, 5, lo, hi, utilisation, 0, 0];
            push_nla(&mut bss_attrs, NL80211_BSS_INFORMATION_ELEMENTS, &ies);
        }
        let mut scan_attrs = Vec::new();
        push_nla(&mut scan_attrs, NL80211_ATTR_BSS | NLA_F_NESTED, &bss_attrs);
        let mut scan_pkt = genl_frame(
            family_id,
            0,
            seq,
            NL80211_CMD_NEW_SCAN_RESULTS,
            &scan_attrs,
        );
        let done_flags = if interrupted_flag { NLM_F_DUMP_INTR } else { 0 };
        scan_pkt.extend_from_slice(&(NLMSG_HDRLEN as u32).to_ne_bytes());
        scan_pkt.extend_from_slice(&NLMSG_DONE.to_ne_bytes());
        scan_pkt.extend_from_slice(&done_flags.to_ne_bytes());
        scan_pkt.extend_from_slice(&seq.to_ne_bytes());
        scan_pkt.extend_from_slice(&0u32.to_ne_bytes());

        let mut wrong_found = None;
        let mut wrong_intr = false;
        prop_assert_eq!(
            parse_scan_packet(
                &scan_pkt,
                family_id,
                seq.wrapping_add(1),
                &mut wrong_found,
                &mut wrong_intr,
            ),
            DumpStep::More
        );
        prop_assert_eq!(wrong_found, None);
        prop_assert!(!wrong_intr);

        let mut found = None;
        let mut intr = false;
        prop_assert_eq!(
            parse_scan_packet(&scan_pkt, family_id, seq, &mut found, &mut intr),
            DumpStep::Done
        );
        let want_bss = BssInfo {
            bssid,
            freq_mhz,
            signal_dbm,
            load: load.map(|(stations, utilisation)| BssLoad { stations, utilisation }),
            mld: None,
            // The elements carry the SSID "x" before the load.
            ssid: load.and_then(|_| hopsense_core::platform::nl80211::Ssid::new(b"x")),
        };
        prop_assert_eq!(found, Some(want_bss));
        let named = build_link_info(want_bss, None).ssid;
        prop_assert_eq!(named.as_deref(), load.map(|_| "x"));
        prop_assert_eq!(intr, interrupted_flag);

        // NEW_STATION reply round-trip.
        let (width_attr, want_width) = match width_choice {
            1 => (Some(NL80211_RATE_INFO_5_MHZ_WIDTH), Some(5)),
            2 => (Some(NL80211_RATE_INFO_10_MHZ_WIDTH), Some(10)),
            3 => (Some(NL80211_RATE_INFO_40_MHZ_WIDTH), Some(40)),
            4 => (Some(NL80211_RATE_INFO_80_MHZ_WIDTH), Some(80)),
            5 => (Some(NL80211_RATE_INFO_160_MHZ_WIDTH), Some(160)),
            6 => (Some(NL80211_RATE_INFO_320_MHZ_WIDTH), Some(320)),
            _ => (None, None),
        };
        let (phy_attr, want_phy) = match phy_choice {
            1 => (Some(NL80211_RATE_INFO_MCS), Some("n")),
            2 => (Some(NL80211_RATE_INFO_VHT_MCS), Some("ac")),
            3 => (Some(NL80211_RATE_INFO_HE_MCS), Some("ax")),
            4 => (Some(NL80211_RATE_INFO_EHT_MCS), Some("be")),
            _ => (None, None),
        };
        let mut tx_attrs = Vec::new();
        if let Some(t) = tx_tenth {
            push_nla(&mut tx_attrs, NL80211_RATE_INFO_BITRATE32, &t.to_ne_bytes());
        }
        if let Some(wa) = width_attr {
            push_nla(&mut tx_attrs, wa, &[]);
        }
        if let Some(pa) = phy_attr {
            push_nla(&mut tx_attrs, pa, &[0]);
        }
        let mut sta_info = Vec::new();
        if let Some(r) = sta_rssi {
            push_nla(&mut sta_info, NL80211_STA_INFO_SIGNAL, &[r as u8]);
        }
        push_nla(&mut sta_info, NL80211_STA_INFO_TX_BITRATE | NLA_F_NESTED, &tx_attrs);
        if let Some(n) = retries {
            push_nla(&mut sta_info, NL80211_STA_INFO_TX_RETRIES, &n.to_ne_bytes());
        }
        if let Some(r) = rx_tenth {
            let mut rx_attrs = Vec::new();
            push_nla(&mut rx_attrs, NL80211_RATE_INFO_BITRATE32, &r.to_ne_bytes());
            push_nla(&mut sta_info, NL80211_STA_INFO_RX_BITRATE | NLA_F_NESTED, &rx_attrs);
        }
        let mut sta_attrs = Vec::new();
        push_nla(&mut sta_attrs, NL80211_ATTR_STA_INFO | NLA_F_NESTED, &sta_info);
        let sta_pkt = genl_frame(family_id, 0, seq, NL80211_CMD_NEW_STATION, &sta_attrs);

        let want_sta = StationLink {
            rssi_dbm: sta_rssi.map(i32::from),
            tx_mbps: tx_tenth.map(|t| t as f64 / 10.0),
            rx_mbps: rx_tenth.map(|r| r as f64 / 10.0),
            width_mhz: want_width,
            phy: want_phy,
            counters: hopsense_core::wifi::StationInfo {
                tx_retries: retries.map(u64::from),
                ..Default::default()
            },
        };
        prop_assert_eq!(
            parse_station_packet(&sta_pkt, family_id, seq),
            MsgReply::Value(want_sta.clone())
        );
        prop_assert_eq!(
            parse_station_packet(&sta_pkt, family_id, seq.wrapping_add(1)),
            MsgReply::Continue
        );

        let info = build_link_info(want_bss, Some(want_sta));
        prop_assert_eq!(info.bssid, Some(format_mac(bssid)));
        prop_assert_eq!(info.rssi_dbm, sta_rssi.map(i32::from).or(signal_dbm));
        prop_assert_eq!(info.freq_mhz, freq_mhz);
        prop_assert_eq!(info.width_mhz, want_width);
        prop_assert_eq!(info.tx_mbps, tx_tenth.map(|t| t as f64 / 10.0));
        prop_assert_eq!(info.rx_mbps, rx_tenth.map(|r| r as f64 / 10.0));
        prop_assert_eq!(info.phy.as_deref(), want_phy);
        prop_assert_eq!(info.source, "nl80211");
    }
}

fn push_test_nla(out: &mut Vec<u8>, ty: u16, payload: &[u8]) {
    let len = 4 + payload.len();
    out.extend_from_slice(&(len as u16).to_ne_bytes());
    out.extend_from_slice(&ty.to_ne_bytes());
    out.extend_from_slice(payload);
    let pad = ((len + 3) & !3) - len;
    out.resize(out.len() + pad, 0);
}

fn test_genl_frame(msg_type: u16, flags: u16, seq: u32, cmd: u8, attrs: &[u8]) -> Vec<u8> {
    use hopsense_core::platform::nl80211::{GENLMSGHDR_LEN, NLMSG_HDRLEN};
    let total = NLMSG_HDRLEN + GENLMSGHDR_LEN + attrs.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_ne_bytes());
    out.extend_from_slice(&msg_type.to_ne_bytes());
    out.extend_from_slice(&flags.to_ne_bytes());
    out.extend_from_slice(&seq.to_ne_bytes());
    out.extend_from_slice(&0u32.to_ne_bytes());
    out.push(cmd);
    out.push(1);
    out.extend_from_slice(&0u16.to_ne_bytes());
    out.extend_from_slice(attrs);
    out
}

/// Regression for the 0.1.83 release fuzz failure (`family_id = 1`, `seq = 0`,
/// `ifindex = 0`, `bssid_raw = [0; 6]`, all optional fields `None`):
/// - `parse_family_id` rejects every reserved netlink type `< GENL_MIN_ID`
///   (`0x10`) as `MsgReply::Error(None)` (mapped to `Outcome::Unavailable`).
/// - `parse_scan_packet` skips a frame whose type is `NLMSG_NOOP` (`1`).
/// - With a valid family id (`GENL_MIN_ID = 0x10`) and the exact minimal BSS
///   (`[2, 0, 0, 0, 0, 0]`, no frequency or signal), both scan and empty
///   station replies round-trip intact (2026-12-05).
#[test]
fn nl80211_reserved_family_ids_rejected_and_minimal_bss_round_trips() {
    use hopsense_core::platform::nl80211::{
        BssInfo, CTRL_ATTR_FAMILY_ID, CTRL_CMD_NEWFAMILY, DumpStep, GENL_ID_CTRL, GENL_MIN_ID,
        MsgReply, NL80211_ATTR_BSS, NL80211_ATTR_STA_INFO, NL80211_BSS_BSSID, NL80211_BSS_STATUS,
        NL80211_BSS_STATUS_ASSOCIATED, NL80211_CMD_NEW_SCAN_RESULTS, NL80211_CMD_NEW_STATION,
        NL80211_STA_INFO_TX_BITRATE, NLMSG_DONE, NLMSG_HDRLEN, NLMSG_NOOP, StationLink,
        build_link_info, get_scan_request, get_station_request, parse_family_id, parse_scan_packet,
        parse_station_packet,
    };
    const NLA_F_NESTED: u16 = 1 << 15;

    let seq = 0u32;
    let ifindex = 0u32;
    let bssid = [0x02, 0, 0, 0, 0, 0];

    for bad_id in 0..GENL_MIN_ID {
        let mut attrs = Vec::new();
        push_test_nla(&mut attrs, CTRL_ATTR_FAMILY_ID, &bad_id.to_ne_bytes());
        let pkt = test_genl_frame(GENL_ID_CTRL, 0, seq, CTRL_CMD_NEWFAMILY, &attrs);
        assert_eq!(
            parse_family_id(&pkt, seq),
            MsgReply::Error(None),
            "reserved family id {bad_id} must be rejected"
        );
    }

    let make_minimal_scan = |family_id: u16| {
        let mut bss_attrs = Vec::new();
        push_test_nla(&mut bss_attrs, NL80211_BSS_BSSID, &bssid);
        push_test_nla(
            &mut bss_attrs,
            NL80211_BSS_STATUS,
            &NL80211_BSS_STATUS_ASSOCIATED.to_ne_bytes(),
        );
        let mut scan_attrs = Vec::new();
        push_test_nla(&mut scan_attrs, NL80211_ATTR_BSS | NLA_F_NESTED, &bss_attrs);
        let mut pkt = test_genl_frame(family_id, 0, seq, NL80211_CMD_NEW_SCAN_RESULTS, &scan_attrs);
        pkt.extend_from_slice(&(NLMSG_HDRLEN as u32).to_ne_bytes());
        pkt.extend_from_slice(&NLMSG_DONE.to_ne_bytes());
        pkt.extend_from_slice(&0u16.to_ne_bytes());
        pkt.extend_from_slice(&seq.to_ne_bytes());
        pkt.extend_from_slice(&0u32.to_ne_bytes());
        pkt
    };

    // Counterexample input with family_id = 1 (NLMSG_NOOP): frame is skipped.
    let mut noop_found = None;
    let mut noop_intr = false;
    assert_eq!(
        parse_scan_packet(
            &make_minimal_scan(NLMSG_NOOP),
            NLMSG_NOOP,
            seq,
            &mut noop_found,
            &mut noop_intr,
        ),
        DumpStep::Done
    );
    assert_eq!(noop_found, None);
    assert!(!noop_intr);

    // Same minimal input at the lowest valid generic-netlink family id (0x10).
    let mut fam_attrs = Vec::new();
    push_test_nla(
        &mut fam_attrs,
        CTRL_ATTR_FAMILY_ID,
        &GENL_MIN_ID.to_ne_bytes(),
    );
    let fam_pkt = test_genl_frame(GENL_ID_CTRL, 0, seq, CTRL_CMD_NEWFAMILY, &fam_attrs);
    assert_eq!(parse_family_id(&fam_pkt, seq), MsgReply::Value(GENL_MIN_ID));

    let _ = get_scan_request(GENL_MIN_ID, seq, ifindex);
    let _ = get_station_request(GENL_MIN_ID, seq, ifindex, bssid);

    let mut found = None;
    let mut intr = false;
    assert_eq!(
        parse_scan_packet(
            &make_minimal_scan(GENL_MIN_ID),
            GENL_MIN_ID,
            seq,
            &mut found,
            &mut intr,
        ),
        DumpStep::Done
    );
    let want_bss = BssInfo {
        bssid,
        freq_mhz: None,
        signal_dbm: None,
        load: None,
        mld: None,
        ssid: None,
    };
    assert_eq!(found, Some(want_bss));
    assert!(!intr);

    let mut sta_info = Vec::new();
    push_test_nla(
        &mut sta_info,
        NL80211_STA_INFO_TX_BITRATE | NLA_F_NESTED,
        &[],
    );
    let mut sta_attrs = Vec::new();
    push_test_nla(
        &mut sta_attrs,
        NL80211_ATTR_STA_INFO | NLA_F_NESTED,
        &sta_info,
    );
    let sta_pkt = test_genl_frame(GENL_MIN_ID, 0, seq, NL80211_CMD_NEW_STATION, &sta_attrs);
    assert_eq!(
        parse_station_packet(&sta_pkt, GENL_MIN_ID, seq),
        MsgReply::Value(StationLink::default())
    );

    let link = build_link_info(want_bss, Some(StationLink::default()));
    assert_eq!(link.bssid.as_deref(), Some("02:00:00:00:00:00"));
    assert_eq!(link.rssi_dbm, None);
    assert_eq!(link.freq_mhz, None);
    assert_eq!(link.width_mhz, None);
    assert_eq!(link.tx_mbps, None);
    assert_eq!(link.rx_mbps, None);
    assert_eq!(link.phy, None);
    assert_eq!(link.source, "nl80211");
}

/// What a cleaned name may never hold: a character not shown as itself.
fn tampering(c: char) -> bool {
    c.is_control()
        || matches!(c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0x2028 | 0x2029 | 0xFEFF)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// The person's access point file over arbitrary bytes and arbitrary
    /// text: never a panic, never more than the cap, and every name kept a
    /// single cleaned line of at most 64 characters.
    #[test]
    fn the_access_points_file_parser_survives_anything(
        bytes in prop::collection::vec(any::<u8>(), 0..2000),
        text in "(bssid,ap_name\n)?((02:00:00:00:00:0[0-9]|[ -~]{0,20}),[^\n]{0,80}\n){0,20}",
    ) {
        use hopsense_core::wifinames::{ApNames, MAX_NAMES, NAME_MAX_CHARS};
        for input in [bytes.as_slice(), text.as_bytes()] {
            let names = ApNames::parse(input);
            prop_assert!(names.len() <= MAX_NAMES);
            for i in 0..10u8 {
                if let Some(n) = names.get(&format!("02:00:00:00:00:0{i}")) {
                    prop_assert!(!n.is_empty() && n.chars().count() <= NAME_MAX_CHARS);
                    prop_assert!(!n.chars().any(tampering), "{n:?}");
                }
            }
        }
    }

    /// An SSID from any bytes, a name from any text, `iw`'s escapes from any
    /// line: bounded, and nothing in them that is not shown as itself.
    #[test]
    fn a_wifi_name_is_always_clean_and_bounded(
        raw in prop::collection::vec(any::<u8>(), 0..64),
        text in any::<String>(),
        limit in 0usize..80,
    ) {
        use hopsense_core::wifinames::{SSID_MAX_CHARS, clean_name, ssid_from_bytes, unescape_iw};
        if let Some(s) = ssid_from_bytes(&raw) {
            prop_assert!(s.chars().count() <= SSID_MAX_CHARS);
            prop_assert!(!s.chars().any(tampering), "{s:?}");
        }
        let c = clean_name(&text, limit);
        prop_assert!(c.chars().count() <= limit);
        prop_assert!(!c.chars().any(tampering), "{c:?}");
        let _ = ssid_from_bytes(&unescape_iw(&text));
    }
}
