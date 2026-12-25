#!/usr/bin/env python3
"""Prove spec/ against the Nexthop reference implementation.

Re-runs every golden vector through the reference and compares with the
recorded expectation (the same comparison rule the ports use: numbers
within `tolerance`, null never equal to a number, bools exact). Also
rebuilds the constants of behavior-spec.json from the live modules and
diffs them against the file, so a constant that drifted in the reference
is caught before a port copies the stale one.

    python3 tools/check-vectors.py            # all files
    python3 tools/check-vectors.py score      # files whose name contains 'score'

Exit status 1 on any failure. This is the Nexthop-side runner; the Rust
core and the Go scorer carry their own runners over the same files.
"""

import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import vectorlib as V  # noqa: E402


def check_file(path):
    doc = json.loads(path.read_text())
    function, tol = doc["function"], doc["tolerance"]
    failures = []
    n = 0
    for c in doc["cases"]:
        n += 1
        try:
            actual = V.run_case(function, c)
        except Exception as e:  # a crash is a failure with a name
            failures.append(f"{c['name']}: raised {type(e).__name__}: {e}")
            continue
        if function in V.STATEFUL:
            for i, (step, a) in enumerate(zip(c["steps"], actual)):
                for m in V.compare(step["expected"], a, tol):
                    failures.append(f"{c['name']} step {i}: {m}")
            if len(actual) != len(c["steps"]):
                failures.append(f"{c['name']}: {len(actual)} results for {len(c['steps'])} steps")
        else:
            for m in V.compare(c["expected"], actual, tol):
                failures.append(f"{c['name']}: {m}")
    return n, failures


def check_spec():
    path = V.SPEC_DIR / "behavior-spec.json"
    on_disk = json.loads(path.read_text())
    generated_at = on_disk.pop("generated_at", None)
    live = json.loads(json.dumps(V.build_spec(), sort_keys=True))
    on_disk = json.loads(json.dumps(on_disk, sort_keys=True))
    mismatches = V.compare(on_disk, live, 0.0)
    return generated_at, mismatches


def main(argv):
    filt = argv[1] if len(argv) > 1 else ""
    files = sorted(p for p in V.VEC_DIR.glob("*.json") if filt in p.name)
    if not files:
        sys.exit(f"no vector files matching {filt!r} under {V.VEC_DIR}")
    ok = True
    total = 0
    for path in files:
        n, failures = check_file(path)
        total += n
        status = "ok " if not failures else "FAIL"
        print(f"{status} {path.name:40s} {n:4d} cases" + (f"  {len(failures)} failures" if failures else ""))
        for f in failures[:20]:
            print(f"     {f}")
        if len(failures) > 20:
            print(f"     … {len(failures) - 20} more")
        ok = ok and not failures
    if not filt:
        generated_at, mismatches = check_spec()
        if mismatches:
            ok = False
            print(f"FAIL behavior-spec.json drifted from the reference ({len(mismatches)}):")
            for m in mismatches[:20]:
                print(f"     {m}")
        else:
            print(f"ok   behavior-spec.json matches the live reference (generated {generated_at})")
    print(f"{'all good' if ok else 'FAILED'}: {total} cases in {len(files)} files against "
          f"nexthop {V.nexthopd.__version__}")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main(sys.argv)
