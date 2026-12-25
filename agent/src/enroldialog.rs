//! "Enter link or code", from the tray.
//!
//! The decision this module encodes: a Mac subscriber has no other way
//! in. The app arrives in a disk image, is dragged to Applications and
//! opened, and until now nothing ever asked them for a code — the only
//! path was a terminal command naming a binary inside an application
//! bundle. This is the dialog that removes it.
//!
//! Everything that decides anything is in [`run`], which takes a
//! [`Prompt`] and is therefore testable on a machine with no windowing
//! system at all. The AppKit half is in `mac_dialog` and does nothing but
//! show text and hand back a string.
//!
//! Three things it does for a person who is not an engineer:
//!
//! - **It takes whatever they copied.** The link, the code, the line of
//!   the message around it. Most people copy the whole thing they were
//!   sent, and the win is in not typing at all.
//! - **It offers the clipboard.** If what is on the clipboard contains a
//!   code, the field opens with it in, visible and editable, so the
//!   common case is "open it, press Enter".
//! - **It asks for the server a code came with**, when the build knows
//!   none. A link carries its server; a code read down a phone line does
//!   not, and until 2026-10-07 a Mac could take only the link.
//! - **It names the failure.** Not one "invalid code" for everything: a
//!   code that is not well formed is theirs to re-read, a code the
//!   server will not take needs a new one, and a server that cannot be
//!   reached is neither of those.
//!
//! Only macOS has a backend for it today (`tray::ENROL_DIALOG` says so),
//! so on every other target this module is compiled and tested but never
//! called. That is deliberate: the decisions are what a Mac gets wrong
//! silently, and they are checked on every platform's CI run.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::Path;

use hopsense_core::enrolcode;

use crate::enrol::{self, Enrolled, Failure};

/// How many times the dialog comes back after something the person can
/// fix. Enough for a typo and a second look at the message; not so many
/// that a modal window becomes impossible to get out of.
pub const ATTEMPTS: usize = 3;

pub use crate::enrolentry::Prompt;
use crate::enrolentry::format_entry;
#[cfg(test)]
use crate::enrolentry::formatted_cursor;

/// What came of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Enrolled(Box<Enrolled>),
    Cancelled,
    Failed(Failure),
}

/// Offer only an enrolment link or code from the clipboard. A link must
/// retain its server address: a fresh generic build has no default sink.
///
/// The clipboard is read once, here, at the moment the dialog opens, and
/// what comes out of it is only ever shown to the person whose clipboard
/// it is. Nothing is sent anywhere until they confirm it.
pub fn prefill_from(clipboard: Option<&str>) -> String {
    let Some(text) = clipboard else {
        return String::new();
    };
    match enrol::pasted_link(text) {
        Ok(Some((sink, code))) => format!("{sink}/e/{}", enrolcode::display(&code)),
        Ok(None) => enrolcode::extract(text)
            .map(|code| enrolcode::display(&code))
            .unwrap_or_default(),
        Err(_) => String::new(),
    }
}

pub fn opening_message(brand: &str, has_sink: bool) -> String {
    if has_sink {
        return format!("Paste your enrolment link, or enter the code {brand} gave you.");
    }
    format!(
        "Paste your enrolment link to connect this Mac to {brand}, or enter your code and then the server address that came with it."
    )
}

/// The words above the server's field: the code it is for, and, on a
/// second try, what was wrong with the first.
pub fn server_message(code: &str, why: Option<&Failure>) -> String {
    let ask = format!(
        "Which server is the code {} for?\n\nType the server address that came with it, or paste the whole enrolment link.",
        enrolcode::display(code)
    );
    match why {
        Some(why) => format!("{why}\n\n{ask}"),
        None => ask,
    }
}

