# Security

HopSense's agent runs as the signed-in user, opens no listening socket, sends
only to the destinations in `EGRESS.md`, and installs only updates signed by
the release key compiled into it. If you find a way around any of that, or
anything else that puts a person's computer or data at risk, please report it
privately: use GitHub's private vulnerability reporting on this repository
(**Security › Report a vulnerability**), not a public issue.

Please include:

- the version (`hopsense-agent --version`) and the operating system;
- what an attacker could do, and what they need to do it;
- the steps to reproduce, or a proof of concept.

We will acknowledge the report, keep you informed while it is fixed, and
credit you in the release notes unless you would rather not be named.
