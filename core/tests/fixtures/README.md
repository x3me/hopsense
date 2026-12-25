# Test fixtures

- `ping-replies.txt`, `ping-losses.txt` — recorded `ping -O -D` output from the
  reference implementation's test suite (private LAN addresses only), for the
  Linux fallback parser.
- `store-v<N>.sqlite` — a local history database created by schema version N
  with a few rows: two minute rows, a closed outage, an open `gateway-quiet`
  event, one content test, a `probe_config` in `meta`. **Every schema bump
  adds a fixture**: before changing `SCHEMA_VERSION`, run
  `HOPSENSE_WRITE_FIXTURE=1 cargo test -p hopsense-core --test migrations`
  on the previous version's code so the file reflects the schema being
  migrated from; `tests/migrations.rs` then opens each fixture, migrates it,
  and reads the rows back. Migrations are additive only.
