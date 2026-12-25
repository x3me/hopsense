"""Shared by gen-vectors.py and check-vectors.py.

Imports the Nexthop reference implementation from reference/nexthop, maps
every vector `function` name onto the reference callable, drives the
stateful machines, builds the constants section of behavior-spec.json from
the live module objects, and compares results the way the ports must.

The reference is a checkout of https://github.com/x3me/omarchy-nexthop at
`reference.commit` in spec/behavior-spec.json with spec/reference-patches/
applied in REFERENCE_PATCHES' order. It is looked for in $HOPSENSE_REFERENCE,
then in reference/nexthop beside spec/, then one directory up (where a
checkout that holds this tree in a subdirectory keeps it).

Dev tooling; nothing here ships.
"""

import inspect
import hashlib
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
SPEC_DIR = ROOT / "spec"
VEC_DIR = SPEC_DIR / "vectors"


def _find_reference():
    if os.environ.get("HOPSENSE_REFERENCE"):
        return Path(os.environ["HOPSENSE_REFERENCE"]).resolve()
    for candidate in (ROOT / "reference" / "nexthop", ROOT.parent / "reference" / "nexthop"):
        if (candidate / "nexthopd").is_dir():
            return candidate
    return ROOT / "reference" / "nexthop"


REF = _find_reference()

if not (REF / "nexthopd").is_dir():
    sys.exit(f"reference implementation not found at {REF}: clone "
             "https://github.com/x3me/omarchy-nexthop there at spec/behavior-spec.json's "
             "reference.commit and apply spec/reference-patches/ in order "
             "(or set HOPSENSE_REFERENCE)")
sys.path.insert(0, str(REF))

import nexthopd  # noqa: E402
from nexthopd import apps, daemon, instruments, probes, score, speedtest  # noqa: E402
from nexthopd.daemon import (  # noqa: E402
    CHECK_DEFER_MAX_S, CHECK_SETTLE_S, CaptiveWatch, Config, Daemon, LegState,
    LegWatch, LinkWatch, LocalEventArbiter, WanEventArbiter, check_ready,
    leg_state)
from nexthopd.instruments import Bench, DEAD_PENALTY, merged_stats, penalty  # noqa: E402
from nexthopd.probes import PingProbe, Series, TcpProbe, nearest_rank  # noqa: E402
from nexthopd import store as ref_store  # noqa: E402
from nexthopd.store import SAMPLE_COLUMNS, Store  # noqa: E402

EXPECTED_REFERENCE_VERSION = "0.2.26"
SPEC_VERSION = "1.3.5"
# Applied in this order to the pinned commit. Each is an approved correction
# lifted from a later reference release, isolated from every other change
# that release made: 1.1.0 the recovery bound (drain-bounds-v1), 1.2.0
# reliability over the time actually watched (watched-reliability-v1, from
# Nexthop 0.2.43, 44ffcb5; design/reliability-per-network.md), and in
# the same unreleased 1.2.0 `tunnel-down` as an outage state (tunnel-down-v1,
# ahead of the reference: the shared VPN spec both products confirmed
# 2026-09-13, design/vpn.md), then 1.2.1 a lag with no reply behind
# it withheld rather than published as the 1500 ms anchor (measured-lag-v1,
# from Nexthop 0.2.54, 9ad5377), and 1.2.2 an outage that ends when
# something beyond the leg answers again (quiet-router-v1, HopSense's own,
# told to Nexthop). 1.3.0 sized the
# content check by time (sustained-download-v1, from Nexthop 0.2.31/0.2.62).
# 1.3.1, both HopSense's own and both to be told to Nexthop, which still has
# the behaviour in 0.2.65 (from a review of the scoring): `wan_from`
# treats a missing router reading as unknown for last, jitter and loss as it
# already did for the percentiles (wan-from-unknown-v1), and a quiet leg
# escalates to an outage only after OUTAGE_AFTER_S of silence beyond it
# rather than on the first tick (quiet-escalation-v1). 1.3.2 takes one
# refinement back from Nexthop 0.2.66 (043af3a): a router probed and
# answering nothing (loss 1.0) is no reading for the far leg's loss either
# (wan-from-refused-v1). bench-noise-v1
# stops the bench swapping its seated pair on noise: a standby judged on a
# tenth of a seat's samples challenges with its max for its p95, and a
# quarantined seat defends without the margin.
# probe-pool-v1 (1.3.4) takes speed.cloudflare.com out of the latency pool
# for 1.0.0.1: the speed check's host holds a per-address quota, and the
# pool's handshakes were most of what each machine sent it
# quiet-escalation-reset-v1 (1.3.5) makes
# quiet-escalation-v1's timer the open row's: left from an earlier row, it
# escalated a later quiet row on its first silent tick, with the outage
# dated hours back (2026-10-14).
REFERENCE_PATCHES = [
    SPEC_DIR / "reference-patches" / "drain-bounds-v1.patch",
    SPEC_DIR / "reference-patches" / "watched-reliability-v1.patch",
    SPEC_DIR / "reference-patches" / "tunnel-down-v1.patch",
    SPEC_DIR / "reference-patches" / "measured-lag-v1.patch",
    SPEC_DIR / "reference-patches" / "quiet-router-v1.patch",
    SPEC_DIR / "reference-patches" / "sustained-download-v1.patch",
    SPEC_DIR / "reference-patches" / "wan-from-unknown-v1.patch",
    SPEC_DIR / "reference-patches" / "quiet-escalation-v1.patch",
    SPEC_DIR / "reference-patches" / "wan-from-refused-v1.patch",
    SPEC_DIR / "reference-patches" / "bench-noise-v1.patch",
    SPEC_DIR / "reference-patches" / "probe-pool-v1.patch",
    SPEC_DIR / "reference-patches" / "quiet-escalation-reset-v1.patch",
]
_DIFF = ["diff", "--no-ext-diff", "--no-color",
         # The committed patches use histogram hunks. Pin the algorithm: the
         # developer's Git config and CI's default otherwise spell the same
         # source change differently and fail this exact-diff audit.
         "--diff-algorithm=histogram", "--unified=3", "--inter-hunk-context=0",
         "--src-prefix=a/", "--dst-prefix=b/", "HEAD", "--"]


