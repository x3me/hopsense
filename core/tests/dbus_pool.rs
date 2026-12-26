//! A D-Bus connection leaves no thread behind (2026-12-26).
//!
//! zbus, on its `async-io` backend, connects a Unix socket, shuts one and
//! reads a peer's credentials on the `blocking` crate's thread pool. In
//! `blocking` 1.7.0 an idle pool thread never exits: it wakes every 500 ms
//! for as long as the agent runs, two context switches a second for every
//! thread the pool ever started (smol-rs/blocking#83). `hopsense-core`
//! holds `blocking` below 1.7.0 for it (see its Cargo.toml); this is the
//! test that says when the hold can go.
//!
//! Its own test binary: the pool is one per process, and the library's
//! other tests use zbus too.
#![cfg(target_os = "linux")]

use std::os::unix::net::UnixListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The pool's threads in this process, by the names it gives them.
fn pool_threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .unwrap()
        .flatten()
        .filter(|t| {
            std::fs::read_to_string(t.path().join("comm"))
                .is_ok_and(|name| name.starts_with("blocking-"))
        })
        .count()
}

#[test]
fn a_dbus_connection_leaves_no_pool_thread_waking_twice_a_second() {
    assert_eq!(
        pool_threads(),
        0,
        "the pool had threads before any connection"
    );

    // The most pool threads seen at once, watched from before the
    // connection is made: a pool thread lives at least the pool's idle
    // timeout, so a few milliseconds apart cannot miss one.
    let done = Arc::new(AtomicBool::new(false));
    let most = Arc::new(AtomicUsize::new(0));
    let watcher = {
        let (done, most) = (done.clone(), most.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                most.fetch_max(pool_threads(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(2));
            }
        })
    };

    // A peer on a socket path, reached through an address as the system
    // bus and the session bus are.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bus");
    let listener = UnixListener::bind(&path).unwrap();
    let peer = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let conn = zbus::blocking::connection::Builder::unix_stream(stream)
            .server(zbus::Guid::generate())
            .unwrap()
            .p2p()
            .build()
            .unwrap();
        let question = zbus::blocking::MessageIterator::from(&conn)
            .next()
            .unwrap()
            .unwrap();
        conn.reply(&question.header(), &7u32).unwrap();
    });
    let address = format!("unix:path={}", path.display());
    let conn = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .p2p()
        .build()
        .unwrap();
    let answer: u32 = conn
        .call_method(None::<&str>, "/", Some("io.hopsense.Test"), "Ask", &())
        .unwrap()
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(answer, 7);
    peer.join().unwrap();
    drop(conn);

    // Each pool thread exits 500 ms after its last task; the bound is for
    // a slow machine.
    let t0 = Instant::now();
    while pool_threads() > 0 && t0.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left = pool_threads();
    done.store(true, Ordering::Relaxed);
    watcher.join().unwrap();
    assert!(
        most.load(Ordering::Relaxed) > 0,
        "zbus connected without the pool: the hold on `blocking` may go"
    );
    assert_eq!(
        left,
        0,
        "{left} idle pool threads still waking after {:?}",
        t0.elapsed()
    );
}
