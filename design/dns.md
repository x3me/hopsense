# Name lookups: what the agent asks, what it records, and what it says

The agent watches DNS with three observed instruments: `dns` (a fresh name
through the system resolver), `dns-common` (names a resolver holds warm,
asked of the configured servers directly) and `http` (time to first byte by
phase). None of them enters a leg, a pillar or the index. When fresh names
stop resolving while both legs answer, the agent opens a `dns-failing`
interval, says so in the tray and the panel, and asks the servers directly to
say whose DNS server is down.

Evidence tiers: `[V]` verified against a primary source, `[R]` our own code
or measurements, `[I]` inference.

## 1. The TCP clock starts after the lookup

`tcp::handshake` (`core/src/probe/tcp.rs`) resolves the target first and
times only the connect. Until 2026-09-13 the clock started before the
lookup, as the reference implementation's does (it resolves inside its
connect call), so a resolver cache miss on a hostname target would have read
as handshake latency under the internet leg: a DNS delay published as the
ISP's round trip.

- The daemon hands the function the address vetted at rebuild, and an IP
  literal never touches the resolver, so no published figure carried the
  fault `[R]`. A name passed by any caller now cannot carry it either.
- A test pins it: a 480 ms lookup before an 8 ms handshake records 8 ms. A
  name that stops resolving put nothing on the wire and is
  `Handshake::Unresolved`, a loss and never a connect.
- The direction of the change is lower or equal, never higher. No spec
  constant, golden vector or conformance fixture moved.

## 2. `dns`: a fresh name through the system resolver

