//! Regression guard for `platform::usable_mac`: the agent calls it every tick
//! when checking the gateway's neighbour-cache entry, so it scans the string
//! in place without allocating a `Vec<char>` (2026-12-05).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use hopsense_core::platform::usable_mac;

struct CountingAlloc;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
}

static ALLOCS: AtomicUsize = AtomicUsize::new(0);

fn record() {
    let _ = COUNTING.try_with(|c| {
        if c.get() {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
    });
}

// SAFETY: forwards every operation unchanged to `System`.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record();
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

#[test]
fn usable_mac_makes_no_heap_allocations() {
    // Prime TLS before counting.
    COUNTING.with(|c| c.set(false));
    ALLOCS.store(0, Ordering::SeqCst);

    let cases = [
        ("02:11:22:33:44:55", true),
        ("00:00:00:00:00:00", false),
        ("ff:ff:ff:ff:ff:ff", false),
        ("FF-FF-FF-FF-FF-FF", false),
        ("00:00:ff", true),
        ("fF:Ff", false),
        (":::", false),
        ("", false),
        ("02:éé:00:00:00:01", true),
    ];

    COUNTING.with(|c| c.set(true));
    for (mac, want) in cases {
        assert_eq!(usable_mac(black_box(mac)), want);
    }
    COUNTING.with(|c| c.set(false));

    let got = ALLOCS.load(Ordering::SeqCst);
    assert_eq!(got, 0, "usable_mac made {got} heap allocation(s)");
}
