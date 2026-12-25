//! The enrolment field contract and editing rules, shared with the native GUI smoke.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use hopsense_core::enrolcode;

/// Somewhere to ask a question and somewhere to say what happened. The
/// real one is an `NSAlert`; the test one is a script.
pub trait Prompt {
    /// Ask for a link or a code, with `prefill` already in the field. A
    /// code is formatted as it is typed. `None` is Cancel.
    fn ask(&mut self, message: &str, prefill: &str) -> Option<String>;
    /// Ask for a server address, kept as it is typed: the code formatting
    /// would capitalise a host and break it into groups. `None` is Cancel.
    fn ask_server(&mut self, message: &str, prefill: &str) -> Option<String>;
    /// Say something and wait for it to be dismissed.
    fn say(&mut self, message: &str);
}

/// Code formatting is for code entries only. Preserve full links, pasted
/// messages and a URL scheme while it is being typed. Keep bad characters
/// and extra characters visible so validation can explain a typo.
pub fn format_entry(entry: &str) -> String {
    let lower = entry.to_ascii_lowercase();
    if let Some((scheme, rest)) = entry.split_once("://") {
        if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
            return format!("{}://{rest}", scheme.to_ascii_lowercase());
        }
    }
    if entry.contains("://")
        || entry.contains("/e/")
        || (entry.len() > 1 && ("https://".starts_with(&lower) || "http://".starts_with(&lower)))
    {
        return entry.to_string();
    }
    let compact: String = entry
        .chars()
        .filter(|c| !enrolcode::SEPARATORS.contains(c))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let mut formatted = String::new();
    for (i, c) in compact.chars().enumerate() {
        formatted.push(c);
        if i + 1 == enrolcode::GROUP {
            formatted.push('-');
        }
    }
    formatted
}

/// AppKit uses UTF-16 offsets. Keep editing in the middle of a code and
/// let Backspace move across the inserted separator rather than trapping it.
pub fn formatted_cursor(entry: &str, location: usize, deleting: bool) -> usize {
    let mut units = 0;
    let mut content = 0;
    for c in entry.chars() {
        if units >= location {
            break;
        }
        units += c.len_utf16();
        if !enrolcode::SEPARATORS.contains(&c) {
            content += c.len_utf16();
        }
    }
    content + usize::from(content > enrolcode::GROUP || (content == enrolcode::GROUP && !deleting))
}
