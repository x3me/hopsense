#!/usr/bin/env python3
"""Generate spec/behavior-spec.json and spec/vectors/*.json from
the Nexthop reference implementation.

Every `expected` value is the return value of the reference function; this
script never does arithmetic of its own. Deterministic: a fixed seed, no
clock anywhere (the reference commit is the spec's provenance), keys
sorted. Regenerate after bumping the pinned reference version, diff, and
write down why any expected value moved.

    python3 tools/gen-vectors.py          # write
    python3 tools/check-vectors.py        # prove the files against the reference
"""

import datetime
import json
import random
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import vectorlib as V  # noqa: E402
from vectorlib import (  # noqa: E402
    Bench, LegState, PingProbe, Series, daemon, leg_state, score)

RNG_SEED = 20260908
FIXTURES = V.REF / "test" / "fixtures"
NOW = 1000000.0          # a fixed "now" for anything that wants one
DAY = 24 * 3600

_files = {}              # name -> (function, notes, cases)


def emit(function, cases, notes=None):
    _files[function] = (function, notes, cases)


def case(name, **inp):
    return {"name": name, "input": inp}


def stateful(name, init, steps):
    return {"name": name, "init": init, "steps": [{"input": s} for s in steps]}


# ------------------------------------------------------------ generators

def stream(rng, n, base, spread, loss=0.0, spike_p=0.0, spike=(30.0, 200.0),
           t0=NOW - 30.0, cadence=0.5, loaded_p=0.0, loaded_add=(20.0, 150.0),
           lost_run=None):
    """A realistic probe stream: [t, rtt_or_None, loaded] triples.

    `lost_run` = (start_index, length) forces a contiguous run of losses.
    """
    out = []
    t = t0
    for i in range(n):
        loaded = rng.random() < loaded_p
        lost = rng.random() < loss
        if lost_run and lost_run[0] <= i < lost_run[0] + lost_run[1]:
            lost = True
        if lost:
            rtt = None
        else:
            v = base + rng.gauss(0.0, spread)
            if rng.random() < spike_p:
                v += rng.uniform(*spike)
            if loaded:
                v += rng.uniform(*loaded_add)
            rtt = round(max(0.1, v), 3)
        out.append([round(t, 3), rtt, loaded])
        t += cadence
    return out


SHAPES = {
    "fibre": dict(base=4.0, spread=0.6),
    "fibre-far": dict(base=14.0, spread=1.2, spike_p=0.03),
    "wifi-lossy": dict(base=6.0, spread=2.5, loss=0.05, spike_p=0.08),
    "cable-evening": dict(base=22.0, spread=6.0, spike_p=0.1, spike=(20.0, 120.0)),
    "satellite": dict(base=610.0, spread=25.0, loss=0.01),
    "mixed-load": dict(base=8.0, spread=1.0, loaded_p=0.4),
    "congested": dict(base=30.0, spread=10.0, loaded_p=0.7, loaded_add=(100.0, 400.0), loss=0.02),
    "dead": dict(base=5.0, spread=0.1, loss=1.0),
    "flaky": dict(base=9.0, spread=1.5, loss=0.3),
}


def fixture_stream(names, flush=False):
    """Real `ping -O -D` output through the reference parser into a Series."""
    s = Series()
    p = PingProbe("192.0.2.1", s, 500)
    for name in names:
        for line in (FIXTURES / name).read_text().splitlines():
            p._consume(line + "\n")
    if flush:
        # What _run_once does when ping exits: outstanding probes are losses.
        for seq, t in p._pending.items():
            s.add(t, None, False)
    return [list(x) for x in s.all()]


def stats_of(samples):
    return V.as_json(Series.stats(samples))


def st(count=60, loss=0.0, p50=20.0, p95=30.0, **kw):
    d = {"count": count, "loss": loss, "p50": p50, "p95": p95}
    d.update(kw)
    return d


# ------------------------------------------------------------- series

def gen_series(rng):
    # nearest_rank
    cases = []
    for n in (1, 2, 3, 4, 5, 7, 8, 10, 11, 20):
        ordered = sorted(round(rng.uniform(1, 50), 3) for _ in range(n))
        for p in (0.5, 0.75, 0.9, 0.95):
            cases.append(case(f"n={n} p={p}", ordered=ordered, p=p))
    cases += [
        case("p=0", ordered=[1.0, 2.0, 3.0], p=0.0),
        case("p=1", ordered=[1.0, 2.0, 3.0], p=1.0),
        case("half rank rounds to even (n=3, p=0.75 -> 1.5 -> 2)", ordered=[1.0, 2.0, 3.0], p=0.75),
        case("half rank rounds to even (n=5, p=0.375 -> 1.5 -> 2)", ordered=[1.0, 2.0, 3.0, 4.0, 5.0], p=0.375),
        case("half rank rounds to even (n=5, p=0.625 -> 2.5 -> 2)", ordered=[1.0, 2.0, 3.0, 4.0, 5.0], p=0.625),
        case("integers", ordered=[3, 9, 27, 81], p=0.95),
    ]
    emit("series.nearest_rank", cases,
         "ordered is sorted ascending and non-empty; index = min(n-1, max(0, round_half_even(p*(n-1))))")

    # stats
    cases = [
        case("fixture ping-replies", samples=fixture_stream(["ping-replies.txt"])),
        case("fixture ping-losses (as parsed, pending not yet expired)",
             samples=fixture_stream(["ping-losses.txt"])),
        case("fixture ping-losses, pending flushed as losses at exit",
             samples=fixture_stream(["ping-losses.txt"], flush=True)),
        case("fixture replies then losses", samples=fixture_stream(
            ["ping-replies.txt", "ping-losses.txt"], flush=True)),
        case("empty", samples=[]),
        case("all lost", samples=[[0, None], [1, None]]),
        case("all lost, loaded tags", samples=[[0, None, True], [1, None, False]]),
        case("10/40 alternation: jitter is IPDV 30, not stdev",
             samples=[[i, 10.0 if i % 2 == 0 else 40.0] for i in range(10)]),
        case("two-element samples read as idle", samples=[[0.0, 10.0], [1.0, 30.0]]),
        case("one sample", samples=[[5.0, 9.125, False]]),
        case("one sample rounds half to even (9.125 -> 9.12)", samples=[[5.0, 9.125, False]]),
        case("two samples, even-count median", samples=[[0.0, 4.0, False], [0.5, 5.0, False]]),
        case("jitter delta on a half (0.125 -> 0.12)",
             samples=[[0.0, 10.0, False], [0.5, 10.125, False]]),
        case("jitter mean on a half (deltas 0.5 and 0.75 -> 0.625 -> 0.62)",
             samples=[[0.0, 10.0, False], [0.5, 10.5, False], [1.0, 11.25, False]]),
        case("p95 on a short window equals max", samples=[[i * 0.5, v, False] for i, v in enumerate([3.0, 3.5, 4.0, 12.0])]),
        case("last is the newest reply, not the newest sample",
             samples=[[0.0, 8.0, False], [0.5, 9.0, False], [1.0, None, False], [1.5, None, False]]),
        case("loss skips a reply in the jitter chain",
             samples=[[0.0, 8.0, False], [0.5, None, False], [1.0, 20.0, False]]),
        case("values not exactly representable (2.675 -> 2.67)", samples=[[0.0, 2.675, False]]),
        case("integer rtts", samples=[[0, 5, False], [1, 7, False], [2, 6, False]]),
        case("loss fraction that does not round (1/3)", samples=[[0, 5.0], [1, None], [2, 6.0]]),
    ]
    idle = [[0.0, 10.0, False], [1.0, None, False]]
    loaded = [[2.0, 40.0, True], [3.0, None, True], [4.0, None, True]]
    cases.append(case("idle half of a split stream", samples=idle))
    cases.append(case("loaded half of a split stream", samples=loaded))
    for shape, kw in SHAPES.items():
        for k in range(5):
            n = rng.choice([1, 2, 5, 12, 40, 60, 120, 240]) if k == 0 else rng.choice([20, 60, 120, 240])
            cadence = rng.choice([0.2, 0.5, 0.5, 1.0])
            cases.append(case(f"random {shape} #{k} n={n} cadence={cadence}",
                              samples=stream(rng, n, cadence=cadence, **kw)))
    emit("series.stats", cases,
         "samples are [t, rtt_ms|null, loaded] in time order; a missing third "
         "element reads as idle. Percentiles, max, jitter and last round to 2 "
         "decimals (half-even); loss is an unrounded fraction; count is the "
         "number of samples including losses.")

    # split_by_load
    cases = [
        case("mixed", samples=[[0.0, 12.0, False], [1.0, 250.0, True]]),
        case("two-element samples", samples=[[0.0, 10.0], [1.0, None]]),
        case("losses per state", samples=[[0.0, 10.0, False], [1.0, None, False],
                                          [2.0, 40.0, True], [3.0, None, True], [4.0, None, True]]),
        case("empty", samples=[]),
        case("random mixed", samples=stream(rng, 30, **SHAPES["mixed-load"])),
    ]
    emit("series.split_by_load", cases, "returns [idle, loaded], each in original order")


# ------------------------------------------------------------- merged

def const_stream(value_fn, interval, span=30.0, offset=0.0, now=NOW):
    s = []
    t, i = now - span + offset, 0
    while t <= now:
        s.append([round(t, 3), value_fn(i), False])
        t += interval
        i += 1
    return s