def _expected_reference_diff():
    """The diff the pinned commit plus exactly REFERENCE_PATCHES produces.

    Two patches touching one file do not concatenate into the checkout's
    diff, so the expectation is built: a throwaway clone at the reference's
    own HEAD, the patches applied in order, diffed with the same options.
    The shared checkout is only read."""
    head = subprocess.check_output(["git", "-C", str(REF), "rev-parse", "HEAD"], text=True).strip()
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.check_call(["git", "clone", "--quiet", "--shared", "--no-checkout", str(REF), tmp])
        subprocess.check_call(["git", "-C", tmp, "checkout", "--quiet", head])
        for patch in REFERENCE_PATCHES:
            subprocess.check_call(["git", "-C", tmp, "apply", str(patch)])
        return subprocess.check_output(["git", "-C", tmp] + _DIFF)


# Require the exact auditable patches, including in CI; never modify a shared
# reference checkout as a side effect of importing the vector tooling.
actual_patch = subprocess.check_output(["git", "-C", str(REF)] + _DIFF)
if actual_patch != _expected_reference_diff():
    sys.exit("reference must be the pinned commit plus exactly "
             + ", then ".join(f"spec/reference-patches/{p.name}" for p in REFERENCE_PATCHES)
             + "; apply them in that order to an isolated reference checkout")

if nexthopd.__version__ != EXPECTED_REFERENCE_VERSION:
    sys.exit(f"reference is nexthopd {nexthopd.__version__}, expected "
             f"{EXPECTED_REFERENCE_VERSION}; bump EXPECTED_REFERENCE_VERSION "
             f"deliberately and diff the vectors")


def reference_commit():
    return subprocess.check_output(
        ["git", "-C", str(REF), "rev-parse", "HEAD"], text=True).strip()


def reference_block():
    return {"implementation": "nexthop",
            "version": nexthopd.__version__,
            "commit": reference_commit(),
            "patches": [{"name": p.name,
                         "sha256": hashlib.sha256(p.read_bytes()).hexdigest()}
                        for p in REFERENCE_PATCHES]}


# --------------------------------------------------------------- JSON shape

def as_json(x):
    """Tuples and NamedTuples to lists/dicts, recursively; everything the
    reference returns becomes plain JSON."""
    if isinstance(x, LegState):
        return {k: as_json(v) for k, v in x._asdict().items()}
    if isinstance(x, tuple):
        return [as_json(v) for v in x]
    if isinstance(x, list):
        return [as_json(v) for v in x]
    if isinstance(x, dict):
        return {str(k): as_json(v) for k, v in x.items()}
    return x


# ----------------------------------------------------------- pure runners

def _bufferbloat(sample_lists, window_s):
    """Daemon.bufferbloat against a stub `self` whose `total.each()` returns
    fixed per-instrument sample lists, so no wall clock is involved."""
    class _Total:
        def each(self, seconds=None):
            return [list(lst) for lst in sample_lists]

    class _Stub:
        _drain = staticmethod(Daemon._drain)

        def __init__(self):
            self.total = _Total()

    return Daemon.bufferbloat(_Stub(), window_s)


