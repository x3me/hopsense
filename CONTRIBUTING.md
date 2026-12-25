# Contributing

Thank you for looking. A few rules keep this code honest; they each cost a
real bug to learn.

- **Tests are part of every change.** The model is pinned by the behaviour
  spec and golden vectors in `spec/`: a change to what a number means
  changes the spec and its vectors in the same commit, and every
  implementation must pass them. Anything with a clock gets a fake clock;
  every gate gets a test that it refuses what it should.
- **A result wrong in direction is not a result.** When a figure cannot be
  measured honestly it is withheld, with the reason, never guessed.
- **No new destination without `EGRESS.md`.** Every address the agent
  contacts is declared there first, and a test reads the sources to hold
  them to it.
- **No listening sockets, no root.** The agent runs as the signed-in user
  and talks only outward.
- **Comments say why.** What the code does is in the code; a comment says
  why it is done this way, with the evidence when there is some.

Building and testing are in `README.md` (*Build and test*). Before a pull
request, run `cargo fmt --all`, `cargo clippy --workspace --all-targets --
-D warnings` and `cargo test --workspace` from this directory.

A pull request is not merged here: an accepted one is applied in the
development repository with your authorship kept, and arrives with the next
release (`GOVERNANCE.md`).

## The licence of what you send

This code is licensed under either of the Apache License, Version 2.0
(`LICENSE-APACHE`) or the MIT License (`LICENSE-MIT`), at the user's
option. Unless you explicitly state otherwise, any contribution
intentionally submitted for inclusion in the work by you, as defined in
the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.

A dependency you add or update is held to the licences this project has
weighed, and its licence text joins `THIRD-PARTY-LICENSES.txt`: run
`tools/gen-third-party.py` and commit what it wrote. It stops, and says
why, on a licence that has not been weighed.