/// Ask, enrol, and say what happened. The only decision-making part, and
/// it touches no windowing system.
pub fn run(
    prompt: &mut dyn Prompt,
    state_dir: &Path,
    brand: &str,
    clipboard: Option<&str>,
    sink_hint: Option<&str>,
) -> Outcome {
    run_with(prompt, brand, clipboard, sink_hint, &mut |sink, code| {
        enrol::perform(state_dir, sink, code)
    })
}

/// The enrolment itself: `enrol::perform` outside tests, any server's
/// answer in them.
type Connect<'a> = dyn FnMut(&str, &str) -> Result<Enrolled, Failure> + 'a;

/// [`run`] with the enrolment passed in, so a test can answer as any
/// server would, without a network.
fn run_with(
    prompt: &mut dyn Prompt,
    brand: &str,
    clipboard: Option<&str>,
    sink_hint: Option<&str>,
    connect: &mut Connect<'_>,
) -> Outcome {
    let has_sink = sink_hint.is_some_and(|s| !s.trim().is_empty())
        || !crate::config::brand().default_sink.is_empty();
    let mut message = opening_message(brand, has_sink);
    let mut prefill = prefill_from(clipboard);
    // The server typed for a code, kept for the next code if the server
    // refuses this one: the same server is then one Enter away.
    let mut server = String::new();
    let mut last_failure = Failure::CodeRefused;
    for _ in 0..ATTEMPTS {
        let Some(entry) = prompt.ask(&message, &prefill) else {
            return Outcome::Cancelled;
        };
        let result = match enrol::resolve(&entry, sink_hint) {
            Ok((sink, code)) => connect(&sink, &code),
            // A code alone, in a build that knows no server: ask for the
            // one that came with it, as Windows' installer does in its
            // second field. An operator reads a code down a phone line,
            // and a Mac had no way to take one (2026-10-07).
            Err(Failure::NoSink) => {
                let code = enrol::bare_code(&entry).unwrap_or_default();
                match ask_server(prompt, &code, &mut server, connect) {
                    Some(result) => result,
                    None => return Outcome::Cancelled,
                }
            }
            Err(why) => {
                // Something about the entry: come back with the field as
                // they left it, shaped, and say exactly what was wrong.
                message = retry_message(&why);
                last_failure = why;
                prefill = format_entry(&entry);
                continue;
            }
        };
        match result {
            Ok(done) => {
                prompt.say(&success_message(brand, &done));
                return Outcome::Enrolled(Box::new(done));
            }
            // A code the server will not take is worth another go: the
            // person may have a second one, or have misread the message.
            Err(why @ Failure::CodeRefused) => {
                message = retry_message(&why);
                last_failure = why;
                prefill = String::new();
            }
            // Everything else is not about what they typed, and asking
            // them to type it again would be a lie about the cause.
            Err(why) => {
                prompt.say(&failure_message(&why));
                return Outcome::Failed(why);
            }
        }
    }
    prompt.say(&failure_message(&last_failure));
    Outcome::Failed(last_failure)
}

/// The second question, for a code that came without its server: asked
/// until the address is one to send the code to and something answers
/// there, a few times at most. An address nobody answers at is most likely
/// mistyped, so that is asked again too; whatever the server itself says
/// goes back to the code's question. `server` keeps what was typed. `None`
/// is Cancel.
fn ask_server(
    prompt: &mut dyn Prompt,
    code: &str,
    server: &mut String,
    connect: &mut Connect<'_>,
) -> Option<Result<Enrolled, Failure>> {
    let mut message = server_message(code, None);
    let mut last = Failure::NoSink;
    for _ in 0..ATTEMPTS {
        let typed = prompt.ask_server(&message, server)?;
        *server = typed.trim().to_string();
        let answer = match enrol::with_server(&typed, code) {
            Ok((sink, code)) => connect(&sink, &code),
            Err(why) => Err(why),
        };
        match answer {
            Err(why @ (Failure::BadSink(_) | Failure::Unreachable { .. })) => {
                message = server_message(code, Some(&why));
                last = why;
            }
            answer => return Some(answer),
        }
    }
    Some(Err(last))
}