def _with_store(fill, call):
    """Run a Store method against a throwaway database the case fills."""
    with tempfile.TemporaryDirectory() as tmp:
        st = Store(Path(tmp) / "v.db")
        try:
            fill(st)
            return call(st)
        finally:
            st.close()


def _unwatched(minute_ts, seconds, now):
    """Store.unwatched over minute rows at exactly these timestamps."""
    def fill(st):
        for ts in minute_ts:
            st.put_minute(ts, {})
    return _with_store(fill, lambda st: st.unwatched(seconds, now=now))


def _outage_stats(events, seconds, now, unwatched):
    """Store.outage_stats over these events: [ts, ended_ts_or_null, kind]."""
    def fill(st):
        for ts, ended, kind in events:
            eid = st.open_event(ts, kind, "warn", "wan", "vector")
            if ended is not None:
                st.close_event(eid, ended)
    return _with_store(fill, lambda st: st.outage_stats(
        seconds, now=now, unwatched=[tuple(g) for g in unwatched]))


PURE = {
    "series.nearest_rank": lambda i: nearest_rank(i["ordered"], i["p"]),
    "series.stats": lambda i: Series.stats(i["samples"]),
    "series.split_by_load": lambda i: list(Series.split_by_load(i["samples"])),
    "merged.merged_stats": lambda i: merged_stats(i["sample_lists"]),
    "bench.penalty": lambda i: penalty(i["stats"]),
    "leg.leg_state": lambda i: leg_state(i["samples"], i["now"]),
    "score.loss_cost_ms": lambda i: score.loss_cost_ms(i["p75_ms"]),
    "score.lag_ms": lambda i: score.lag_ms(i["stats"]),
    "score.lag_band": lambda i: score.lag_band(i["stats"]),
    "score.measured_lag": lambda i: score.measured_lag(i["stats"]),
    "score.responsiveness": lambda i: score.responsiveness(i["lag"]),
    "score.reliability": lambda i: score.reliability(
        i["outage_fraction"], i["disruptions"],
        disruption_fraction=i["disruption_fraction"], window_s=i["window_s"]),
    "store.unwatched": lambda i: _unwatched(i["minute_ts"], i["seconds"], i["now"]),
    "store.outage_stats": lambda i: _outage_stats(i["events"], i["seconds"], i["now"], i["unwatched"]),
    "score.speed_absolute": lambda i: score.speed_absolute(i["down_mbps"], i["up_mbps"]),
    "score.speed_scored": lambda i: score.speed_scored(
        i["down_mbps"], i["samples"], i["peak_down"]),
    "score.degradation_penalty": lambda i: score.degradation_penalty(
        i["down_mbps"], i["baseline_down"]),
    "score.speed": lambda i: score.speed(
        i["down_mbps"], i["up_mbps"], i["plan_down"], i["plan_up"], i["baseline_down"]),
    "score.index": lambda i: score.index(i["resp"], i["rel"], i["spd"]),
    "score.scored_now": lambda i: score.scored_now(i["state"]),
    "score.band": lambda i: score.band(i["score"]),
    "score.wan_from": lambda i: score.wan_from(i["total"], i["local"]),
    "score.drain_after_load": lambda i: score.drain_after_load(
        i["samples"], i["baseline_ms"]),
    "score.pressure": lambda i: score.pressure(
        i["socket_queue_ms"], i["loaded_ms"], i["idle_ms"]),
    "daemon.check_ready": lambda i: check_ready(
        i["now"], i["assoc_since"], i["rate_low_since"], i["waiting_since"],
        i["settle_s"], i["max_defer_s"]),
    "daemon.bufferbloat": lambda i: _bufferbloat(i["sample_lists"], i["window_s"]),
}


# ------------------------------------------------------- stateful runners

class Recorder:
    """A store and a notifier that write down every call, in order, with
    the arguments as passed. `open_event` returns 1, 2, 3, … so a port's
    fake store must do the same for the recorded `close_event` ids to line
    up."""

    def __init__(self):
        self.calls = []
        self.n = 0

    def open_event(self, ts, kind, severity, leg, detail):
        self.n += 1
        self.calls.append({"fn": "open_event",
                           "args": [ts, kind, severity, leg, detail],
                           "returns": self.n})
        return self.n

    def close_event(self, event_id, ended_ts, detail=None):
        args = [event_id, ended_ts]
        if detail is not None:
            args.append(detail)
        self.calls.append({"fn": "close_event", "args": args})

    def notify(self, summary, body, urgent=False):
        self.calls.append({"fn": "notify", "args": [summary, body, bool(urgent)]})

    def drain(self):
        out, self.calls = self.calls, []
        return out


