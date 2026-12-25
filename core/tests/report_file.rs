//! The report file's golden example (`spec/conformance/report-example.json`,
//! `spec/report-v1.md`): built from `report-inputs.json` by the agent's own
//! builder, and read by the page at hopsense.net/report in its own tests,
//! so the two sides of the file are held to one document. Regenerate with
//! `REGENERATE_REPORT_EXAMPLE=1 cargo test -p hopsense-core --test report_file`
//! and commit the inputs and the example together; never edit the example
//! by hand.

use std::path::PathBuf;

use hopsense_core::reportfile::{self, Inputs};
use serde_json::Value;

fn conformance(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../spec/conformance")
        .join(name)
}

fn inputs() -> Inputs {
    let text = std::fs::read_to_string(conformance("report-inputs.json")).expect("inputs");
    serde_json::from_str(&text).expect("report-inputs.json is Inputs")
}

/// Pretty JSON with the one-space indent the inputs are written in, so the
/// two fixtures read alike and a regeneration's diff is its content.
fn pretty(v: &impl serde::Serialize) -> String {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(
        &mut out,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
    v.serialize(&mut ser).expect("serialise");
    String::from_utf8(out).expect("utf-8") + "\n"
}

#[test]
fn the_example_is_what_the_builder_makes_of_the_inputs() {
    let report = reportfile::build(&inputs());
    reportfile::validate(&report).expect("the builder's own output validates");
    let text = pretty(&report);
    let path = conformance("report-example.json");
    if std::env::var("REGENERATE_REPORT_EXAMPLE").is_ok() {
        std::fs::write(&path, &text).expect("write the example");
        eprintln!("wrote {}", path.display());
        return;
    }
    let on_disk = std::fs::read_to_string(&path).expect("the example");
    let want: Value = serde_json::from_str(&on_disk).expect("the example parses");
    let got: Value = serde_json::from_str(&text).expect("the build parses");
    assert!(
        got == want,
        "report-example.json is not what the builder makes of report-inputs.json; \
         regenerate it with REGENERATE_REPORT_EXAMPLE=1 and commit both"
    );
    // The example is a file a reader accepts, as JSON and gzipped.
    let parsed = reportfile::parse(on_disk.as_bytes()).expect("the example parses as a file");
    assert_eq!(parsed.id, "rp_00000000000000000000000000000001");
    let gz = reportfile::encode(&parsed).expect("encode");
    reportfile::parse(&gz).expect("the gzipped example parses");
}