def gen_merged(rng):
    cases = []
    for iv in (0.2, 0.5, 1.0):
        cases.append(case(f"cadence cannot move the statistics (icmp every {iv} s)",
                          sample_lists=[const_stream(lambda i: 5.0, iv),
                                        const_stream(lambda i: 15.0, 1.0, offset=0.25)]))
    steady_a = const_stream(lambda i: 5.0, 0.5)
    steady_b = const_stream(lambda i: 15.0, 1.0, offset=0.25)
    swinging = const_stream(lambda i: 10.0 if i % 2 else 40.0, 1.0)
    lossy = const_stream(lambda i: None if i % 10 == 0 else 5.0, 0.5)
    cases += [
        case("two steady instruments: no jitter", sample_lists=[steady_a, steady_b]),
        case("a swinging instrument contributes its own IPDV, averaged", sample_lists=[swinging, steady_a]),
        case("loss is the mean of the instruments' loss rates", sample_lists=[lossy, steady_b]),
        case("one instrument is series.stats exactly", sample_lists=[const_stream(lambda i: 5.0 + (i % 3), 0.5)]),
        case("an empty seat does not dilute the other", sample_lists=[const_stream(lambda i: 5.0 + (i % 3), 0.5), []]),
        case("no instruments", sample_lists=[]),
        case("two empty seats", sample_lists=[[], []]),
        case("this line as built: ICMP 3.41 at 500 ms, TCP 4.82 at 1 s",
             sample_lists=[const_stream(lambda i: 3.41, 0.5), const_stream(lambda i: 4.82, 1.0, offset=0.25)]),
        case("one instrument all lost, the other fine",
             sample_lists=[const_stream(lambda i: None, 0.5), steady_b]),
        case("both all lost", sample_lists=[const_stream(lambda i: None, 0.5), const_stream(lambda i: None, 1.0)]),
        case("three instruments", sample_lists=[steady_a, steady_b, swinging]),
        case("newest reply wins `last` across instruments",
             sample_lists=[[[0.0, 5.0, False], [2.0, 6.0, False]], [[1.0, 15.0, False], [1.5, 16.0, False]]]),
        case("weighted rank on a tie of weights (n=2 and n=2)",
             sample_lists=[[[0.0, 1.0, False], [1.0, 2.0, False]], [[0.5, 3.0, False], [1.5, 4.0, False]]]),
        case("weighted rank, unequal counts (n=3 and n=1)",
             sample_lists=[[[0.0, 1.0, False], [1.0, 2.0, False], [2.0, 3.0, False]], [[0.5, 10.0, False]]]),
    ]
    shapes = list(SHAPES.items())
    for k in range(42):
        n_inst = rng.choice([2, 2, 2, 3])
        lists = []
        for j in range(n_inst):
            shape, kw = rng.choice(shapes)
            cadence = rng.choice([0.2, 0.5, 1.0])
            n = int(30 / cadence) + rng.choice([0, 1, -1])
            lists.append(stream(rng, max(1, n), cadence=cadence,
                                t0=NOW - 30 + rng.uniform(0, cadence), **kw))
        cases.append(case(f"random pool #{k} ({n_inst} instruments)", sample_lists=lists))
    emit("merged.merged_stats", cases,
         "sample_lists is one list per seated instrument; empty lists are "
         "dropped; one remaining list is series.stats of it; otherwise the "
         "equal-weight fold (see behavior-spec.json bench.MERGED_STATS).")


# -------------------------------------------------------------- bench

def gen_bench(rng):
    cases = [
        case("clean", stats=st(loss=0.0, p50=20, p95=30)),
        case("lossy", stats=st(loss=0.05, p50=10, p95=12)),
        case("wobbly", stats=st(loss=0.0, p50=20, p95=200)),
        case("slower", stats=st(loss=0.0, p50=60, p95=70)),
        case("too few samples", stats=st(count=Bench.MIN_SAMPLES - 1)),
        case("exactly enough samples", stats=st(count=Bench.MIN_SAMPLES)),
        case("none", stats=None),
        case("empty dict", stats={}),
        case("dead: full loss, no percentiles", stats={"count": 60, "loss": 1.0, "p50": None, "p95": None}),
        case("no p50 and no loss judges nothing", stats={"count": 60, "loss": 0.0, "p50": None, "p95": None}),
        case("p95 missing counts as no spread", stats={"count": 60, "loss": 0.0, "p50": 20.0, "p95": None}),
        case("loss None reads as zero", stats={"count": 60, "loss": None, "p50": 20.0, "p95": 25.0}),
        case("count None", stats={"count": None, "loss": 0.0, "p50": 20.0, "p95": 25.0}),
    ]
    for k in range(12):
        cases.append(case(f"random #{k}", stats=st(count=rng.choice([8, 30, 60, 120]),
                                                   loss=round(rng.choice([0, 0, 0.01, 0.05, 0.2, 0.5]), 3),
                                                   p50=round(rng.uniform(2, 300), 2),
                                                   p95=round(rng.uniform(2, 600), 2))))
    emit("bench.penalty", cases)

    POOL = [["icmp-a", "icmp", "1.1.1.1"], ["tcp-a", "tcp", "1.1.1.1:443"],
            ["tcp-b", "tcp", "cf:443"], ["tcp-c", "tcp", "google:443"]]
    dead = st(loss=1.0, p50=None, p95=None)
    R = Bench.RESELECT_EVERY_S
    cases = [
        stateful("first two start seated; a no-op evaluation", {"pool": POOL},
                 [{"now": 1000.0, "stats_by_key": {}}]),
        stateful("dead seat is replaced immediately", {"pool": POOL}, [
            {"now": 1000.0, "stats_by_key": {"icmp-a": st(), "tcp-a": dead,
                                             "tcp-b": st(p50=25, p95=35), "tcp-c": st(p50=40, p95=60)}}]),
        stateful("no churn during a full outage", {"pool": POOL}, [
            {"now": 1000.0, "stats_by_key": {k: dict(dead) for k in ("icmp-a", "tcp-a", "tcp-b", "tcp-c")}}]),
        stateful("challenger needs two consecutive clear wins", {"pool": POOL}, [
            {"now": 1000.0, "stats_by_key": {"icmp-a": st(p50=10, p95=14), "tcp-a": st(p50=100, p95=160),
                                             "tcp-b": st(p50=20, p95=24), "tcp-c": st(p50=90, p95=150)}},
            {"now": 1000.0 + R, "stats_by_key": {"icmp-a": st(p50=10, p95=14), "tcp-a": st(p50=100, p95=160),
                                                 "tcp-b": st(p50=20, p95=24), "tcp-c": st(p50=90, p95=150)}}]),
        stateful("a win streak broken starts over", {"pool": POOL}, [
            {"now": 1000.0, "stats_by_key": {"icmp-a": st(p50=10, p95=14), "tcp-a": st(p50=100, p95=160),
                                             "tcp-b": st(p50=20, p95=24), "tcp-c": st(p50=90, p95=150)}},
            {"now": 1300.0, "stats_by_key": {"icmp-a": st(p50=10, p95=14), "tcp-a": st(p50=19, p95=24),
                                             "tcp-b": st(p50=20, p95=24), "tcp-c": st(p50=90, p95=150)}},
            {"now": 1600.0, "stats_by_key": {"icmp-a": st(p50=10, p95=14), "tcp-a": st(p50=100, p95=160),
                                             "tcp-b": st(p50=20, p95=24), "tcp-c": st(p50=90, p95=150)}}]),
        stateful("flapping instrument is quarantined and cannot be promoted over a corpse", {"pool": POOL}, [
            {"op": "seat", "key": "tcp-b", "now": 1000.0, "active": True},
            {"op": "seat", "key": "tcp-b", "now": 1060.0, "active": False},
            {"op": "seat", "key": "tcp-b", "now": 1120.0, "active": True},
            {"op": "seat", "key": "tcp-b", "now": 1180.0, "active": False},
            {"now": 1240.0, "stats_by_key": {"icmp-a": st(), "tcp-a": dead,
                                             "tcp-b": st(p50=5, p95=6), "tcp-c": st(p50=40, p95=60)}}]),
        stateful("re-ranking is rate limited: a second evaluation inside RESELECT_EVERY_S only replaces corpses", {"pool": POOL}, [
            {"now": 1000.0, "stats_by_key": {"icmp-a": st(p50=10, p95=14), "tcp-a": st(p50=100, p95=160),
                                             "tcp-b": st(p50=20, p95=24), "tcp-c": st(p50=90, p95=150)}},
            {"now": 1060.0, "stats_by_key": {"icmp-a": st(p50=10, p95=14), "tcp-a": st(p50=100, p95=160),
                                             "tcp-b": st(p50=20, p95=24), "tcp-c": st(p50=90, p95=150)}},
            {"now": 1120.0, "stats_by_key": {"icmp-a": st(p50=10, p95=14), "tcp-a": dead,
                                             "tcp-b": st(p50=20, p95=24), "tcp-c": st(p50=90, p95=150)}}]),
        stateful("a seat with too few samples cannot be judged and is not replaced", {"pool": POOL}, [
            {"now": 1000.0, "stats_by_key": {"icmp-a": st(count=3), "tcp-a": st(count=2),
                                             "tcp-b": st(p50=5, p95=6), "tcp-c": st(p50=40, p95=60)}},
            {"now": 1000.0 + R, "stats_by_key": {"icmp-a": st(count=3), "tcp-a": st(count=2),
                                                 "tcp-b": st(p50=5, p95=6), "tcp-c": st(p50=40, p95=60)}}]),
        stateful("quarantine expires after QUARANTINE_S", {"pool": POOL}, [
            {"op": "seat", "key": "tcp-b", "now": 1000.0, "active": True},
            {"op": "seat", "key": "tcp-b", "now": 1060.0, "active": False},
            {"op": "seat", "key": "tcp-b", "now": 1120.0, "active": True},
            {"op": "seat", "key": "tcp-b", "now": 1180.0, "active": False},
            {"now": 1180.0 + Bench.QUARANTINE_S - 1, "stats_by_key": {"icmp-a": st(), "tcp-a": dead,
                                                                       "tcp-b": st(p50=5, p95=6), "tcp-c": st(p50=40, p95=60)}},
            {"now": 1180.0 + Bench.QUARANTINE_S + 1, "stats_by_key": {"icmp-a": st(), "tcp-a": dead,
                                                                       "tcp-b": st(p50=5, p95=6), "tcp-c": st(p50=40, p95=60)}}]),
        # bench-noise-v1 (spec/reference-patches/): a standby judged
        # on a tenth of the seat's samples may not win on a lucky tail, and a
        # seat that got worse still loses as fast as before.
        stateful("a standby's lucky small sample does not unseat a steady seat", {"pool": POOL}, [
            {"now": 1000.0, "stats_by_key": {"icmp-a": st(count=300, p50=10, p95=12, max=20), "tcp-a": st(count=300, p50=12, p95=16, max=40),
                                             "tcp-b": st(count=30, p50=30, p95=40, max=60), "tcp-c": st(count=30, p50=11, p95=12, max=30)}},
            {"now": 1000.0 + R, "stats_by_key": {"icmp-a": st(count=300, p50=10, p95=12, max=20), "tcp-a": st(count=300, p50=12, p95=16, max=40),
                                                 "tcp-b": st(count=30, p50=30, p95=40, max=60), "tcp-c": st(count=30, p50=11, p95=12, max=30)}}]),
        stateful("a lossy seat is still replaced by a clean standby", {"pool": POOL}, [
            {"now": 1000.0, "stats_by_key": {"icmp-a": st(count=300, p50=10, p95=12, max=20), "tcp-a": st(count=300, loss=0.02, p50=12, p95=16, max=40),
                                             "tcp-b": st(count=30, p50=30, p95=40, max=60), "tcp-c": st(count=30, p50=13, p95=16, max=25)}},
            {"now": 1000.0 + R, "stats_by_key": {"icmp-a": st(count=300, p50=10, p95=12, max=20), "tcp-a": st(count=300, loss=0.02, p50=12, p95=16, max=40),
                                                 "tcp-b": st(count=30, p50=30, p95=40, max=60), "tcp-c": st(count=30, p50=13, p95=16, max=25)}}]),
        stateful("a seat that slows down is replaced as fast as before", {"pool": POOL}, [
            {"now": 1000.0, "stats_by_key": {"icmp-a": st(count=300, p50=10, p95=12, max=20), "tcp-a": st(count=300, p50=25, p95=31, max=40),
                                             "tcp-b": st(count=30, p50=30, p95=40, max=60), "tcp-c": st(count=30, p50=5, p95=11, max=14)}},
            {"now": 1000.0 + R, "stats_by_key": {"icmp-a": st(count=300, p50=10, p95=12, max=20), "tcp-a": st(count=300, p50=25, p95=31, max=40),
                                                 "tcp-b": st(count=30, p50=30, p95=40, max=60), "tcp-c": st(count=30, p50=5, p95=11, max=14)}}]),
        stateful("a seat that turns jittery is still replaced", {"pool": POOL}, [
            {"now": 1000.0, "stats_by_key": {"icmp-a": st(count=300, p50=10, p95=12, max=20), "tcp-a": st(count=300, p50=10, p95=60, max=90),
                                             "tcp-b": st(count=30, p50=30, p95=40, max=60), "tcp-c": st(count=30, p50=10, p95=16, max=25)}},
            {"now": 1000.0 + R, "stats_by_key": {"icmp-a": st(count=300, p50=10, p95=12, max=20), "tcp-a": st(count=300, p50=10, p95=60, max=90),
                                                 "tcp-b": st(count=30, p50=30, p95=40, max=60), "tcp-c": st(count=30, p50=10, p95=16, max=25)}}]),
        stateful("a quarantined seat defends without the margin", {"pool": POOL}, [
            {"op": "seat", "key": "tcp-a", "now": 1000.0, "active": False},
            {"op": "seat", "key": "tcp-a", "now": 1060.0, "active": True},
            {"op": "seat", "key": "tcp-a", "now": 1120.0, "active": False},
            {"op": "seat", "key": "tcp-a", "now": 1180.0, "active": True},
            {"now": 1240.0, "stats_by_key": {"icmp-a": st(count=300, p50=10, p95=12), "tcp-a": st(count=300, p50=20, p95=28),
                                             "tcp-b": st(count=300, p50=40, p95=60), "tcp-c": st(count=300, p50=20, p95=26.4)}},
            {"now": 1240.0 + R, "stats_by_key": {"icmp-a": st(count=300, p50=10, p95=12), "tcp-a": st(count=300, p50=20, p95=28),
                                                 "tcp-b": st(count=300, p50=40, p95=60), "tcp-c": st(count=300, p50=20, p95=26.4)}}]),
    ]
    # A long seeded day: 40 evaluations a minute apart with drifting stats.
    keys = [p[0] for p in POOL]
    base = {k: rng.uniform(5, 40) for k in keys}
    steps = []
    for i in range(40):
        now = 1000.0 + i * 60.0
        sb = {}
        for k in keys:
            if rng.random() < 0.08:
                sb[k] = dict(dead)
                continue
            drift = rng.gauss(0, 4)
            p50 = round(max(1.0, base[k] + drift), 2)
            sb[k] = st(count=rng.choice([8, 30, 60]), loss=round(rng.choice([0, 0, 0, 0.01, 0.05, 0.3]), 3),
                       p50=p50, p95=round(p50 + rng.uniform(0, 60), 2))
        steps.append({"now": now, "stats_by_key": sb})
    cases.append(stateful("seeded 40-minute run with drifting instruments", {"pool": POOL}, steps))
    emit("bench.evaluate", cases,
         "init.pool is the ordered [key, kind, target] list; the first "
         "ACTIVE_N start seated. A step is either {op: evaluate, now, "
         "stats_by_key} or {op: seat, key, now, active} (the internal seat "
         "operation). expected.changes is SORTED (the reference's order is "
         "not part of the contract); quarantined lists keys whose "
         "quarantined_until > now.")