def _bench_snapshot(b, now, changes):
    return {
        "changes": sorted([list(c) for c in changes]),
        "actives": sorted(i.key for i in b.actives()),
        "quarantined": sorted(k for k, i in b.instruments.items()
                              if now < i.quarantined_until),
        "pending_wins": {k: i.pending_wins for k, i in b.instruments.items()},
        "quarantined_until": {k: i.quarantined_until
                              for k, i in b.instruments.items()},
    }


def run_stateful(function, init, step_inputs):
    """Drive one instance through `step_inputs`; return the expected value
    after each step, in order."""
    out = []
    if function == "bench.evaluate":
        b = Bench([tuple(p) for p in init["pool"]])
        for inp in step_inputs:
            op = inp.get("op", "evaluate")
            if op == "evaluate":
                changes = b.evaluate(inp["now"], inp["stats_by_key"])
            elif op == "seat":
                ch = b._seat(b.instruments[inp["key"]], inp["now"], inp["active"])
                changes = [ch] if ch else []
            else:
                raise ValueError(op)
            out.append(_bench_snapshot(b, inp["now"], changes))
        return out
    if function == "leg.leg_watch":
        w = LegWatch()
        for inp in step_inputs:
            st = LegState(**inp["state"])
            move = w.sample(st, inp["now"])
            out.append({"move": move, "down_since": w.down_since,
                        "run_since": w.run_since, "lost": w.lost,
                        "blip": list(w.blip) if w.blip else None})
        return out
    if function == "leg.arbiter":
        cls = {"wan": WanEventArbiter, "local": LocalEventArbiter}[init["leg"]]
        rec = Recorder()
        arb = cls(rec, rec.notify)
        for inp in step_inputs:
            op = inp["op"]
            if op == "down":
                arb.down(inp["now"], inp["beyond_ok"], inp.get("since"))
            elif op == "tick":
                arb.tick(inp["now"], inp["beyond_ok"])
            elif op == "up":
                arb.up(inp["now"])
            else:
                raise ValueError(op)
            out.append({"kind": arb.kind, "real_outage": arb.real_outage,
                        "event_id": arb.event_id, "notified": arb._notified,
                        "notify_at": arb._notify_at, "calls": rec.drain()})
        return out
    raise KeyError(function)


STATEFUL = ("bench.evaluate", "leg.leg_watch", "leg.arbiter")


def run_case(function, case):
    """Expected value(s) for one case, from the reference."""
    if function in STATEFUL:
        return as_json(run_stateful(function, case["init"],
                                    [s["input"] for s in case["steps"]]))
    return as_json(PURE[function](case["input"]))


# --------------------------------------------------------------- compare

def compare(expected, actual, tol, path="$"):
    """Return a list of mismatch strings (empty = equal). Bools are not
    numbers; None never equals a number; numbers within `tol`."""
    if isinstance(expected, bool) or isinstance(actual, bool):
        return [] if (type(expected) is type(actual) and expected == actual) \
            else [f"{path}: expected {expected!r}, got {actual!r}"]
    if expected is None or actual is None:
        return [] if expected is None and actual is None \
            else [f"{path}: expected {expected!r}, got {actual!r}"]
    if isinstance(expected, (int, float)) and isinstance(actual, (int, float)):
        return [] if abs(expected - actual) <= tol \
            else [f"{path}: expected {expected!r}, got {actual!r}"]
    if isinstance(expected, str) or isinstance(actual, str):
        return [] if expected == actual \
            else [f"{path}: expected {expected!r}, got {actual!r}"]
    if isinstance(expected, list) and isinstance(actual, list):
        if len(expected) != len(actual):
            return [f"{path}: length {len(expected)} vs {len(actual)}"]
        out = []
        for i, (e, a) in enumerate(zip(expected, actual)):
            out += compare(e, a, tol, f"{path}[{i}]")
        return out
    if isinstance(expected, dict) and isinstance(actual, dict):
        out = []
        if set(expected) != set(actual):
            out.append(f"{path}: keys {sorted(expected)} vs {sorted(actual)}")
        for k in sorted(set(expected) & set(actual)):
            out += compare(expected[k], actual[k], tol, f"{path}.{k}")
        return out
    return [f"{path}: type {type(expected).__name__} vs {type(actual).__name__}"]


# ------------------------------------------------------ behaviour spec

def _src(obj):
    return inspect.getsource(obj)


def _one(pattern, text, what):
    m = re.search(pattern, text)
    if not m:
        raise RuntimeError(f"could not read {what} from the reference source")
    return m