/// The words above the field on a second attempt: what was wrong, then
/// what to do about it.
pub fn retry_message(why: &Failure) -> String {
    if matches!(why, Failure::NoSink) {
        return "The code needs a server address.\n\nPaste the whole enrolment link you were sent into this field, then click Connect.".into();
    }
    if matches!(why, Failure::BadSink(_)) {
        return format!("{why}\n\nCheck the enrolment link and try again.");
    }
    let action = if why.is_about_the_entry() {
        "Check the code and try again."
    } else {
        "Ask your provider for a new code, then try again."
    };
    format!("{why}\n\n{action}")
}

pub fn success_message(brand: &str, done: &Enrolled) -> String {
    let mut out = format!(
        "This computer is now connected to {}.\n\n{} will keep measuring in the background; \
         its icon stays in the menu bar.",
        done.tenant, brand
    );
    if done.dashboard_url.is_some() {
        out.push_str("\n\nYour own page is opening in the browser.");
    }
    out
}

pub fn failure_message(why: &Failure) -> String {
    match why {
        Failure::CodeRefused => format!("{why}"),
        Failure::Unreachable { .. } => {
            format!("{why}\n\nCheck that this computer is online, then try again.")
        }
        other => format!("{other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scripted person: each entry is what they type (or Cancel), and
    /// everything they were shown is recorded.
    struct Scripted {
        entries: Vec<Option<String>>,
        pub asked: Vec<(String, String)>,
        /// Beside `asked`: whether each question was for a server.
        pub for_server: Vec<bool>,
        pub said: Vec<String>,
    }

    impl Scripted {
        fn new(entries: &[Option<&str>]) -> Scripted {
            Scripted {
                entries: entries
                    .iter()
                    .map(|e| e.map(|s| s.to_string()))
                    .rev()
                    .collect(),
                asked: Vec::new(),
                for_server: Vec::new(),
                said: Vec::new(),
            }
        }
    }

    impl Prompt for Scripted {
        fn ask(&mut self, message: &str, prefill: &str) -> Option<String> {
            self.asked.push((message.to_string(), prefill.to_string()));
            self.for_server.push(false);
            self.entries.pop().flatten()
        }
        fn ask_server(&mut self, message: &str, prefill: &str) -> Option<String> {
            self.asked.push((message.to_string(), prefill.to_string()));
            self.for_server.push(true);
            self.entries.pop().flatten()
        }
        fn say(&mut self, message: &str) {
            self.said.push(message.to_string());
        }
    }

    fn enrolled(sink: &str) -> Enrolled {
        Enrolled {
            device_id: "d_01ABC".into(),
            sink: sink.into(),
            tenant: "Example ISP".into(),
            dashboard_url: None,
            probe_config_version: 3,
            internet_instruments: 2,
            edge_instruments: 1,
        }
    }

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn the_clipboard_prefills_the_field_when_it_holds_a_code() {
        // Everything a person is likely to have copied.
        for text in ["H7K2-9QWD", "h7k29qwd", "Your code: H7K2-9QWD"] {
            assert_eq!(
                prefill_from(Some(text)),
                "H7K2-9QWD",
                "clipboard {text:?} should prefill the field"
            );
        }
        // And nothing at all when the clipboard is something else, rather
        // than a field full of somebody's password.
        for text in ["", "hello", "https://example.com/", "1234"] {
            assert_eq!(prefill_from(Some(text)), "", "clipboard {text:?}");
        }
        assert_eq!(prefill_from(None), "");
    }

    #[test]
    fn a_copied_link_keeps_the_server_needed_by_a_fresh_installation() {
        for text in [
            "https://acme.example/e/H7K2-9QWD",
            "Your enrolment link: https://acme.example/e/H7K2-9QWD",
            "  <https://acme.example/e/h7k29qwd>  ",
        ] {
            let offered = prefill_from(Some(text));
            assert_eq!(offered, "https://acme.example/e/H7K2-9QWD");
            assert_eq!(
                enrol::resolve(&offered, None),
                Ok(("https://acme.example".into(), "H7K29QWD".into()))
            );
        }
        assert_eq!(
            prefill_from(Some("https://bad!host.example/e/H7K2-9QWD")),
            ""
        );
    }

    #[test]
    fn code_edits_capitalise_and_insert_the_separator_without_hiding_errors() {
        for (entry, expected) in [
            ("h", "H"),
            ("h7k", "H7K"),
            ("h7k2", "H7K2-"),
            ("H7K2-9", "H7K2-9"),
            ("h7k29qwd", "H7K2-9QWD"),
            ("h7k2 9qwd", "H7K2-9QWD"),
            ("H7K2-9QW0", "H7K2-9QW0"),
            ("H7K2-9QWD9", "H7K2-9QWD9"),
        ] {
            assert_eq!(format_entry(entry), expected);
        }
        for link in [
            "https://acme.example/e/h7k29qwd",
            "http://localhost:1234/e/H7K2-9QWD",
        ] {
            assert_eq!(format_entry(link), link);
        }
        assert_eq!(
            format_entry("HTTPS://acme.example/e/H7K2-9QWD"),
            "https://acme.example/e/H7K2-9QWD"
        );
        // A URL typed character by character must survive code formatting.
        let link = "https://acme.example/e/H7K2-9QWD";
        let mut field = String::new();
        for c in link.chars() {
            field.push(c);
            field = format_entry(&field);
        }
        assert_eq!(field, link);
    }

    #[test]
    fn inserting_and_deleting_around_the_separator_keeps_the_caret_usable() {
        assert_eq!(formatted_cursor("h7k2", 4, false), 5);
        assert_eq!(formatted_cursor("H7K2", 4, true), 4);
        assert_eq!(formatted_cursor("H7K2-", 5, true), 4);
        assert_eq!(formatted_cursor("H7K2-9QW", 6, false), 6);
        assert_eq!(formatted_cursor("H7K2-9QW", 2, false), 2);
    }

    #[test]
    fn cancelling_does_nothing_at_all() {
        let d = dir();
        let mut p = Scripted::new(&[None]);
        assert_eq!(
            run(&mut p, d.path(), "Acme", None, Some("https://sink.example")),
            Outcome::Cancelled
        );
        assert_eq!(p.asked.len(), 1);
        assert!(p.said.is_empty(), "a cancel says nothing afterwards");
    }

    /// The vocabulary requirement: a malformed entry is not the same
    /// message as a code the server refused, because they need different
    /// things from the person.
    #[test]
    fn a_malformed_entry_is_asked_again_with_the_reason_and_the_text_kept() {
        let d = dir();
        // Seven characters, then a cancel.
        let mut p = Scripted::new(&[Some("H7K2-9QW"), None]);
        assert_eq!(
            run(&mut p, d.path(), "Acme", None, Some("https://sink.example")),
            Outcome::Cancelled
        );
        assert_eq!(p.asked.len(), 2, "it asked again");
        let (message, prefill) = &p.asked[1];
        assert!(
            message.contains("7 characters of 8"),
            "the second ask says what was wrong: {message}"
        );
        assert!(
            message.contains("Check the code"),
            "and what to do about it: {message}"
        );
        assert!(
            !message.contains("invalid"),
            "never the word that covers everything: {message}"
        );
        assert_eq!(prefill, "H7K2-9QW", "what they typed is still there");
    }

    #[test]
    fn a_character_that_is_not_in_the_alphabet_is_named() {
        let d = dir();
        let mut p = Scripted::new(&[Some("H7K2-9QW0"), None]);
        run(&mut p, d.path(), "Acme", None, Some("https://sink.example"));
        let (message, _) = &p.asked[1];
        assert!(message.contains('0'), "{message}");
        assert!(
            message.contains(enrolcode::ALPHABET),
            "the message lists what a code may contain: {message}"
        );
    }

    /// A code read down a phone line comes without its server: a build
    /// that knows none asks for it, in a field that keeps it as typed, and
    /// sends the code there (2026-10-07; a Mac took only the link before).
    #[test]
    fn a_bare_code_asks_for_the_server_it_came_with_and_goes_there() {
        if !crate::config::brand().default_sink.is_empty() {
            return;
        }
        let mut p = Scripted::new(&[Some("h7k2 9qwd"), Some("acme.example")]);
        let mut sent = Vec::new();
        let out = run_with(&mut p, "Acme", None, None, &mut |sink, code| {
            sent.push((sink.to_string(), code.to_string()));
            Ok(enrolled(sink))
        });
        assert!(matches!(out, Outcome::Enrolled(_)), "{out:?}");
        assert_eq!(sent, [("https://acme.example".into(), "H7K29QWD".into())]);
        assert_eq!(p.for_server, [false, true]);
        let (message, prefill) = &p.asked[1];
        assert!(
            message.contains("H7K2-9QWD"),
            "the code it is for: {message}"
        );
        assert!(message.contains("server address"), "{message}");
        assert_eq!(prefill, "");
        assert!(p.said[0].contains("Example ISP"));
    }

    /// A mistyped server and one nobody answers at are asked again; a code
    /// the server refused goes back to the code, and the next code goes to
    /// the same server with one Enter.
    #[test]
    fn a_wrong_server_is_asked_again_and_a_new_code_keeps_the_server() {
        if !crate::config::brand().default_sink.is_empty() {
            return;
        }
        let mut p = Scripted::new(&[
            Some("H7K2-9QWD"),
            Some("acme example"),
            Some("acmee.example"),
            Some("acme.example"),
            Some("J3MP-4XTW"),
            Some("acme.example"),
        ]);
        let mut sent = Vec::new();
        let out = run_with(&mut p, "Acme", None, None, &mut |sink, code| {
            sent.push((sink.to_string(), code.to_string()));
            match (sink, code) {
                ("https://acmee.example", _) => Err(Failure::Unreachable {
                    host: "acmee.example".into(),
                    why: "no such host".into(),
                }),
                (_, "H7K29QWD") => Err(Failure::CodeRefused),
                _ => Ok(enrolled(sink)),
            }
        });
        assert!(matches!(out, Outcome::Enrolled(_)), "{out:?}");
        assert_eq!(p.for_server, [false, true, true, true, false, true]);
        let reason = |i: usize| p.asked[i].0.clone();
        assert!(
            reason(2).contains("acme example is not a server address"),
            "{}",
            reason(2)
        );
        assert_eq!(p.asked[2].1, "acme example", "what was typed stays");
        assert!(
            reason(3).contains("could not reach acmee.example"),
            "{}",
            reason(3)
        );
        assert!(
            reason(4).contains("did not accept that code"),
            "{}",
            reason(4)
        );
        assert_eq!(p.asked[4].1, "", "a refused code is not offered again");
        assert_eq!(p.asked[5].1, "acme.example", "the server is kept");
        assert_eq!(
            sent.last(),
            Some(&("https://acme.example".into(), "J3MP4XTW".into()))
        );
    }

    #[test]
    fn cancelling_the_server_question_does_nothing_at_all() {
        if !crate::config::brand().default_sink.is_empty() {
            return;
        }
        let mut p = Scripted::new(&[Some("H7K2-9QWD"), None]);
        let out = run_with(&mut p, "Acme", None, None, &mut |_, _| {
            panic!("nothing is sent without a server")
        });
        assert_eq!(out, Outcome::Cancelled);
        assert!(p.said.is_empty());
    }

    /// A server never typed right gives up with its own reason, and never
    /// claims a server refused a code nobody sent.
    #[test]
    fn a_server_never_given_right_gives_up_with_its_own_reason() {
        if !crate::config::brand().default_sink.is_empty() {
            return;
        }
        let mut entries = vec![Some("H7K2-9QWD")];
        entries.extend([Some("not a host"); ATTEMPTS]);
        let mut p = Scripted::new(&entries);
        let out = run_with(&mut p, "HopSense", None, None, &mut |_, _| {
            panic!("nothing is sent to an address that is not one")
        });
        assert!(
            matches!(out, Outcome::Failed(Failure::BadSink(_))),
            "{out:?}"
        );
        assert!(!p.said[0].contains("expired"), "{}", p.said[0]);
        assert!(p.said[0].contains("not a server address"), "{}", p.said[0]);
    }

    /// A build that carries its server takes the code alone, and never
    /// asks for one.
    #[test]
    fn a_build_with_its_server_never_asks_for_one() {
        let mut p = Scripted::new(&[Some("H7K2-9QWD")]);
        let out = run_with(
            &mut p,
            "Acme",
            None,
            Some("https://sink.example"),
            &mut |sink, _| Ok(enrolled(sink)),
        );
        assert!(matches!(out, Outcome::Enrolled(_)), "{out:?}");
        assert_eq!(p.for_server, [false]);
    }

    #[test]
    fn the_three_kinds_of_failure_say_three_different_things() {
        let malformed = retry_message(&Failure::NotACode(enrolcode::CodeError::TooShort(7)));
        let refused = retry_message(&Failure::CodeRefused);
        let unreachable = failure_message(&Failure::Unreachable {
            host: "acme.example".into(),
            why: "timed out".into(),
        });
        assert!(malformed.contains("Check the code"), "{malformed}");
        assert!(refused.contains("new code"), "{refused}");
        assert!(refused.contains("used"), "{refused}");
        assert!(unreachable.contains("online"), "{unreachable}");
        // Three distinct sentences, none of them "invalid code".
        for m in [&malformed, &refused, &unreachable] {
            assert!(!m.to_lowercase().contains("invalid"), "{m}");
        }
        assert_ne!(malformed, refused);
        assert_ne!(refused, unreachable);
    }

    #[test]
    fn the_opening_words_offer_the_link_as_well_as_the_code() {
        let m = opening_message("Acme", false);
        assert!(m.contains("Acme"));
        assert!(m.contains("link"), "{m}");
        assert!(m.contains("server address"), "{m}");
        assert!(opening_message("Acme", true).contains("enter the code"));
    }

    #[test]
    fn the_success_words_name_the_provider_and_the_page() {
        let done = Enrolled {
            device_id: "d_01ABC".into(),
            sink: "https://sink.example".into(),
            tenant: "Example ISP".into(),
            dashboard_url: Some("https://sink.example/d/x".into()),
            probe_config_version: 3,
            internet_instruments: 2,
            edge_instruments: 1,
        };
        let m = success_message("Acme", &done);
        assert!(m.contains("Example ISP"), "{m}");
        assert!(m.contains("menu bar"), "{m}");
        assert!(m.contains("page is opening"), "{m}");
        let mut no_page = done.clone();
        no_page.dashboard_url = None;
        assert!(!success_message("Acme", &no_page).contains("page is opening"));
    }

    /// A dialog that can be re-opened for ever is a dialog somebody gets
    /// stuck in. It gives up after a bounded number of tries and says so.
    #[test]
    fn it_gives_up_rather_than_asking_for_ever() {
        let d = dir();
        let entries: Vec<Option<&str>> = vec![Some("H7K2-9QW"); ATTEMPTS + 3];
        let mut p = Scripted::new(&entries);
        let out = run(&mut p, d.path(), "Acme", None, Some("https://sink.example"));
        assert_eq!(p.asked.len(), ATTEMPTS);
        assert!(matches!(out, Outcome::Failed(_)));
        assert_eq!(p.said.len(), 1, "and it says so once on the way out");
    }
}
