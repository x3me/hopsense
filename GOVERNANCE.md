# Governance

How this project is run, so you know what happens to what you send.

## Who maintains it

HopSense is made and maintained by Extreme Labs. The maintainers decide
what is built and when it is released.

## Where development happens

Development happens in Extreme Labs' own repository, beside the service
the agent can connect to. Each release lands here as one commit, tagged with
its version (`v0.1.95` here is the same code as the release of that name).
So this repository is a release behind the work in progress. Between
releases it changes only for an urgent fix or for these project documents,
and the same change is made in the development repository the same day.

## How a change lands

- **Issues** are welcome for bugs, measurements that look wrong, and ideas.
- **Pull requests** are welcome too, and run the CI here. They are not
  merged on GitHub: the next release would replace them. An accepted pull
  request is applied in the development repository with your authorship
  kept, and arrives here with the next release. The pull request is then
  closed with a note naming that release.
- `CONTRIBUTING.md` says what a change has to bring: tests, the spec and
  its vectors for a change in what a number means, `EGRESS.md` for any
  new destination, and the third-party notices for a new dependency.

## How decisions are recorded

A rule the code depends on is written up in `design/`, with its reasons
and its numbers, and the code cites the note. The scoring model's index and
pillars are fixed by the behaviour spec in `spec/`, and its golden vectors
hold every implementation to the same answers. A proposal to change what a
number means comes with the evidence, and changes the spec and the vectors
in the same commit.

## Security

Please report a vulnerability privately, as `SECURITY.md` describes, not in
a public issue. Fixes ship in a release, and the advisory follows it.

## Licence and name

The code is licensed under MIT OR Apache-2.0, at your option
(`LICENSE-MIT`, `LICENSE-APACHE`), and contributions are taken under the
same terms (`CONTRIBUTING.md`). The licences cover the code. They grant
no right to the HopSense name or logo.