def build_spec(generated_at=None):
    """Every tuning number, read from the live modules. Inline literals that
    have no name in the reference are verified behaviourally here and named
    in `notes`, so a port can name them the same way."""
    # Inline literals in score.py, proven rather than copied.
    assert score.lag_ms({"count": 1, "p75": 10.0, "jitter": 2.0, "loss": 0.0}) == 13.0
    assert score.lag_ms({"count": 1, "p75": None, "loss": 1.0}) == 1500.0
    assert score.lag_ms({"count": 1, "p75": None, "loss": 0.5}) is None
    assert score.speed_absolute(100.0, 100.0) == 86.5          # (82·3 + 100·1)/4
    assert score.degradation_penalty(0.0, 100.0) == 35.0
    assert score.degradation_penalty(60.0, 100.0) == 0.0
    assert score.degradation_penalty(59.9, 100.0) > 0.0
    # Inline literals in probes.py.
    p = PingProbe("192.0.2.1", Series(), 50)
    assert p.interval == 0.2
    p = PingProbe("192.0.2.1", Series(), 500)
    p._pending = {1: 100.0}
    p._expire(102.25)
    assert 1 in p._pending
    p._expire(102.26)
    assert 1 not in p._pending                                   # grace 2.25
    assert TcpProbe("192.0.2.1", Series(), 0.1).interval == 0.25

    series_window = inspect.signature(Series.__init__).parameters["window_s"].default
    bloat_window = inspect.signature(Daemon.bufferbloat).parameters["window_s"].default
    ct = inspect.signature(speedtest.content_test).parameters
    bs = inspect.signature(Store.baseline_speed).parameters
    pr = inspect.signature(Store.prune).parameters
    ss_src = _src(Daemon.speed_score)
    fm_src = _src(Daemon.flush_minute)
    cl_src = _src(Daemon.compose_live)
    d_src = _src(daemon)
    median_n = int(_one(r"recent = mine\[:(\d+)\]", ss_src, "speed median window").group(1))
    tests_limit = int(_one(r'tests\(limit=(\d+), kind="content"\)', ss_src, "speed tests limit").group(1))
    p90 = float(_one(r"nearest_rank\(vals, ([0-9.]+)\)", _src(Store.baseline_speed), "baseline percentile").group(1))
    minute_window = int(_one(r"self\.local\.since\((\d+)\)", fm_src, "minute window").group(1))
    live_window = int(_one(r"self\.local\.since\((\d+)\)", cl_src, "live window").group(1))
    lo, hi = _one(r'SCHEMA\["probeIntervalMs"\] = \(\d+, Config\._int\((\d+), (\d+)\)\)', d_src, "probe interval range").groups()
    tick = float(_one(r"tick = ([0-9.]+)", _src(Daemon.loop), "loop tick").group(1))

    spec = {
        "spec_version": SPEC_VERSION,
        "reference": reference_block(),
        "generated_by": "tools/gen-vectors.py",
        "score": {
            "LAG_ANCHORS": score.LAG_ANCHORS,
            "SPEED_ANCHORS": score.SPEED_ANCHORS,
            "SPEED_ABS_DOWN": score.SPEED_ABS_DOWN,
            "SPEED_ABS_UP": score.SPEED_ABS_UP,
            "BANDS": score.BANDS,
            "LOSS_RTO_FLOOR_MS": score.LOSS_RTO_FLOOR_MS,
            "LOSS_RTT_MULTIPLIER": score.LOSS_RTT_MULTIPLIER,
            "LOSS_STALL_FACTOR": score.LOSS_STALL_FACTOR,
            "JITTER_WEIGHT": 1.5,
            "ALL_LOST_LAG_MS": 1500.0,
            "RELIABILITY_WINDOW_S": score.RELIABILITY_WINDOW_S,
            "RELIABILITY_MIN_WATCHED_S": score.RELIABILITY_MIN_WATCHED_S,
            "DISRUPTION_TIME_WEIGHT": score.DISRUPTION_TIME_WEIGHT,
            "DISRUPTION_RECOVERY_S": score.DISRUPTION_RECOVERY_S,
            "DISRUPTION_MAX_PENALTY": score.DISRUPTION_MAX_PENALTY,
            "MIN_SPEED_SAMPLES": score.MIN_SPEED_SAMPLES,
            "PEAK_CONTRADICTION_RATIO": score.PEAK_CONTRADICTION_RATIO,
            "SPEED_DOWN_WEIGHT": 3.0,
            "SPEED_UP_WEIGHT": 1.0,
            "DEGRADATION_THRESHOLD_RATIO": 0.6,
            "DEGRADATION_MAX_PENALTY": 35.0,
            "INDEX_WORST_WEIGHT": score.INDEX_WORST_WEIGHT,
            "OUTAGE_STATES": list(score.OUTAGE_STATES),
            "WAN_INVERSION_TOLERANCE_MS": score.WAN_INVERSION_TOLERANCE_MS,
            "DRAIN_TOLERANCE": score.DRAIN_TOLERANCE,
            "DRAIN_MAX_S": score.DRAIN_MAX_S,
            "PRESSURE_BUSY_MS": score.PRESSURE_BUSY_MS,
            "PRESSURE_CONGESTED_MS": score.PRESSURE_CONGESTED_MS,
            "notes": {
                "JITTER_WEIGHT": "inline literal in lag_ms (p75 + 1.5*jitter + loss*loss_cost_ms(p75)); verified behaviourally at generation",
                "ALL_LOST_LAG_MS": "inline literal in lag_ms: p75 None with loss >= 1.0 returns 1500.0, a scoring sentinel never displayed; loss < 1.0 with no p75 returns None",
                "SPEED_DOWN_WEIGHT/SPEED_UP_WEIGHT": "inline weights 3:1 in speed_absolute and the plan basis of speed; upload weight only when up_mbps is known",
                "DEGRADATION_THRESHOLD_RATIO/DEGRADATION_MAX_PENALTY": "inline in degradation_penalty: no penalty at ratio >= 0.6, linear to 35 points at ratio 0",
                "rounding": "lag_ms, lag_band, responsiveness, reliability, speed*, degradation_penalty, pressure.queue_ms round to 1 decimal; wan_from to 2; index is int(round(x)); these use Python round-half-even. drain_after_load.ms rounds upper bounds up and lower bounds down to whole milliseconds",
                "index": "worst component owns INDEX_WORST_WEIGHT, the mean of the rest owns the remainder; a single component is itself; missing components are skipped, not scored",
            },
        },
        "series": {
            "WINDOW_S": series_window,
            "PING_INTERVAL_FLOOR_S": 0.2,
            "PENDING_GRACE_RULE": "interval_s * 2.5 + 1.0 (a pending probe older than this is a loss, stamped at the time it was first seen pending)",
            "TCP_INTERVAL_FLOOR_S": 0.25,
            "TCP_CONNECT_TIMEOUT_S": TcpProbe.CONNECT_TIMEOUT_S,
            "STATS_DECIMALS": 2,
            "P50": "statistics.median over the sorted replies (mean of the two middle values on an even count)",
            "P75_P95": "nearest_rank(sorted, p) = sorted[min(n-1, max(0, round_half_even(p*(n-1))))]",
            "JITTER": "mean absolute difference between consecutive replies in sample order (RFC 3550 IPDV), lost samples skipped; 0.0 with fewer than two replies",
            "LOSS": "lost / total over the window; None on an empty window",
            "LAST": "the newest reply's rtt; None when nothing replied",
            "MAX": "the largest reply",
            "sample": "[t_seconds, rtt_ms_or_null, loaded_bool]; a two-element sample reads as idle",
        },
        "bench": {
            "DEAD_PENALTY": DEAD_PENALTY,
            "ACTIVE_N": Bench.ACTIVE_N,
            "WINDOW_S": Bench.WINDOW_S,
            "RESELECT_EVERY_S": Bench.RESELECT_EVERY_S,
            "MIN_SAMPLES": Bench.MIN_SAMPLES,
            "MARGIN": Bench.MARGIN,
            "CONSECUTIVE_WINS": Bench.CONSECUTIVE_WINS,
            "FLAP_WINDOW_S": Bench.FLAP_WINDOW_S,
            "FLAP_LIMIT": Bench.FLAP_LIMIT,
            "QUARANTINE_S": Bench.QUARANTINE_S,
            "DEAD_AT": Bench.DEAD_AT,
            "PENALTY": "DEAD_PENALTY*loss + (p95 - p50) + 0.1*p50; None below MIN_SAMPLES; p50 None -> DEAD_PENALTY*loss if loss > 0 else None; p95 None -> spread 0",
            "MERGED_STATS": "each seated instrument weighs 1/n_replies per reply; percentiles are the weighted nearest rank over the pool (cum >= p*n_instruments - 1e-9); jitter is the mean of per-instrument IPDVs; loss is the mean of per-instrument loss rates; one instrument reduces to series.stats exactly; empty lists are dropped first",
        },
        "leg": {
            "OUTAGE_AFTER_S": daemon.OUTAGE_AFTER_S,
            "DISRUPTION_AFTER_S": daemon.DISRUPTION_AFTER_S,
            "MIN_LOST_SAMPLES": daemon.MIN_LOST_SAMPLES,
            "LEG_STALE_S": daemon.LEG_STALE_S,
            "LEG_STREAM_WINDOW_S": daemon.LEG_STREAM_WINDOW_S,
            "NOTIFY_AFTER_S": daemon.NOTIFY_AFTER_S,
            "EVENT_KINDS": ["outage", "disruption", "gateway-quiet", "icmp-quiet",
                            "rate-drop", "kick", "drop", "roam", "associate", "info"],
            "QUIET_KIND": {"wan": WanEventArbiter.QUIET_KIND, "local": LocalEventArbiter.QUIET_KIND},
            "QUIET_DETAIL": {"wan": WanEventArbiter.QUIET_DETAIL, "local": LocalEventArbiter.QUIET_DETAIL},
            "OUTAGE_DETAIL": {"wan": WanEventArbiter.OUTAGE_DETAIL, "local": LocalEventArbiter.OUTAGE_DETAIL},
            "ALARM": {"wan": list(WanEventArbiter.ALARM), "local": list(LocalEventArbiter.ALARM)},
            "RECOVERED": {"wan": list(WanEventArbiter.RECOVERED), "local": list(LocalEventArbiter.RECOVERED)},
        },
        "load": {
            "MIN_LOAD_SPLIT_SAMPLES": daemon.MIN_LOAD_SPLIT_SAMPLES,
            "MIN_PLAUSIBLE_INFLATION": daemon.MIN_PLAUSIBLE_INFLATION,
            "TRAFFIC_FLOOR_BPS": LinkWatch.TRAFFIC_FLOOR_BPS,
            "BUFFERBLOAT_WINDOW_S": bloat_window,
            "THROUGHPUT_WINDOW_S_DEFAULT": Config.SCHEMA["throughputWindowS"][0],
            "LOAD_TAG": "a probe is tagged loaded when rx_bps + tx_bps over the throughput window >= TRAFFIC_FLOOR_BPS at the moment its sample lands",
        },
        "probes": {
            "PROBE_INTERVAL_MS_DEFAULT": Config.SCHEMA["probeIntervalMs"][0],
            "PROBE_INTERVAL_MS_RANGE": [int(lo), int(hi)],
            "TCP_PROBE_INTERVAL_S": daemon.TCP_PROBE_INTERVAL_S,
            "TCP_PROBE_PORT": daemon.TCP_PROBE_PORT,
            "STANDBY_FACTOR": daemon.STANDBY_FACTOR,
            "BENCH_EVAL_EVERY_S": daemon.BENCH_EVAL_EVERY_S,
            "LOOP_TICK_S": tick,
            "LIVE_STATS_WINDOW_S": live_window,
            "MINUTE_STATS_WINDOW_S": minute_window,
            "DEFAULT_POOL": [
                ["icmp-anchor", "icmp", "<anchor>"],
                ["tcp-anchor", "tcp", "<anchor>:443"],
                [f"tcp-{daemon.CF_EDGE_HOST}", "tcp", f"{daemon.CF_EDGE_HOST}:443"],
                [f"tcp-{daemon.DIVERSITY_HOST}", "tcp", f"{daemon.DIVERSITY_HOST}:443"],
            ],
            "DEFAULT_ANCHOR": Config.SCHEMA["internetAnchor"][0],
        },
        "content_check": {
            "CHECK_SETTLE_S": daemon.CHECK_SETTLE_S,
            "CHECK_DEFER_MAX_S": daemon.CHECK_DEFER_MAX_S,
            "PEAK_FRESH_S": daemon.PEAK_FRESH_S,
            "CONTENT_RETRY_S": daemon.CONTENT_RETRY_S,
            "INTERVAL_MIN_DEFAULT": Config.SCHEMA["contentSpeedIntervalMin"][0],
            "CONTENT_TARGET_S": speedtest.CONTENT_TARGET_S,
            "CONTENT_STREAM_FLOOR": speedtest.CONTENT_STREAM_FLOOR,
            "CONTENT_DOWN_STREAM_CAP": speedtest.CONTENT_DOWN_STREAM_CAP,
            "CONTENT_UP_STREAM_CAP": speedtest.CONTENT_UP_STREAM_CAP,
            "STREAMS": ct["streams"].default,
            "SPEED_MEDIAN_OF_LAST": median_n,
            "SPEED_TESTS_CONSIDERED": tests_limit,
            "BASELINE_DAYS": bs["days"].default,
            "BASELINE_MIN_SAMPLES": bs["min_samples"].default,
            "BASELINE_PERCENTILE": p90,
            "BASELINE_SCOPE": "this network only; no cross-network fallback for the degradation penalty",
            "PEAK_STREAMS": speedtest.PEAK_STREAMS,
            "PEAK_TARGET_S": speedtest.PEAK_TARGET_S,
        },
        "socket_timing": {
            "MIN_LATENCY_BYTES": apps.MIN_LATENCY_BYTES,
            "MAX_PLAUSIBLE_RTT_MS": apps.MAX_PLAUSIBLE_RTT_MS,
            "RTT_INVERSION_TOLERANCE_MS": apps.RTT_INVERSION_TOLERANCE_MS,
            "QUEUE": "queue_ms = srtt - minrtt per socket; raw srtt is never a verdict",
        },
        "minute_row": {
            "SAMPLE_COLUMNS": list(SAMPLE_COLUMNS),
            "EXTRA_COLUMNS": ["iface", "network", "probes"],
            "RECORDED_NOT_SCORED": ["local_p75", "local_max", "wan_p75", "wan_max"],
            "MINUTE_DAYS": pr["minute_days"].default,
            "HOUR_DAYS": pr["hour_days"].default,
            "HOUR_ROLLUP": "means of the minute columns; an hourly percentile or max is a mean of sixty and is labelled so; a two-network hour is labelled ''",
            "UNWATCHED_GAP_S": ref_store.UNWATCHED_GAP_S,
            "UNWATCHED": "gaps are read off the minute rows with ts in [int(now - seconds) - 60, int(now)], in order, then `now` as a final watched sentinel: edge starts at now - seconds; a timestamp more than UNWATCHED_GAP_S past edge closes a gap (edge, min(ts, now)); then edge = max(edge, ts + 60), so a row proves only its own minute",
            "OUTAGE_STATS_UNWATCHED": "each outage or disruption is clipped to [now - seconds, now], then loses its overlap with every unwatched gap; one with no length left is skipped (not counted, not charged); both fractions are shares of seconds minus the gaps, 0.0 when that is not positive",
        },
        "reachability": {
            "CHECK_EVERY_S": CaptiveWatch.CHECK_EVERY_S,
            "RECHECK_OPEN_S": CaptiveWatch.RECHECK_OPEN_S,
            "CONFIRM_AFTER": CaptiveWatch.CONFIRM_AFTER,
            "scope": "reference only; captive-portal detection is not required by phase 1a",
        },
        "link_events": {
            "LOW_FRACTION": LinkWatch.LOW_FRACTION,
            "RECOVER_FRACTION": LinkWatch.RECOVER_FRACTION,
            "SUSTAIN_S": LinkWatch.SUSTAIN_S,
            "GAP_SAMPLES": LinkWatch.GAP_SAMPLES,
            "ROAM_FOLLOW_S": LinkWatch.ROAM_FOLLOW_S,
            "scope": "reference only; reason-code attribution does not exist off Linux, keep the timing rule and drop the claim about who ended the association",
        },
        "rules": [
            "Score None rather than invent one: a component that cannot be measured is left out of the index and said so, never scored 0 or 100.",
            "A result wrong in DIRECTION is not a result: withhold it and say why (loaded/idle ratio below MIN_PLAUSIBLE_INFLATION, a negative queueing difference, a router slower than the internet behind it).",
            "wan_from: the ISP leg is total minus local per statistic, floored at the previous statistic so it reads as a distribution; unknown local means unknown wan, never zero; local exceeding total by more than WAN_INVERSION_TOLERANCE_MS voids the subtraction; loss subtraction stays clamped at zero because local loss shows in both probes.",
            "lag_ms returns ALL_LOST_LAG_MS when everything was lost so Responsiveness lands on zero; that value is a scoring sentinel and lag_band returns None for display.",
            "The index is withheld while a leg is confirmed down (OUTAGE_STATES); a quiet spell (gateway-quiet, icmp-quiet) is not an outage and leaves it standing.",
            "A leg is only down if nothing beyond it answered during the run of silence; otherwise it is quiet: logged, warn-toned, excluded from reliability, unnotified. Escalation from quiet to outage is one-way.",
            "Silence is measured in seconds on the probe stream from the first lost sample; one lost probe is never an event at any cadence (MIN_LOST_SAMPLES); a stale stream (LEG_STALE_S) is a dead probe, not a dead line.",
            "Reliability charges everything in time: outages by duration, disruptions at DISRUPTION_TIME_WEIGHT plus DISRUPTION_RECOVERY_S each, capped at DISRUPTION_MAX_PENALTY.",
            "Reliability is charged against the time actually watched: gaps in the minute rows come off every event and off the window, and below RELIABILITY_MIN_WATCHED_S watched the component is None, never 100.",
            "Speed eligibility, not weight: under MIN_SPEED_SAMPLES the figure is shown but not counted; a fresh peak exceeding it by PEAK_CONTRADICTION_RATIO withdraws it; the peak never becomes the score.",
            "Each seated instrument counts once in the merged statistic whatever its cadence; jitter is never measured across instruments.",
            "Rounding is Python round-half-even on the exact binary value; ports implement it by formatting with the required decimals and parsing back.",
            "Nothing is paired across probes: leg statistics are subtracted distribution by distribution.",
        ],
    }
    if generated_at is not None:
        spec["generated_at"] = generated_at
    return spec