`core/src/probe/dns.rs`. Every `DNS_PROBE_INTERVAL_S` (5 s) the agent looks
up `<16 hex digits>.<zone>` through `getaddrinfo`, the call applications use
(Rust's standard library resolves through it on every platform `[V]`). So
the figure includes whatever the machine's applications meet: the
platform's stub and cache, the router's forwarder, the recursive server, and
the walk to the zone's authoritative servers. The served example zone is
`dns.hopsense.net` (`EGRESS.md`).

**Why a fresh label.** A name nobody has asked for cannot be in a positive
cache, so the time is the resolver resolving. A popular name times a cache.
The label is 64 random bits and carries nothing about the device.

**Why a wildcard and an unsigned zone.** An unknown name under a zone with
no records is NXDOMAIN, and resolvers may answer later names from a cached
denial (negative caching, RFC 2308 `[V]`). A validating resolver may also
synthesise answers from cached NSEC records without asking (RFC 8198, which
requires DNSSEC `[V]`). So the zone answers every label from a wildcard
(TTL 60) and stays unsigned. If the zone is ever signed, this instrument
must be checked again before it is trusted `[I]`.

**What counts.**

- A reply: an answer inside the documentation ranges the wildcard is
  published with, 192.0.2.0/24 (RFC 5737) and 2001:db8::/32 (RFC 3849)
  (`answer_is_ours`). The answer is never connected to.
- A loss: a failure, no answer by `DNS_TIMEOUT_S` (4 s), or an answer
  outside those ranges. A rewriting resolver or a sign-in page has not
  resolved this name, however fast it answered.
- A lookup the stub retried on its timer is a loss, by the TCP
  instrument's relative rule (baseline median plus 900 ms). Stub resolvers
  retry on fixed timers of a second or more, so a second-attempt answer is a
  timer plus a round trip, not the resolver's speed.
- A lookup still out is a loss (since 2026-09-14). The platform call cannot
  be cancelled, so the lookup runs on a helper thread and is abandoned at
  the deadline. While it is still out no new one starts, and each sample it
  blocks is recorded as lost (`Lookup::Busy`): the resolver has left a
  question unanswered. Before this, those samples recorded nothing, and a
  home whose resolver stopped answering for eight minutes read four of them
  as minutes with no lookups at all `[R]`. Only a helper thread this machine
  failed to start records nothing (`Lookup::NotAsked`), because that failure
  is ours.

**Cadence.** Twelve lookups a minute is enough for a minute median and p95.
That is about 17,000 lookups a day, far below what browsing makes `[I]`. The
probe-rate cap counts it at 0.2 a second.

**Rules on the wire** (`spec/protocol-v1.md`). Kind `dns` takes a zone and
no port, `sni` or path, is observed only, and is served to agents from
0.1.15. The zone is never resolved at rebuild, since its apex may have no
records. The default key is `dns-resolver`.

**A risk to watch** `[I]`: a router that filters documentation-range
answers (DNS-rebinding protection) would make the instrument all loss while
the internet leg is healthy. Section 5's arming rule keeps that from ever
reading as a failure.

## 3. `http`: time to first byte by phase

`core/src/probe/http.rs`. One `GET` of a configured path on a configured
host every 60 s, to the address vetted at rebuild (the served example is
`https://one.one.one.one/cdn-cgi/trace`). Every request is a new TCP
connection and a full TLS handshake, with `Connection: close`, no
keep-alive, no pool and no TLS session resumption, so every sample pays what
a first visit to a site pays. At most 1 KB of the answer is read; redirects
are not followed. The `http` target must be the name its certificate is for,
and `path` is required for this kind and refused on any other.

- **Phases**: `connect`, `tls`, `wait` (request written to first byte), and
  the figure, connect start to first byte. Name resolution is excluded; it
  is the `dns` instrument's figure. The minute's `observed` entry keeps the
  flat statistic and adds `phases`, additive, so an older sink decodes the
  total as before.
- **A loss**: a connect or TLS failure, no response by the deadline (3 s
  connect, 5 s per read or write), a malformed status line, or a status
  outside 200 to 299. A connect past 900 ms is neither latency nor loss:
  at one request a minute the TCP rule's baseline never forms, which is the
  same "unknown" the TCP instrument gives before its baseline exists.
- **Why a minute**: one request costs about 4.7 KB of TLS payload `[R]`. One
  a minute is about 7 MB a day; one every 5 s would be twelve times that.

**The content check's first request.** Before its warm-up the speed check
makes one small request on a fresh connection to its own host (the warm-up's
own path, so nothing new is contacted) and records `dns_ms`, `connect_ms`,
`tls_ms`, `wait_ms` and `ttfb_ms` on the test record, each absent when not
measured. A connect at or past the internet leg's idle median plus 900 ms is
a SYN retransmit: `connect_ms` and every figure containing it are withheld,
and `dns_ms` stands. The throughput figures are untouched.

## 4. `dns-common`: how DNS feels while browsing

`core/src/probe/dns_common.rs`, decided 2026-09-20, served from 0.1.26.
`dns` answers "does resolving work at all", with a cache miss every time.
`dns-common` answers "how does DNS feel while browsing": names real browsing
asks, sent to the configured servers directly, so this machine's cache is
bypassed and the server's cache counts. Read together, a cache hit is close
to the round trip to the resolver, and a cache miss is its recursion. A slow
resolver and a slow recursion are different faults.

- **The names**: one fixed list in `spec/dns-common.json`, ten popular
  names, the same on every device so figures compare, asked in rotation,
  one per sample. A device never customises it.
- **The client**: every `DNS_COMMON_INTERVAL_S` (10 s), one UDP query, type
  `A`, recursion desired, a random 16-bit id, to port 53. The answer is read
  into a 512-byte buffer (`ANSWER_MAX`) and parsed no further than the
  header and the first answer record. The reading is the query's round
  trip. The parser has unit tests over every truncation length and pointer
  loops, and property tests over its bytes.
- **A loss**: no datagram in `DNS_COMMON_TIMEOUT_S` (2 s), an id or question
  that does not match, an `RCODE` other than 0, no answer record, a datagram
  after the deadline (`Loss::Late`), or no resolver configured at all, which
  a page reads as "no resolver reached" and never as a fast answer. No retry
  of our own. Any address in the answer is accepted: a popular name has
  many.
- **A refused send** (socket, bind or send error) moves to the next server
  within the same sample. Only every server refusing is this machine's
  refusal, blocked after two samples like every other probe's, and never a
  loss (since 0.1.49). A machine whose list held IPv6 servers on a network
  with no IPv6 route read blocked for hours while both IPv4 servers answered
  `[R]`; that is the case the rule fixes.
- **The servers** (`platform::resolvers`, `core/src/platform/resolvers.rs`):
  Linux `/etc/resolv.conf`, or `/run/systemd/resolve/resolv.conf` when the
  first names only the systemd-resolved stub (the stub caches, and would be
  this machine's cache again); macOS `/etc/resolv.conf`, else `scutil
  --dns`; Windows the DNS servers of the interface the default route uses,
  which under a full-tunnel VPN is the tunnel, the adapter the system
  actually asks. Loopback and link-local servers are skipped except the
  systemd case. The list is read at every rebuild and every
  `RESOLVERS_REREAD_S` (60 s), so a server change with no route change (a
  VPN's DNS) is seen within a minute.
- **Wire**: no `target` key at all; observed only; the probe-rate cap counts
  it at 0.1 a second. The minute's `observed["dns-common"]` has the same
  statistic as `dns`.

## 5. Which DNS server each minute asked

`core/src/probe/dns_server.rs`, decided 2026-12-10. A probe on a VM had two
servers configured. One lost datagram moved `dns-common` from the first to
the second, and it stayed there for twenty hours, reading about 0.3 ms
instead of about 5 ms, with nothing in the row or on any page saying the
server had changed `[R]`. A fifteenfold change in a figure from one lost
packet, unlabelled, is a result wrong in meaning.

**Back to the first after an hour.** `ResolverPool` notes when it left the
first server and asks the first again once `FALLBACK_HOLD_S` (3600 s) has
passed on the awake clock. A first that still yields nothing moves on at
once and starts a new hour. Coming round the list, a new list, or a clock
that stepped back ends the hold.

**The minute row says whom it asked.** Each DNS instrument's thread writes
every recorded sample's server into a trail the loop reads at the minute's
flush. Beside the statistic in `observed["dns-resolver"]` and
`observed["dns-common"]`:

- `whose`: `vpn` (reached through a tunnel that is not the physical default
  route), `router` (the router's own address), `public` (a public operator's
  published address, the list pinned in `spec/conformance/dns-server.json`
  so the agent and the sink cannot part), else `server`.
- `changed`: `true` when the minute's samples went to more than one server,
  or the configured list read within the minute differed from the last.
- `resolver`: the address, only when allowed. For `dns-common` it is the
  server the samples went to. For `dns` it is the system's first configured
  server, because the agent cannot see which server answered a lookup made
  through the system, and the field never claims it did.

**The configuration says which** (`dns_server` in the probe configuration,
`spec/protocol-v1.md`): `"whose"` sends `whose` and `changed`; `"address"`
adds `resolver`. Absent, the agent sends nothing new, because a sink from
before this refuses a word inside `observed` and would reject the whole
minute. The sink serves the word by the kind of tenant (a hosted home gets
`whose`, since a server set by hand or a VPN's can say more about a person
than the figure needs) and never stores it. A change of the word alone
rebuilds no probe. The trail starts over at every rebuild, so a rebuild's
move back to the first server shows as the next minute's server differing.

The pages break a DNS chart's line where the server changed and name the
server in the tooltip.

## 6. `dns-failing`: names fail while the legs answer

`core/src/probe/dns.rs` (`FailWatch`), decided 2026-09-14. A home's router
and every scored probe answered for eight minutes while most of the
internet did not: two large content networks answered, little else did, and
the laptop whose resolver sat past that break could open almost nothing.
The index read 95 and the tray said so `[R]`. Something a person sees must
react when names fail and the legs answer.

**The rule.**

- **Opens** when the `dns` instrument's newest samples are a run of at
  least `FAILING_MIN_LOSSES` (3) failed lookups spanning at least
  `FAILING_AFTER_S` (10 s, two intervals), dated at the run's first failure.
- **Closes** at the first answered lookup. A newest failure older than
  `FAILING_STALE_S` (14 s: two intervals and a deadline) is no longer
  watched, and the interval closes at that failure.
- **Armed per network**: only where the instrument has answered during this
  run, by network fingerprint. A server that never answers our zone (the
  filter risk in section 2) would otherwise read as a permanent failure, a
  result wrong in direction. The cost: an agent started during a failure, or
  moved to a new network during one, says nothing until names have worked
  there once.
- **Arbitrated against the legs**: nothing opens while either leg is in a
  confirmed outage; a run under way when one is confirmed is dropped rather
  than dated back into it; an open interval closes when one is confirmed.
  Names failing inside an outage are the outage's, already said.
- **Seams**: never opened inside the wake window; closed at the last
  watched moment across a gap, a clock step or a pause; left open across a
  rebuild, whose new instrument carries the same stream (see
  `unwatched-time.md`).

**Wire.** Kind `dns-failing`, severity `warn`, on no leg (both legs
answered, which is the point; the sink refuses a leg), detail "Name lookups
failed while the router and the internet answered".

**What a person sees** (`spec/verdict.json` 1.5.0, `lookups`). The tray's
line "Name lookups failing", its tooltip "most websites won't open", an
amber ring with a centre dot while it lasts. It outranks every blame
sentence; only a confirmed outage outranks it. The panel takes the line as
its headline and puts the notice under the path, where every leg reads
healthy.

**What does not change.** The index and its pillars are a port of the
reference and closed, so the words, the mark and the event carry the
failure instead: a green score beside websites that will not open was the
complaint, so the mark changes and the number does not. The per-app
verdicts are decided over windows that minutes of failing names do not move
honestly, and a `dns` dimension would withhold Browsing on every agent
without the instrument. It is this machine's resolver: two machines in one
home that ask different servers can read the same outage differently, and
each says what its own applications met. A browser using its own
DNS-over-HTTPS may still open pages while the system resolver fails `[I]`.

## Which DNS server

`core/src/probe/dns_check.rs`, decided 2026-11-04, released in 0.1.73. A
laptop whose VPN set a server nothing could reach, not even through the VPN,
read "Name lookups failing: most websites won't open". That was right and
no help: it said neither why nor what to do.

**The check** (off the loop, `ContentRunner::lookup_check`). While
`dns-failing` is open, once as it opens and then every `CHECK_EVERY_S`
(60 s), the agent asks at once the first `MAX_CONFIGURED` (3) servers the
system lists (read as for `dns-common`) and the two public resolvers in
`PUBLIC`, `1.1.1.1` and `8.8.8.8`. Two operators, so one operator's own
outage cannot read as every public server failing. Each gets its own fresh
label under the `dns` zone, over UDP 53, with `dns-common`'s client and a
2 s deadline (`CHECK_TIMEOUT_S`), so no answer comes from a cache. An answer
counts only when it is the zone's own documentation-range address
(`answer_is_ours`): a sign-in page's DNS that answers every name with its
own address has answered without resolving. A query that cannot leave the
machine (no route for its family) asked nothing and is left out. The route
to each configured server is read locally (`platform::egress`) and judged
against the physical default route. Declared in `EGRESS.md`.

**The rule** (`diagnose`), which says something only where the answers
settle it:

| This machine's server | Public servers | Cause |
|---|---|---|
| silent | one or both resolve | `silent` |
| answers without resolving (an error code, no record, another address) | one or both resolve | `refused` |
| silent | both silent | `blocked` |
| answers directly | any | nothing: the failure is not that server's |
| any | answer with an error, or could not be sent to | nothing: our zone's own servers may be down, or there is no IPv4 route |

When nothing is settled, the 1.5.0 words stay.

**Whose**: `vpn` when the question leaves through a tunnel that is not the
physical default route, `router` when the server is the router's own
address, else `server` ("Your DNS server"). An address on the network, the
provider's and one set by hand cannot be told apart from this machine, so
it is not named further.

**Where it is said** (`spec/verdict.json` 1.20.0, `lookups.causes`). The
headline says whose server is down: the tray's line ("VPN DNS not
answering"), the tooltip and the panel's headline ("Your VPN's DNS server
isn't answering: most websites won't open"), the notification's body. The
panel's note under the path gives the server's address and for how long.
The public servers that answer are a fact behind the note's (i) only
("Public DNS answers from this computer: …"), never in a headline, a menu
line or a notification: a build an ISP hands its subscribers should not tell
them to leave its resolver in the words they see first. The local MCP's
`status` carries the (i)'s lines too, since the person is asking about this
computer. The index, the legs and the interval's opening and closing are
untouched.

**The event** closes with one of seven details (`lookups.causes.event`):
`silent` and `refused`, each for `vpn`, `router` and `server`, and
`blocked`. Each extends the event's own sentence and carries no address. A
sink shows a known detail in its own words and any other as the plain
sentence, so an older sink needs no deploy first.

**Not done**: telling a provider's server from one set by hand (the agent
knows no AS numbers), IPv6 public resolvers, and DNS over HTTPS.