# ---------------------------------------------------------------- leg

def gen_leg(rng):
    now = 1000.0
    S = daemon.LEG_STALE_S
    cases = [
        case("empty", samples=[], now=now),
        case("stale stream is unknown", samples=[[now - S - 1, None, False]], now=now),
        case("exactly at the stale limit is still fresh", samples=[[now - S, None, False]], now=now),
        case("reply at the head", samples=[[now - 1.0, None, False], [now - 0.5, 8.0, False]], now=now),
        case("trailing run measured from its first loss",
             samples=[[now - 3.0, 7.0, False], [now - 2.5, None, False], [now - 2.0, None, False],
                      [now - 1.5, None, False], [now - 1.0, None, False]], now=now),
        case("merged stream ends the run on any instrument's reply",
             samples=[[now - 1.5, None, False], [now - 1.0, None, False], [now - 0.5, None, False],
                      [now - 0.2, 21.0, False]], now=now),
        case("all lost from the start", samples=[[now - 2.0, None, False], [now - 1.5, None, False]], now=now),
        case("single lost sample", samples=[[now - 0.5, None, False]], now=now),
        case("single reply", samples=[[now - 0.5, 3.0, False]], now=now),
        case("two-element samples", samples=[[now - 1.0, 5.0], [now - 0.5, None]], now=now),
    ]
    for k in range(12):
        n = rng.choice([5, 12, 24])
        run = rng.choice([None, (n - 3, 3), (n - 8, 8), (0, n)])
        samples = stream(rng, n, t0=now - n * 0.5, cadence=0.5, lost_run=run, **SHAPES["wifi-lossy"])
        cases.append(case(f"random #{k} n={n} lost_run={run}", samples=samples, now=now))
    emit("leg.leg_state", cases,
         "expected is null (empty or stale stream) or {ok, ts, run_since, lost}")

    def run_losses(n, cadence=0.5, t0=1000.0):
        steps = []
        for i in range(n):
            t = t0 + i * cadence
            steps.append({"state": {"ok": False, "ts": t, "run_since": t0, "lost": i + 1}, "now": t})
        t = t0 + n * cadence
        steps.append({"state": {"ok": True, "ts": t, "run_since": None, "lost": 0}, "now": t})
        return steps

    cases = []
    for n in (1, 2, 3, 4, 8, 9, 12):
        cases.append(stateful(f"{n} losses at 500 ms then a reply", {}, run_losses(n)))
    ticks = []
    t0 = 1000.0
    for k in range(15):
        t = t0 + k * 0.1
        ticks.append({"state": {"ok": False, "ts": t, "run_since": t0, "lost": 1 + k // 5}, "now": t})
    ticks.append({"state": {"ok": True, "ts": t0 + 1.5, "run_since": None, "lost": 0}, "now": t0 + 1.5})
    cases.append(stateful("thresholds are seconds, not ticks (5x tick rate)", {}, ticks))
    cases.append(stateful("one lost probe is never an event at any cadence", {}, [
        {"state": {"ok": False, "ts": t0, "run_since": t0, "lost": 1}, "now": t0 + 4.5},
        {"state": {"ok": False, "ts": t0 + 5.0, "run_since": t0, "lost": 2}, "now": t0 + 5.0},
        {"state": {"ok": True, "ts": t0 + 10.0, "run_since": None, "lost": 0}, "now": t0 + 10.0}]))
    # Stream-driven: leg_state computed here, the watch sees its output.
    stream_ = [[t0 - 0.5, 6.0, False]]
    steps = []
    for k in range(4):
        stream_.append([t0 + k * 0.5, None, False])
        stt = leg_state(stream_, t0 + k * 0.5)
        steps.append({"state": V.as_json(stt), "now": t0 + k * 0.5})
    stream_.append([t0 + 2.0, 6.5, False])
    steps.append({"state": V.as_json(leg_state(stream_, t0 + 2.0)), "now": t0 + 2.0})
    cases.append(stateful("a two-second blip seen end to end", {}, steps))
    cases.append(stateful("an earlier run start is kept when a later state reports a later one", {}, [
        {"state": {"ok": False, "ts": t0 + 1.0, "run_since": t0, "lost": 3}, "now": t0 + 1.0},
        {"state": {"ok": False, "ts": t0 + 1.5, "run_since": t0 + 0.5, "lost": 2}, "now": t0 + 1.5},
        {"state": {"ok": False, "ts": t0 + 4.0, "run_since": t0 + 0.5, "lost": 7}, "now": t0 + 4.0},
        {"state": {"ok": True, "ts": t0 + 4.5, "run_since": None, "lost": 0}, "now": t0 + 4.5}]))
    cases.append(stateful("down then a second outage without a reply in between stays down", {}, [
        {"state": {"ok": False, "ts": t0 + 4.0, "run_since": t0, "lost": 9}, "now": t0 + 4.0},
        {"state": {"ok": False, "ts": t0 + 60.0, "run_since": t0, "lost": 121}, "now": t0 + 60.0},
        {"state": {"ok": True, "ts": t0 + 61.0, "run_since": None, "lost": 0}, "now": t0 + 61.0},
        {"state": {"ok": True, "ts": t0 + 61.5, "run_since": None, "lost": 0}, "now": t0 + 61.5}]))
    for k in range(6):
        n = rng.choice([30, 60])
        run = rng.choice([(5, 2), (5, 3), (5, 7), (5, 9), (5, 15), (0, n)])
        samples = stream(rng, n, t0=t0, cadence=0.5, lost_run=run, **SHAPES["fibre"])
        steps = []
        for i in range(1, n + 1):
            stt = leg_state(samples[:i], samples[i - 1][0])
            if stt is None:
                continue
            steps.append({"state": V.as_json(stt), "now": samples[i - 1][0]})
        cases.append(stateful(f"random stream #{k} n={n} lost_run={run}", {}, steps))
    emit("leg.leg_watch", cases,
         "one LegWatch per case; each step feeds a LegState and a clock; "
         "expected is {move, down_since, run_since, lost, blip} after the step "
         "(blip is [began, ended] or null and is NOT consumed between steps).")

    N = daemon.NOTIFY_AFTER_S
    cases = []
    for leg in ("wan", "local"):
        t = 1000.0
        cases += [
            stateful(f"{leg}: quiet when something beyond still answers", {"leg": leg}, [
                {"op": "down", "now": t, "beyond_ok": True},
                {"op": "tick", "now": t + 2, "beyond_ok": True},
                {"op": "up", "now": t + 30}]),
            stateful(f"{leg}: outage when nothing answers, alarmed once it lasts, recovered once", {"leg": leg}, [
                {"op": "down", "now": t, "beyond_ok": False},
                {"op": "tick", "now": t + 1, "beyond_ok": False},
                {"op": "tick", "now": t + N + 0.1, "beyond_ok": False},
                {"op": "tick", "now": t + N + 1, "beyond_ok": False},
                {"op": "tick", "now": t + N + 2, "beyond_ok": False},
                {"op": "up", "now": t + 30}]),
            stateful(f"{leg}: a brief outage is logged and never alarms", {"leg": leg}, [
                {"op": "down", "now": t, "beyond_ok": False},
                {"op": "tick", "now": t + 1, "beyond_ok": False},
                {"op": "up", "now": t + 2}]),
            stateful(f"{leg}: escalates when the rest stop too, and steps back when they answer", {"leg": leg}, [
                {"op": "down", "now": t, "beyond_ok": True},
                {"op": "tick", "now": t + 2, "beyond_ok": True},
                {"op": "tick", "now": t + 5, "beyond_ok": False},
                {"op": "tick", "now": t + 5 + N + 0.1, "beyond_ok": False},
                {"op": "tick", "now": t + 40, "beyond_ok": True},
                {"op": "up", "now": t + 60}]),
            stateful(f"{leg}: onset carried in the row via since", {"leg": leg}, [
                {"op": "down", "now": t, "beyond_ok": False, "since": t - daemon.OUTAGE_AFTER_S},
                {"op": "up", "now": t + 12.4}]),
            stateful(f"{leg}: quiet with onset, then recovery, then a real outage", {"leg": leg}, [
                {"op": "down", "now": t, "beyond_ok": True, "since": t - 4.0},
                {"op": "up", "now": t + 30},
                {"op": "down", "now": t + 200, "beyond_ok": False, "since": t + 196.5},
                {"op": "tick", "now": t + 200 + N + 0.1, "beyond_ok": False},
                {"op": "up", "now": t + 230}]),
            # The flicker (2026-09-23, quiet-escalation-v1): the router
            # refuses pings and something beyond answers every few seconds,
            # so `beyond_ok` alternates with the liveness window. Escalating
            # on the first false tick opened a new event row on every flip;
            # a silence shorter than OUTAGE_AFTER_S never escalates.
            stateful(f"{leg}: a quiet leg is not escalated by a flicker beyond it", {"leg": leg}, [
                {"op": "down", "now": t, "beyond_ok": True},
                {"op": "tick", "now": t + 2, "beyond_ok": False},
                {"op": "tick", "now": t + 4, "beyond_ok": True},
                {"op": "tick", "now": t + 6, "beyond_ok": False},
                {"op": "tick", "now": t + 8, "beyond_ok": True},
                {"op": "tick", "now": t + 10, "beyond_ok": False},
                {"op": "tick", "now": t + 12, "beyond_ok": True},
                {"op": "up", "now": t + 30}]),
            # The stale timer (2026-10-14, quiet-escalation-reset-v1): an
            # outage's silence beyond outlived its row, and a quiet row
            # hours later escalated on its first silent tick, closed before
            # it opened, with the outage dated from the old silence. Each
            # row times its own.
            stateful(f"{leg}: a quiet row times its own silence, not an earlier row's", {"leg": leg}, [
                {"op": "down", "now": t, "beyond_ok": False, "since": t - 4.0},
                {"op": "tick", "now": t + 1, "beyond_ok": False},
                {"op": "up", "now": t + 30},
                {"op": "down", "now": t + 3600, "beyond_ok": True, "since": t + 3595.0},
                {"op": "tick", "now": t + 3601, "beyond_ok": False},
                {"op": "tick", "now": t + 3601 + daemon.OUTAGE_AFTER_S, "beyond_ok": False},
                {"op": "up", "now": t + 3630}]),
            stateful(f"{leg}: up without a down is a no-op", {"leg": leg}, [
                {"op": "up", "now": t},
                {"op": "tick", "now": t + 1, "beyond_ok": False}]),
        ]
    emit("leg.arbiter", cases,
         "init.leg selects WanEventArbiter or LocalEventArbiter (they differ "
         "only in kind/detail/notification texts, see behavior-spec.json "
         "leg). Steps are {op: down, now, beyond_ok, since?} / {op: tick, now, "
         "beyond_ok} / {op: up, now}. expected.calls lists the store and "
         "notify calls made during that step, in order, with args as passed "
         "(open_event: [ts, kind, severity, leg, detail] returning 1, 2, 3, …; "
         "close_event: [event_id, ended_ts]; notify: [summary, body, urgent]).")


# -------------------------------------------------------------- score

def gen_score(rng):
    cases = [case(f"p75={p}", p75_ms=p) for p in (0.0, 5.0, 15.0, 40.0, 66.0, 66.6, 66.7, 67.0, 100.0, 600.0, 1500.0)]
    cases.append(case("negative reads as zero", p75_ms=-5.0))
    emit("score.loss_cost_ms", cases)

    TOTAL = {"count": 500, "p50": 8.1, "p75": 10.4, "p95": 14.4, "max": 26.0, "loss": 0.0, "jitter": 2.3, "last": 8.0}
    DEAD = {"count": 60, "p50": None, "p75": None, "p95": None, "max": None, "loss": 1.0, "jitter": None}
    cases = [
        case("clean", stats={"count": 100, "loss": 0.0, "p75": 10.0, "jitter": 1.0}),
        case("2% loss", stats={"count": 100, "loss": 0.02, "p75": 10.0, "jitter": 1.0}),
        case("fibre with 1% loss", stats={"count": 100, "p75": 15.0, "jitter": 3.0, "loss": 0.01}),
        case("satellite with 1% loss", stats={"count": 100, "p75": 600.0, "jitter": 30.0, "loss": 0.01}),
        case("all lost is the scoring sentinel", stats=DEAD),
        case("no p75 with partial loss is unknown", stats={"count": 60, "p75": None, "loss": 0.5}),
        case("no p75 with loss None is unknown", stats={"count": 60, "p75": None, "loss": None}),
        case("empty stats", stats={}),
        case("none", stats=None),
        case("count zero", stats={"count": 0, "p75": 5.0}),
        case("count missing but p75 present reads as count 0", stats={"p75": 5.0, "loss": 0.0}),
        case("jitter None reads as zero", stats={"count": 10, "p75": 5.0, "jitter": None, "loss": 0.0}),
        case("loss None reads as zero", stats={"count": 10, "p75": 5.0, "jitter": 1.0, "loss": None}),
        case("rounds to a tenth, half-even (10 + 1.5*0.03 = 10.045 -> 10.0)", stats={"count": 10, "p75": 10.0, "jitter": 0.03, "loss": 0.0}),
        case("rounds to a tenth (0.25 -> 0.2)", stats={"count": 10, "p75": 0.25, "jitter": 0.0, "loss": 0.0}),
        case("rounds to a tenth from the exact binary value (0.35 is below the half -> 0.3)", stats={"count": 10, "p75": 0.35, "jitter": 0.0, "loss": 0.0}),
        case("signed difference: p75 4", stats=dict(TOTAL, p75=4.0)),
        case("signed difference: p75 40", stats=dict(TOTAL, p75=40.0)),
        case("this line as built (merged 3.41/4.82)", stats={"count": 90, "loss": 0.0, "p50": 4.82, "p75": 4.82, "p95": 4.82, "jitter": 0.0}),
    ]
    for shape, kw in SHAPES.items():
        for k in range(5):
            s = stream(rng, rng.choice([20, 60, 120]), **kw)
            cases.append(case(f"random {shape} #{k}", stats=stats_of(s)))
    emit("score.lag_ms", cases)
    # The same inputs through measured_lag (spec 1.2.1): lag_ms wherever a
    # reply stands behind it, None where the anchor would have been.
    emit("score.measured_lag", list(cases),
         "lag_ms for anything shown, stored or compared, never the scoring "
         "anchor: None when stats is empty or p75 is None (every sample "
         "lost), otherwise exactly lag_ms.")

    cases = [
        case("lossy range reads forwards", stats={"count": 500, "p50": 3.5, "p75": 4.0, "p95": 18.0, "max": 26.0, "loss": 1.0, "jitter": 4.8}),
        case("no samples", stats={"count": 0}),
        case("all lost shows nothing rather than the anchor", stats=DEAD),
        case("partial loss still reports a band", stats={"count": 500, "p50": 5.0, "p75": 6.0, "p95": 20.0, "max": 30.0, "loss": 0.4, "jitter": 1.0}),
        case("p95 missing floors at typical", stats={"count": 20, "p50": 5.0, "p75": 6.0, "p95": None, "loss": 0.0, "jitter": 1.0}),
        case("p50 missing", stats={"count": 20, "p50": None, "p75": 6.0, "p95": 9.0, "loss": 0.0, "jitter": 1.0}),
        case("none", stats=None),
    ]
    base = {"count": 500, "p50": 5.0, "p75": 5.0, "p95": 5.0, "max": 5.0, "jitter": 0.0}
    for loss in (0.0, 0.01, 0.35, 1.0):
        cases.append(case(f"degenerate window, loss {loss}", stats=dict(base, loss=loss)))
    for shape, kw in SHAPES.items():
        for k in range(2):
            cases.append(case(f"random {shape} #{k}", stats=stats_of(stream(rng, 60, **kw))))
    emit("score.lag_band", cases)

    cases = [case("None", lag=None)]
    for x, _ in score.LAG_ANCHORS:
        cases.append(case(f"anchor {x}", lag=float(x)))
    for lag in (0.0, 5.0, 15.0, 27.5, 47.5, 80.0, 150.0, 300.0, 600.0, 1150.0, 1500.0, 2000.0, 12.5, 17.25):
        cases.append(case(f"lag {lag}", lag=lag))
    emit("score.responsiveness", cases)

    W = score.RELIABILITY_WINDOW_S
    FLOOR = score.RELIABILITY_MIN_WATCHED_S

    def rel(name, outage_fraction, disruptions, disruption_fraction, window_s):
        return case(name, outage_fraction=outage_fraction, disruptions=disruptions,
                    disruption_fraction=disruption_fraction, window_s=window_s)

    cases = [
        rel("ten-minute outage", 600 / DAY, 0, 0.0, W),
        rel("three blips totalling 45 s", 0.0, 3, 45 / DAY, W),
        rel("one hour down", 3600 / DAY, 0, 0.0, W),
        rel("six hours down", 6 * 3600 / DAY, 0, 0.0, W),
        rel("seventeen blips", 0.0, 17, 17 * 30 / DAY, W),
        rel("one 300 s blip", 0.0, 1, 300 / DAY, W),
        rel("ten blips totalling 300 s", 0.0, 10, 300 / DAY, W),
        rel("fully down", 1.0, 0, 0.0, W),
        rel("clean", 0.0, 0, 0.0, W),
        rel("fraction above one clamps", 1.5, 0, 0.0, W),
        rel("negative inputs clamp", -0.1, -3, -0.2, W),
        rel("one-hour window, 10 min down", 600 / 3600, 0, 0.0, 3600.0),
        rel("one-hour window, one blip of 30 s", 0.0, 1, 30 / 3600, 3600.0),
        rel("window None is the whole day", 0.0, 1, 30 / DAY, None),
        rel("penalty cap reached", 0.0, 200, 0.5, W),
        # 1.2.0: charged against the time actually watched (Nexthop 0.2.43).
        rel("a window one second short of the floor is withheld", 0.0, 0, 0.0, FLOOR - 1),
        rel("a window of nothing watched is withheld, not perfect", 0.0, 5, 0.0, 0),
        rel("a window of exactly the floor is scored", 0.0, 0, 0.0, FLOOR),
        rel("the thinnest scored window: 36 s down is one point", 36 / FLOOR, 0, 0.0, FLOOR),
        rel("half an hour down in six hours watched is a twelfth", 1800 / (6 * 3600), 0, 0.0, 6 * 3600.0),
        rel("the same half hour against a day nobody watched", 1800 / DAY, 0, 0.0, W),
        rel("a blip in two hours watched carries its recovery", 0.0, 1, 20 / 7200, 7200.0),
    ]
    # The window follows the case number, not the generator: one more draw
    # here would reshuffle every random case generated after reliability.
    windows = [W, W, 3600.0, 5400.0, 6 * 3600.0, 3599.0]
    for k in range(10):
        cases.append(rel(f"random #{k}", round(rng.choice([0, 0, rng.uniform(0, 0.05)]), 6),
                         rng.choice([0, 1, 2, 5, 12]), round(rng.uniform(0, 0.01), 6),
                         windows[k % len(windows)]))
    emit("score.reliability", cases)

    cases = [case("down None", down_mbps=None, up_mbps=50.0),
             case("up None", down_mbps=100.0, up_mbps=None),
             case("both", down_mbps=100.0, up_mbps=100.0)]
    for d, _ in score.SPEED_ABS_DOWN:
        cases.append(case(f"down anchor {d}, up 10", down_mbps=float(d), up_mbps=10.0))
    for u, _ in score.SPEED_ABS_UP:
        cases.append(case(f"down 100, up anchor {u}", down_mbps=100.0, up_mbps=float(u)))
    for d, u in ((230, 100), (10, 2), (900, 200), (500, 100), (37.5, 7.5), (1000, 1000), (0, 0), (2.5, 1.0)):
        cases.append(case(f"down {d} up {u}", down_mbps=d, up_mbps=u))
    emit("score.speed_absolute", cases)

    cases = [
        case("one sample", down_mbps=63.4, samples=1, peak_down=None),
        case("two samples", down_mbps=63.4, samples=2, peak_down=None),
        case("contradicted by a peak", down_mbps=63.4, samples=3, peak_down=251.4),
        case("peak within reason", down_mbps=200.0, samples=3, peak_down=251.4),
        case("peak exactly at the ratio", down_mbps=100.0, samples=3, peak_down=200.0),
        case("peak just under the ratio", down_mbps=100.0, samples=3, peak_down=199.9),
        case("nothing measured", down_mbps=None, samples=9, peak_down=None),
        case("peak zero reads as none", down_mbps=50.0, samples=3, peak_down=0),
    ]
    emit("score.speed_scored", cases)

    cases = [
        case("ordinary variance", down_mbps=200, baseline_down=300),
        case("real drop", down_mbps=60, baseline_down=300),
        case("no baseline", down_mbps=60, baseline_down=None),
        case("baseline zero", down_mbps=60, baseline_down=0),
        case("down None", down_mbps=None, baseline_down=300),
        case("at the threshold", down_mbps=60.0, baseline_down=100.0),
        case("just under the threshold", down_mbps=59.9, baseline_down=100.0),
        case("zero download", down_mbps=0.0, baseline_down=100.0),
        case("faster than baseline", down_mbps=400, baseline_down=300),
        case("half", down_mbps=50.0, baseline_down=100.0),
    ]
    emit("score.degradation_penalty", cases)

    cases = [
        case("plan basis, full download, no upload", down_mbps=450, up_mbps=0.1, plan_down=450, plan_up=50, baseline_down=None),
        case("absolute basis 230/100", down_mbps=230, up_mbps=100, plan_down=0, plan_up=0, baseline_down=None),
        case("absolute basis 10/2", down_mbps=10, up_mbps=2, plan_down=0, plan_up=0, baseline_down=None),
        case("absolute basis 900/200", down_mbps=900, up_mbps=200, plan_down=0, plan_up=0, baseline_down=None),
        case("plan basis 412/48 of 450/50", down_mbps=412, up_mbps=48, plan_down=450, plan_up=50, baseline_down=None),
        case("absolute 412/48 for comparison", down_mbps=412, up_mbps=48, plan_down=0, plan_up=0, baseline_down=None),
        case("plan down only", down_mbps=412, up_mbps=48, plan_down=450, plan_up=0, baseline_down=None),
        case("plan with up None", down_mbps=412, up_mbps=None, plan_down=450, plan_up=50, baseline_down=None),
        case("plan overshoot", down_mbps=600, up_mbps=80, plan_down=450, plan_up=50, baseline_down=None),
        case("degraded against baseline", down_mbps=60, up_mbps=10, plan_down=0, plan_up=0, baseline_down=300),
        case("penalty floors at zero", down_mbps=1, up_mbps=0.5, plan_down=0, plan_up=0, baseline_down=1000),
        case("down None", down_mbps=None, up_mbps=10, plan_down=0, plan_up=0, baseline_down=300),
        case("plan basis ignores baseline", down_mbps=60, up_mbps=10, plan_down=100, plan_up=10, baseline_down=300),
        case("the slow cafe: 30/10, no baseline", down_mbps=30, up_mbps=10, plan_down=0, plan_up=0, baseline_down=None),
        case("median of checks: 220/90 against baseline 240", down_mbps=220, up_mbps=90, plan_down=0, plan_up=0, baseline_down=240),
    ]
    emit("score.speed", cases)

    cases = [
        case("90/100/None", resp=90.0, rel=100.0, spd=None),
        case("all None", resp=None, rel=None, spd=None),
        case("single component", resp=None, rel=73.0, spd=None),
        case("broken calls, fast line", resp=40.0, rel=100.0, spd=95.0),
        case("all healthy", resp=96.0, rel=100.0, spd=94.0),
        case("three-way tie", resp=70.0, rel=70.0, spd=70.0),
        case("two-way tie at the bottom", resp=70.0, rel=70.0, spd=90.0),
        case("pinned by an untrusted speed", resp=97.3, rel=97.0, spd=42.4),
        case("speed left out", resp=97.3, rel=97.0, spd=None),
        case("100/100/None", resp=100.0, rel=100.0, spd=None),
        case("single component on a half rounds to even (87.5 -> 88)", resp=None, rel=None, spd=87.5),
        case("single component on a half rounds to even (86.5 -> 86)", resp=None, rel=86.5, spd=None),
        case("weighted result on a half (worst 50, rest 100 -> 54.0)", resp=50.0, rel=100.0, spd=100.0),
        case("worst zero", resp=0.0, rel=100.0, spd=100.0),
        case("integers", resp=80, rel=90, spd=70),
        case("mixed None in the middle", resp=88.2, rel=None, spd=91.7),
        # Exact .5 ties where the rest weight's last bit decides the
        # rounding. The reference computes 1 - 0.92 at run time
        # (0.07999999999999996); Go folded the constant exactly to 0.08 and
        # rounded these the other way, so the sink's index read one point
        # above the agent's (2026-09-23).
        case("rest weight at a tie (50.1 / 55.1)", resp=50.1, rel=55.1, spd=None),
        case("rest weight at a tie (50.3 / 65.3)", resp=50.3, rel=65.3, spd=None),
        case("rest weight at a tie (27.6 / 28.6 / 49.1)", resp=27.6, rel=28.6, spd=49.1),
    ]
    for k in range(8):
        cases.append(case(f"random #{k}", resp=round(rng.uniform(0, 100), 1),
                          rel=round(rng.uniform(50, 100), 1), spd=rng.choice([None, round(rng.uniform(0, 100), 1)])))
    emit("score.index", cases)

    cases = [case(f"state {s}", state=s) for s in ("local-down", "wan-down", "tunnel-down", "online", "degraded", "captive", "gateway-quiet", "icmp-quiet", "no-daemon", "")]
    cases.append(case("None state", state=None))
    emit("score.scored_now", cases)

    cases = [case(f"score {s}", score=s) for s in (94, 90, 89.9, 85, 80, 79.9, 74, 70, 69.9, 55, 50, 49.9, 10, 0, -1, 100, 100.5)]
    cases.append(case("None", score=None))
    emit("score.band", cases)

    slow_gateway = {"count": 500, "p50": 20.0, "p75": 25.0, "p95": 40.0, "max": 60.0, "loss": 0.0, "jitter": 3.0, "last": 20.0}
    near = dict(TOTAL, p50=8.4, p75=10.6, p95=14.6, max=26.2)
    local = {"count": 500, "p50": 2.1, "p75": 2.5, "p95": 5.0, "max": 8.0, "loss": 0.0, "jitter": 0.4, "last": 2.0}
    gone = {"count": 0, "p50": None, "p75": None, "p95": None, "max": None, "loss": 1.0, "jitter": None, "last": None}
    cases = [
        case("monotone subtraction",
             total={"count": 60, "loss": 0.0, "p50": 11.5, "p75": 15.5, "p95": 22.5, "max": 25.2, "jitter": 4.9, "last": 8.0},
             local={"count": 60, "loss": 0.0, "p50": 8.6, "p75": 9.8, "p95": 19.8, "max": 21.2, "jitter": 4.2, "last": 7.8}),
        case("loss never negative", total={"count": 10, "loss": 0.0, "p50": 5.0}, local={"count": 10, "loss": 0.1, "p50": 2.0}),
        case("missing local yields unknown, not the whole round trip",
             total={"count": 500, "p50": 3.5, "p75": 4.0, "p95": 18.0, "max": 26.0, "loss": 0.0, "jitter": 4.8, "last": 3.5}, local=gone),
        case("known local still subtracts",
             total={"count": 500, "p50": 10.0, "p75": 12.0, "p95": 20.0, "max": 30.0, "loss": 0.0, "jitter": 1.0, "last": 10.0}, local=local),
        case("slower router than internet withholds the isp leg", total=TOTAL, local=slow_gateway),
        case("genuinely near-zero isp leg is reported", total=TOTAL, local=near),
        case("normal subtraction untouched", total=TOTAL, local=local),
        case("loss subtraction stays clamped", total=dict(TOTAL, loss=0.0), local=dict(TOTAL, loss=0.3)),
        case("inversion exactly at the tolerance is still subtracted",
             total=TOTAL, local=dict(TOTAL, p50=TOTAL["p50"] + 1.0, p75=TOTAL["p75"] + 1.0, p95=TOTAL["p95"] + 1.0, max=TOTAL["max"] + 1.0, last=TOTAL["last"] + 1.0)),
        case("inversion just past the tolerance is withheld",
             total=TOTAL, local=dict(TOTAL, p50=TOTAL["p50"] + 1.0001, p75=TOTAL["p75"] + 1.0001, p95=TOTAL["p95"] + 1.0001, max=TOTAL["max"] + 1.0001, last=TOTAL["last"] + 1.0001)),
        case("only p75 inverted: that statistic alone is withheld and the floor carries on",
             total=TOTAL, local=dict(local, p75=30.0)),
        case("total missing a statistic", total=dict(TOTAL, p95=None), local=local),
        case("total last missing", total=dict(TOTAL, last=None), local=local),
        case("local last missing", total=TOTAL, local=dict(local, last=None)),
        case("jitter: total None", total=dict(TOTAL, jitter=None), local=local),
        case("jitter: local None reads as zero", total=TOTAL, local=dict(local, jitter=None)),
        case("jitter: local larger floors at zero", total=TOTAL, local=dict(local, jitter=9.0)),
        case("loss: total None", total=dict(TOTAL, loss=None), local=local),
        case("loss: local None reads as zero", total=dict(TOTAL, loss=0.02), local=dict(local, loss=None)),
        case("empty dicts", total={}, local={}),
        case("count missing", total={"p50": 5.0, "loss": 0.0}, local={"p50": 1.0, "loss": 0.0}),
        case("rounds to 2 decimals half-even", total=dict(TOTAL, p50=10.125, p75=10.125, p95=10.125, max=10.125, last=10.125),
             local=dict(local, p50=0.0, p75=0.0, p95=0.0, max=0.0, last=0.0)),
        # 1.3.2, wan-from-refused-v1: a router probed and answering nothing
        # is no reading; 0.05 internet loss minus its 1.0 was a perfect 0.
        case("loss: a router that answered nothing is no reading",
             total=dict(TOTAL, loss=0.05), local={"count": 120, "loss": 1.0}),
    ]
    for k in range(44):
        kind = rng.choice(["normal", "normal", "normal", "inverted", "lossy-local", "dead-local", "thin"])
        if kind == "dead-local":
            loc = stream(rng, 60, **SHAPES["dead"])
        elif kind == "inverted":
            loc = stream(rng, 60, base=rng.uniform(20, 60), spread=5.0)
        elif kind == "lossy-local":
            loc = stream(rng, 60, base=2.0, spread=0.5, loss=0.2)
        elif kind == "thin":
            loc = stream(rng, rng.choice([1, 2, 3]), base=2.0, spread=0.5)
        else:
            loc = stream(rng, 60, base=rng.uniform(1, 12), spread=rng.uniform(0.2, 3.0), loss=rng.choice([0, 0, 0.02]))
        tot = stream(rng, rng.choice([30, 60, 90]), base=rng.uniform(5, 40), spread=rng.uniform(0.5, 8.0),
                     loss=rng.choice([0, 0, 0.01, 0.05]), spike_p=0.05)
        cases.append(case(f"random {kind} #{k}", total=stats_of(tot), local=stats_of(loc)))
    emit("score.wan_from", cases,
         "expected keys: count, p50, p75, p95, max, last, jitter, loss; "
         "p50..max are floored at the previous statistic in that order and "
         "rounded to 2 decimals; last is independent")

    cases = [
        case("measures from the last loaded sample",
             samples=[[1, 10, False], [2, 10, False], [3, 60, True], [4, 80, True], [5, 70, True], [5.4, 40, False], [6.2, 12, False], [7, 10, False]], baseline_ms=10.0),
        case("first reply within tolerance is unresolved", samples=[[1, 10, True], [2, 12.4, False]], baseline_ms=10.0),
        case("outside tolerance does not settle", samples=[[1, 10, True], [2, 20.0, False]], baseline_ms=10.0),
        case("first reply at tolerance is unresolved", samples=[[1, 10, True], [2, 12.5, False]], baseline_ms=10.0),
        case("still under load", samples=[[1, 10, False], [2, 80, True]], baseline_ms=10.0),
        case("no burst", samples=[[1, 10, False], [2, 11, False]], baseline_ms=10.0),
        case("unrecovered reports a floor", samples=[[1, 10, True], [2, 90, False], [3, 88, False], [4, 86, False]], baseline_ms=10.0),
        case("beyond the cap is not a drain", samples=[[0, 10, True], [score.DRAIN_MAX_S + 5, 10, False]], baseline_ms=10.0),
        case("unrecovered beyond the cap says nothing", samples=[[0, 10, True], [score.DRAIN_MAX_S + 5, 90, False]], baseline_ms=10.0),
        case("lost probes skipped", samples=[[1, 90, True], [2, None, False], [3, None, False], [4, 11, False]], baseline_ms=10.0),
        case("only lost probes after load", samples=[[1, 90, True], [2, None, False], [3, None, False]], baseline_ms=10.0),
        case("no baseline", samples=[[1, 90, True], [2, 10, False]], baseline_ms=None),
        case("baseline zero", samples=[[1, 90, True], [2, 10, False]], baseline_ms=0),
        case("empty", samples=[], baseline_ms=10.0),
        case("two-element samples never count as loaded", samples=[[1, 90], [2, 10]], baseline_ms=10.0),
        case("ms rounds to a whole number half-even (0.0125 s -> 12.5 -> 12)", samples=[[1.0, 90, True], [1.0125, 10, False]], baseline_ms=10.0),
        case("ms rounds (0.0135 s -> 13.5 -> 14)", samples=[[1.0, 90, True], [1.0135, 10, False]], baseline_ms=10.0),
    ]
    for k in range(10):
        s = stream(rng, 60, t0=0.0, **SHAPES["mixed-load"])
        cases.append(case(f"random mixed #{k}", samples=s, baseline_ms=round(rng.uniform(5, 12), 2)))
    cases += [
        case("lost replies never prove an ongoing queue", samples=[[0, 90, True], [1, None, False], [4, None, False]], baseline_ms=10.0),
        case("trailing losses cannot extend the lower bound", samples=[[0, 90, True], [1, 60, False], [2, 50, False], [9, None, False]], baseline_ms=10.0),
        case("one elevated observation cannot time an ongoing queue", samples=[[0, 90, True], [2, 50, False]], baseline_ms=10.0),
        case("loss before a quiet reply is still unresolved", samples=[[0, 90, True], [1, None, False], [2, 10, False]], baseline_ms=10.0),
        case("a witnessed queue has an upper bound", samples=[[0, 90, True], [0.5, 50, False], [1, 10, False]], baseline_ms=10.0),
        case("censored floor starts at first idle observation", samples=[[0, 90, True], [1, 60, False], [3, 50, False]], baseline_ms=10.0),
        case("upper bound rounds outward", samples=[[0, 80, True], [0.005, 40, False], [0.0125, 10, False]], baseline_ms=10.0),
        case("lower bound rounds outward", samples=[[0, 80, True], [0.005, 40, False], [0.0175, 50, False]], baseline_ms=10.0),
        case("a late idle observation cannot restart the drain cap", samples=[[0, 90, True], [31, 60, False], [32, 50, False]], baseline_ms=10.0),
    ]
    emit("score.drain_after_load", cases,
         "Settled ms is an upper bound from the last loaded sample. Censored ms "
         "is a lower bound from the first idle sample to the last elevated reply. "
         "Losses prove neither. A first valid reply at baseline is unresolved, "
         "with ms and settled null. Source is null for a single instrument.")

    cases = [
        case("clear", socket_queue_ms=5.1, loaded_ms=None, idle_ms=None),
        case("busy", socket_queue_ms=18.4, loaded_ms=None, idle_ms=None),
        case("congested", socket_queue_ms=64.0, loaded_ms=None, idle_ms=None),
        case("sockets beat probes", socket_queue_ms=3.0, loaded_ms=99.0, idle_ms=10.0),
        case("probes fallback", socket_queue_ms=None, loaded_ms=48.0, idle_ms=12.0),
        case("backwards difference withheld", socket_queue_ms=None, loaded_ms=10.0, idle_ms=12.0),
        case("nothing", socket_queue_ms=None, loaded_ms=None, idle_ms=None),
        case("loaded only", socket_queue_ms=None, loaded_ms=50.0, idle_ms=None),
        case("negative socket queue falls through to probes", socket_queue_ms=-1.0, loaded_ms=48.0, idle_ms=12.0),
        case("socket queue zero is clear", socket_queue_ms=0.0, loaded_ms=None, idle_ms=None),
        case("exactly busy", socket_queue_ms=score.PRESSURE_BUSY_MS, loaded_ms=None, idle_ms=None),
        case("exactly congested", socket_queue_ms=score.PRESSURE_CONGESTED_MS, loaded_ms=None, idle_ms=None),
        case("equal loaded and idle is clear", socket_queue_ms=None, loaded_ms=12.0, idle_ms=12.0),
        case("queue rounds to a tenth (12.25 -> 12.2)", socket_queue_ms=12.25, loaded_ms=None, idle_ms=None),
        case("probe difference rounds from the exact binary value (30.05 - 10 is above the half -> 20.1)", socket_queue_ms=None, loaded_ms=30.05, idle_ms=10.0),
    ]
    emit("score.pressure", cases)


# ------------------------------------------------------------- daemon

def gen_store(rng):
    """Store.unwatched and Store.outage_stats(unwatched=): what Reliability
    may charge (spec 1.2.0, Nexthop 0.2.43). The cases are the reference's
    own UnwatchedTime tests, plus the boundaries those imply."""
    now = 2_000_020                     # forty seconds into a minute
    base = now // 60 * 60

    def minutes(first_ago, last_ago, skip=()):
        return [base - ago for ago in range(first_ago, last_ago + 1, 60) if base - ago not in skip]

    def unw(name, minute_ts, seconds):
        return case(name, minute_ts=sorted(minute_ts), seconds=seconds, now=now)

    night = minutes(0, 7 * 3600) + minutes(17 * 3600, DAY)
    cases = [
        unw("a daemon watching all day has no gaps", minutes(0, DAY), DAY),
        unw("a skipped bucket is drift, not a gap", minutes(0, 3660, skip={base - 1200}), 3600),
        unw("a night asleep is one gap bounded by the rows either side", night, DAY),
        unw("before the first row is unwatched", minutes(0, 2 * 3600), DAY),
        unw("just after waking the sleep is already a gap, ending at now", minutes(3 * 3600, DAY), DAY),
        unw("no rows at all is the whole window", [], 3600),
        unw("exactly UNWATCHED_GAP_S after a minute is not a gap",
            [base - 3600 + k * 60 for k in range(0, 30)] + [base - 3600 + 29 * 60 + 60 + 120]
            + [base - 3600 + 29 * 60 + 180 + k * 60 for k in range(1, 30)], 3600),
        unw("one second more is a gap",
            [base - 3600 + k * 60 for k in range(0, 30)] + [base - 3600 + 29 * 60 + 60 + 121]
            + [base - 3600 + 29 * 60 + 181 + k * 60 for k in range(1, 30)], 3600),
        unw("a row a minute before the window still proves its minute", [base - 3600 - 60] + minutes(0, 3540), 3600),
        unw("rows off the minute boundary", [now - 3600 + 17 + k * 61 for k in range(0, 59)], 3600),
        unw("two naps in an hour", minutes(0, 600) + minutes(1200, 2400) + minutes(3000, 3600), 3600),
    ]
    emit("store.unwatched", cases, notes="`now` is a float in the reference and an integer here; gaps are [start, end] in seconds")

    def gaps_of(minute_ts, seconds):
        return V.run_case("store.unwatched", case("", minute_ts=sorted(minute_ts), seconds=seconds, now=now))

    def ost(name, events, seconds, unwatched):
        return case(name, events=events, seconds=seconds, now=now, unwatched=unwatched)

    night_gaps = gaps_of(minutes(0, 7 * 3600) + minutes(17 * 3600 + 60, DAY), DAY)
    six_hours = gaps_of(minutes(0, 6 * 3600), DAY)
    one_hour = gaps_of(minutes(0, 3600), DAY)
    cases = [
        ost("nothing unwatched: the 1.1.0 figure", [[now - 7200, now - 6600, "outage"]], DAY, []),
        ost("an old suspend outage is charged only where it was watched",
            [[base - 17 * 3600, base - 7 * 3600 + 30, "outage"]], DAY, night_gaps),
        ost("the same row with nothing subtracted", [[base - 17 * 3600, base - 7 * 3600 + 30, "outage"]], DAY, []),
        ost("a disruption wholly unwatched is not counted",
            [[now - 3 * 3600, now - 3 * 3600 + 20, "disruption"]], DAY, one_hour),
        ost("a watched outage is a share of the watched time", [[base - 3600, base - 1800, "outage"]], DAY, six_hours),
        ost("an open outage still running at now, with a gap before it", [[now - 900, None, "outage"]], 3600,
            [[now - 3600, now - 1800]]),
        ost("an event across two gaps keeps only the watched middle",
            [[now - 3000, now - 600, "outage"]], 3600, [[now - 3600, now - 2400], [now - 1200, now - 900]]),
        ost("a disruption half in a gap is counted with its watched half",
            [[now - 1830, now - 1770, "disruption"]], 3600, [[now - 3600, now - 1800]]),
        ost("an event before the window is not charged", [[now - 7200, now - 3700, "outage"]], 3600, []),
        ost("a window with nothing watched has no fractions", [[now - 600, now - 300, "outage"]], 3600,
            [[now - 3600, now]]),
        ost("quiet kinds are never charged", [[now - 900, now - 300, "gateway-quiet"]], 3600, []),
    ]
    emit("store.outage_stats", cases, notes="events are [ts, ended_ts_or_null, kind]; the result is [outage_fraction, disruptions, disruption_fraction]")


def gen_daemon(rng):
    S, M = daemon.CHECK_SETTLE_S, daemon.CHECK_DEFER_MAX_S
    now = 1000.0
    cases = [
        case("fresh association waits", now=now, assoc_since=now - 5, rate_low_since=None, waiting_since=None, settle_s=S, max_defer_s=M),
        case("almost settled waits", now=now, assoc_since=now - S + 1, rate_low_since=None, waiting_since=None, settle_s=S, max_defer_s=M),
        case("settled is ready", now=now, assoc_since=now - S, rate_low_since=None, waiting_since=None, settle_s=S, max_defer_s=M),
        case("rate down waits", now=now, assoc_since=now - 600, rate_low_since=now - 3, waiting_since=None, settle_s=S, max_defer_s=M),
        case("wired is always ready", now=now, assoc_since=None, rate_low_since=None, waiting_since=None, settle_s=S, max_defer_s=M),
        case("deferral capped", now=now, assoc_since=now - 1, rate_low_since=now - 1, waiting_since=now - M, settle_s=S, max_defer_s=M),
        case("deferral not yet capped", now=now, assoc_since=now - 1, rate_low_since=now - 1, waiting_since=now - 5, settle_s=S, max_defer_s=M),
        case("deferral one second short of the cap", now=now, assoc_since=now - 1, rate_low_since=now - 1, waiting_since=now - M + 1, settle_s=S, max_defer_s=M),
        case("rate down alone waits even with no association", now=now, assoc_since=None, rate_low_since=now - 30, waiting_since=None, settle_s=S, max_defer_s=M),
        case("custom settle window", now=now, assoc_since=now - 20, rate_low_since=None, waiting_since=None, settle_s=15.0, max_defer_s=M),
    ]
    emit("daemon.check_ready", cases)

    W = 300.0
    MIN = daemon.MIN_LOAD_SPLIT_SAMPLES
    idle30 = [[NOW - 60 + i, 15.0, False] for i in range(30)]
    loaded9 = [[NOW - 5 + i * 0.1, 300.0, True] for i in range(MIN - 1)]
    loaded10 = loaded9 + [[NOW, 300.0, True]]

    def const(idle_v, loaded_v, n=20):
        return ([[NOW - 60 + i, idle_v, False] for i in range(n)]
                + [[NOW - 30 + i, loaded_v, True] for i in range(n)])

    cases = [
        case("plenty idle, too few loaded: no ratio", sample_lists=[idle30 + loaded9], window_s=W),
        case("one more loaded sample allows the comparison", sample_lists=[idle30 + loaded10], window_s=W),
        case("the case seen live (0.87) is withheld", sample_lists=[const(23.4, 20.3)], window_s=W),
        case("indistinguishable reads as no inflation (0.98)", sample_lists=[const(10.0, 9.8)], window_s=W),
        case("equal reads as 1.0", sample_lists=[const(10.0, 10.0)], window_s=W),
        case("real inflation 1.3", sample_lists=[const(10.0, 13.0)], window_s=W),
        case("badly queued 25.0", sample_lists=[const(10.0, 250.0)], window_s=W),
        case("just under the plausibility floor (0.949)", sample_lists=[const(100.0, 94.9)], window_s=W),
        case("exactly at the plausibility floor (0.95) clamps to 1.0", sample_lists=[const(100.0, 95.0)], window_s=W),
        case("no samples", sample_lists=[], window_s=W),
        case("idle only", sample_lists=[[[NOW - 10 + i * 0.5, 8.0, False] for i in range(20)]], window_s=W),
        case("loaded only", sample_lists=[[[NOW - 10 + i * 0.5, 80.0, True] for i in range(20)]], window_s=W),
        case("two instruments with different floors: the tightest bound is reported",
             sample_lists=[[[0.0, 5.0, False], [1.0, 5.0, False], [2.0, 60.0, True], [3.0, 5.5, False], [4.0, 5.0, False]] * 3,
                           [[0.5, 15.0, False], [1.5, 15.0, False], [2.5, 90.0, True], [3.5, 40.0, False], [4.5, 16.0, False]] * 3], window_s=W),
        case("an all-lost loaded half", sample_lists=[[[NOW - 20 + i, 8.0, False] for i in range(12)] + [[NOW - 8 + i * 0.5, None, True] for i in range(12)]], window_s=W),
        # Seen live in the reference (0.2.54): a laptop joining or leaving
        # a network loses every idle probe while the loaded ones answer.
        case("an all-lost idle half", sample_lists=[[[NOW - 20 + i, None, False] for i in range(12)] + [[NOW - 8 + i * 0.5, 80.0, True] for i in range(12)]], window_s=W),
    ]
    for k in range(14):
        n_inst = rng.choice([1, 2, 2])
        lists = [stream(rng, rng.choice([40, 120]), cadence=rng.choice([0.5, 1.0]),
                        **rng.choice([SHAPES["mixed-load"], SHAPES["congested"], SHAPES["fibre"]])) for _ in range(n_inst)]
        cases.append(case(f"random #{k} ({n_inst} instruments)", sample_lists=lists, window_s=W))
    baseline = [[i, 10.0, False] for i in range(20)]
    fast = baseline + [[20, 80, True], [20.5, 40, False], [21, 10, False]]
    slow = baseline + [[20, 80, True], [21, 40, False], [22, 10, False]]
    unresolved = baseline + [[20, 80, True], [20.5, 10, False]]
    censored = baseline + [[20, 80, True], [21, 80, False], [25, 70, False]]
    for name, lists in [
        ("fast bound wins over a coarse sampler", [fast, slow]),
        ("source follows the winning instrument after reordering", [slow, fast]),
        ("unresolved recovery cannot promote a slower sampler", [unresolved, slow]),
        ("unresolved recovery wins regardless of instrument order", [slow, unresolved]),
        ("a lower bound is never compared as an upper bound", [censored, fast]),
        ("all censored keeps the strongest lower bound", [censored, censored[:-1] + [[23, 70, False]]]),
        ("an empty instrument cannot claim the source", [[], fast]),
    ]:
        cases.append(case(name, sample_lists=lists, window_s=W))
    emit("daemon.bufferbloat", cases,
         "sample_lists is what MergedSeries.each(window) returns: one list "
         "per seated instrument, already windowed. expected is the dict "
         "Daemon.bufferbloat returns: idle/loaded Lag, inflation (withheld "
         "below MIN_LOAD_SPLIT_SAMPLES per side or MIN_PLAUSIBLE_INFLATION, "
         "clamped to >= 1.0, 2 decimals), sample counts, loaded/idle "
         "percentiles, and drain (the tightest observed drain_after_load bound "
         "against its own idle p50).")


# --------------------------------------------------------------- write

README_BEGIN = "<!-- vectors:begin -->"
README_END = "<!-- vectors:end -->"


def write_all():
    rng = random.Random(RNG_SEED)
    gen_series(rng)
    gen_merged(rng)
    gen_bench(rng)
    gen_leg(rng)
    gen_score(rng)
    gen_store(rng)
    gen_daemon(rng)

    V.VEC_DIR.mkdir(parents=True, exist_ok=True)
    for old in V.VEC_DIR.glob("*.json"):
        old.unlink()
    ref = V.reference_block()
    rows = []
    total = 0
    for function in sorted(_files):
        _, notes, cases = _files[function]
        for c in cases:
            c["expected"] = V.run_case(function, c) if function not in V.STATEFUL else None
            if function in V.STATEFUL:
                exp = V.run_case(function, c)
                for step, e in zip(c["steps"], exp):
                    step["expected"] = e
                del c["expected"]
        doc = {"function": function, "spec_version": V.SPEC_VERSION,
               "reference": ref, "tolerance": 1e-6, "cases": cases}
        if notes:
            doc["notes"] = notes
        path = V.VEC_DIR / f"{function}.json"
        path.write_text(json.dumps(doc, sort_keys=True, indent=1, allow_nan=False) + "\n")
        n = len(cases)
        steps = sum(len(c["steps"]) for c in cases) if function in V.STATEFUL else 0
        total += n
        rows.append((function, n, steps))

    # No timestamp: the output must be byte-identical for the same reference
    # commit, so CI can prove the spec was generated and not edited.
    spec = V.build_spec(None)
    (V.SPEC_DIR / "behavior-spec.json").write_text(
        json.dumps(spec, sort_keys=True, indent=1, allow_nan=False) + "\n")

    table = ["| vector file | cases | steps |", "|---|---|---|"]
    for function, n, steps in rows:
        table.append(f"| `vectors/{function}.json` | {n} | {steps or ''} |")
    section = "\n".join([
        README_BEGIN,
        f"## Vector inventory ({total} cases, reference {ref['implementation']} "
        f"{ref['version']} @ {ref['commit'][:7]})",
        "",
        "Generated by `tools/gen-vectors.py`; this table is rewritten on every run.",
        "Stateful files (`bench.evaluate`, `leg.leg_watch`, `leg.arbiter`) count",
        "one case per machine and list its steps separately.",
        "",
        *table,
        README_END,
    ])
    readme = V.SPEC_DIR / "README.md"
    text = readme.read_text()
    if README_BEGIN in text and README_END in text:
        text = re.sub(re.escape(README_BEGIN) + ".*?" + re.escape(README_END),
                      lambda _m: section, text, flags=re.S)
    else:
        text = text.rstrip("\n") + "\n\n" + section + "\n"
    readme.write_text(text)
    print(f"wrote {len(rows)} vector files, {total} cases, spec {V.SPEC_VERSION} "
          f"from {ref['implementation']} {ref['version']} @ {ref['commit'][:7]}")


if __name__ == "__main__":
    write_all()
