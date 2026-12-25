# On-demand support reports, version 1

Reports are optional, explicitly reviewed diagnostics. They are independent of
measurement protocol versions, and use the device's assigned sink. The shared
Rust types in `core/src/support.rs` and `conformance/support.json` define the
bounded JSON allowlist. Unknown fields and invalid values are rejected. The
maximum body is 262144 bytes, without compression. Prepared reports may be up
to seven days old; selected event windows are at most 24 hours.

An enrolled device signs `POST /support/v1/reports` using the same Ed25519
method/path/timestamp/body format as measurement ingest. It must identify itself
in both the signed header and report body. TLS validation is required outside
explicit local/private development sinks; redirects are not followed.
Revocation and signature checks apply even when the measurement-version gate
would block ingest. Status 200 returns `id` and `expires_at` (RFC3339), with
optional server metadata. Retry the exact report, including its ID; a changed
body under the same ID returns 409. Reports expire seven days after receipt;
retries never extend retention. Status 429 requests a later retry. A 404 from
an older sink means save the report locally instead. Do not echo untrusted
server response text as a local diagnostic.

A signed `GET /support/v1/reports/{id}` reads this device's report, and signed
`POST /support/v1/reports/{id}/delete` with an empty body deletes it. Expired,
deleted and foreign reports are unavailable. Browser access is owned by the
sink's authenticated home or operator dashboard; an exported unenrolled-device
report can be attached through that home.

The envelope carries a stable random `sr_` plus 32 lowercase hex ID, integer
Unix seconds, category, customer description, optional device ID, and agent or
browser evidence. There are no binary attachments. A description is deliberate
customer input, not automatically redacted. Automatic evidence uses only fixed
categories and bounded numeric status. A missing panic record is not proof that
no crash happened. Native memory dumps are not part of version 1.
