//! The enrolment code, in one place.
//!
//! A code is [`LENGTH`] characters from [`ALPHABET`], shown in groups of
//! [`GROUP`]. The sink is the authority on what a valid code is; these
//! constants and [`normalise`] are its counterpart here, and
//! `spec/conformance/codes.json` is what keeps them the same thing. Two
//! notions of "a valid code" is how a person is told that a good code is
//! bad, and this module exists so there is only one.
//!
//! The alphabet holds no two characters that can be misread for each
//! other, which is what lets [`normalise`] answer "check what you typed"
//! with confidence: a misreading cannot land on a *different* well-formed
//! code that only the sink could reject, and "unknown code" is the least
//! useful thing to tell somebody holding a perfectly good one.
//!
//! Beside the sink's rule this module carries the one thing only a
//! client needs: [`extract`], which finds a code inside whatever was
//! pasted — a whole enrolment link, a line out of a message, a quoted
//! fragment — because the ergonomic win is in not typing rather than in
//! typing less. The field that shapes a partial entry as it is written is
//! the agent's own (`enrolentry.rs`), built on [`SEPARATORS`] and [`GROUP`].
//!
//! Everything is derived from the three constants, so a change to the
//! vocabulary is a change to them and the fixture, and nothing else.

use std::fmt;

/// The code vocabulary. Verified against `spec/conformance/codes.json`,
/// which the sink writes; changing it here alone fails that test.
pub const ALPHABET: &str = "ACDEFHJKLMNPQRTUWXY23456789";

/// How many alphabet characters a code carries.
pub const LENGTH: usize = 8;

/// How many are shown between the display hyphens: `XXXX-XXXX`.
pub const GROUP: usize = 4;

/// The characters that may appear between code characters and mean
/// nothing. The sink ignores exactly these two.
pub const SEPARATORS: [char; 2] = ['-', ' '];

/// Why a candidate is not a code. Each variant is a different thing for
/// the person to do, which is the whole reason they are separate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeError {
    /// Nothing was entered.
    Empty,
    /// Fewer than [`LENGTH`] code characters.
    TooShort(usize),
    /// More than [`LENGTH`].
    TooLong(usize),
    /// A character the alphabet does not contain.
    BadChar(char),
    /// Text that holds no code-shaped run at all (a link to the wrong
    /// page, a sentence with no code in it).
    NotFound,
}

impl fmt::Display for CodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodeError::Empty => write!(f, "enter the {LENGTH}-character code, {}", shape()),
            CodeError::TooShort(n) => write!(
                f,
                "that is {n} character{} of {LENGTH}: a code is {}",
                if *n == 1 { "" } else { "s" },
                shape()
            ),
            CodeError::TooLong(n) => write!(
                f,
                "that is {n} characters of {LENGTH}: a code is {}",
                shape()
            ),
            CodeError::BadChar(c) => write!(
                f,
                "{c:?} is not a code character; codes use only {ALPHABET}"
            ),
            CodeError::NotFound => write!(
                f,
                "no code in that: paste the whole link, or the {LENGTH} characters {}",
                shape()
            ),
        }
    }
}

impl std::error::Error for CodeError {}

/// `XXXX-XXXX`, from the constants rather than written out, so the words
/// follow the vocabulary.
pub fn shape() -> String {
    display(&"X".repeat(LENGTH))
}

/// Put the display hyphens back into a normalised code.
pub fn display(normalised: &str) -> String {
    let mut out = String::with_capacity(normalised.len() + LENGTH / GROUP);
    for (i, c) in normalised.chars().enumerate() {
        if i > 0 && i % GROUP == 0 {
            out.push('-');
        }
        out.push(c);
    }
    out
}

/// The sink's `codes.Normalise`, character for character.
///
/// Trim, drop the separators, upper-case, and refuse anything that is not
/// exactly [`LENGTH`] alphabet characters afterwards.
///
/// Upper-casing is per character and ASCII-only on purpose. Full Unicode
/// upper-casing expands, and `ﬀ` would become two `F`s the person never
/// typed — a code the sink would then refuse, which is exactly the
/// disagreement this module exists to prevent.
pub fn normalise(s: &str) -> Result<String, CodeError> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(CodeError::Empty);
    }
    let mut out = String::with_capacity(LENGTH);
    for c in trimmed.chars() {
        if SEPARATORS.contains(&c) {
            continue;
        }
        let up = c.to_ascii_uppercase();
        if !ALPHABET.contains(up) {
            return Err(CodeError::BadChar(c));
        }
        if out.chars().count() == LENGTH {
            // Keep counting so the message can say how many there were.
            out.push(up);
            continue;
        }
        out.push(up);
    }
    match out.chars().count() {
        n if n == LENGTH => Ok(out),
        0 => Err(CodeError::Empty),
        n if n < LENGTH => Err(CodeError::TooShort(n)),
        n => Err(CodeError::TooLong(n)),
    }
}

/// True for text that carries a scheme and a path, so [`extract`] should
/// look for `/e/<code>` in it rather than treat the whole thing as a code.
fn looks_like_a_link(s: &str) -> bool {
    s.contains("://") || s.contains("/e/")
}

/// The double quote, named rather than written out as a character
/// literal. The egress test scans these sources for hostnames by pairing
/// up quote characters, so a lone quote anywhere — in a char literal or
/// in a comment — makes everything up to the next one look like one long
/// string, and the test then reports code as if it were a destination.
/// Naming the character keeps that check reading what is really here.
const QUOTE: char = '\u{22}';

/// Trim what a paste brings with it: quotation marks a chat application
/// added, angle brackets a mail client added, and trailing punctuation.
///
/// Public because the caller that pulls a *sink* out of a pasted link has
/// to strip the same wrapping first; a second idea of what a paste looks
/// like is how a bracketed link ends up with a code and no server.
pub fn unwrap_paste(s: &str) -> &str {
    s.trim()
        .trim_matches(['\'', '<', '>', '(', ')', '[', ']', QUOTE])
        .trim()
        .trim_end_matches(['.', ',', ';', ':', '!', '?'])
        .trim()
}

/// Find the code in whatever was given: the code itself, an enrolment
/// link, or a line of a message that contains one.
///
/// This is the client's own job, deliberately not the sink's: the sink
/// says what a code *is*, and this says how to find one in a sentence.
/// The three passes are in order of confidence — the whole input, then
/// the `/e/<code>` segment of a link, then the first delimited run of
/// code characters anywhere in the text.
///
/// The last pass only accepts a run that stands on its own, bounded by
/// something that is not alphanumeric. Without that, a word inside a
/// longer word would be offered as somebody's code.
pub fn extract(text: &str) -> Result<String, CodeError> {
    let text = unwrap_paste(text);
    if text.is_empty() {
        return Err(CodeError::Empty);
    }
    // 1. The whole thing, which is what a careful paste of just the code
    //    looks like, with or without hyphens and whatever the case.
    if let Ok(code) = normalise(text) {
        return Ok(code);
    }
    // 2. A link. `/e/<code>` is the shape the sink's page hands out.
    if looks_like_a_link(text) {
        if let Some((_, rest)) = text.split_once("/e/") {
            let candidate = rest
                .split(['/', '?', '#', ' ', '\'', QUOTE])
                .next()
                .unwrap_or("");
            return normalise(candidate);
        }
    }
    // 3. A code somewhere in a message. Bounded on both sides, so this
    //    cannot pull a fragment out of the middle of a word.
    if let Some(found) = scan_for_code(text) {
        return Ok(found);
    }
    // Nothing code-shaped: report what the whole input was wrong about
    // when that is meaningful, and otherwise say there was no code in it.
    match normalise(text) {
        Err(e @ (CodeError::TooShort(_) | CodeError::TooLong(_) | CodeError::BadChar(_)))
            if !text.chars().any(char::is_whitespace) =>
        {
            Err(e)
        }
        _ => Err(CodeError::NotFound),
    }
}

/// The first self-standing run of code characters (with separators
/// between them) that normalises. A run is self-standing when what
/// precedes and follows it is not alphanumeric.
fn scan_for_code(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let is_code_char = |c: char| ALPHABET.contains(c.to_ascii_uppercase());
    let mut i = 0;
    while i < chars.len() {
        if !is_code_char(chars[i]) {
            i += 1;
            continue;
        }
        // A run may not start in the middle of a word.
        if i > 0 && chars[i - 1].is_alphanumeric() {
            while i < chars.len() && chars[i].is_alphanumeric() {
                i += 1;
            }
            continue;
        }
        let start = i;
        let mut end = i;
        let mut taken = 0;
        while end < chars.len() && taken < LENGTH {
            let c = chars[end];
            if is_code_char(c) {
                taken += 1;
                end += 1;
            } else if SEPARATORS.contains(&c) && taken > 0 && taken < LENGTH {
                end += 1;
            } else {
                break;
            }
        }
        // Nothing alphanumeric may follow it either, or the run was a
        // slice of something longer.
        let bounded = end >= chars.len() || !chars[end].is_alphanumeric();
        if taken == LENGTH && bounded {
            let candidate: String = chars[start..end].iter().collect();
            if let Ok(code) = normalise(&candidate) {
                return Some(code);
            }
        }
        i = if end > start { end } else { start + 1 };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_display_form_comes_from_the_constants() {
        assert_eq!(display("H7K29QWD"), "H7K2-9QWD");
        assert_eq!(shape(), "XXXX-XXXX");
        assert_eq!(display(""), "");
        assert_eq!(
            display("H7K"),
            "H7K",
            "a partial code carries no hyphen yet"
        );
        assert_eq!(display("H7K2"), "H7K2");
        assert_eq!(display("H7K29"), "H7K2-9");
    }

    #[test]
    fn normalise_accepts_what_a_person_writes_and_nothing_else() {
        for (input, want) in [
            ("H7K2-9QWD", "H7K29QWD"),
            ("h7k29qwd", "H7K29QWD"),
            (" H7K2 9QWD ", "H7K29QWD"),
            ("H7K2-9Q-WD", "H7K29QWD"),
        ] {
            assert_eq!(normalise(input).as_deref(), Ok(want), "{input:?}");
        }
        assert_eq!(normalise(""), Err(CodeError::Empty));
        assert_eq!(normalise("   "), Err(CodeError::Empty));
        assert_eq!(normalise("- -"), Err(CodeError::Empty));
        assert_eq!(normalise("H7K29QW"), Err(CodeError::TooShort(7)));
        assert_eq!(normalise("H7K29QWDD"), Err(CodeError::TooLong(9)));
        // Every character the 2026-09-09 alphabet dropped, named.
        for c in ['0', '1', 'I', 'O', 'S', 'Z', 'B', 'G', 'V'] {
            assert_eq!(
                normalise(&format!("H7K29QW{c}")),
                Err(CodeError::BadChar(c)),
                "{c} is not in the alphabet"
            );
        }
        // Case folding that expands would invent characters nobody typed.
        assert!(normalise("\u{fb00}\u{fb00}\u{fb00}\u{fb00}").is_err());
    }

    #[test]
    fn a_pasted_link_a_pasted_code_and_a_pasted_sentence_all_give_the_code() {
        for input in [
            "H7K2-9QWD",
            "h7k29qwd",
            "  H7K2-9QWD  ",
            "\"H7K2-9QWD\"",
            "<https://acme.example/e/H7K2-9QWD>",
            "https://acme.example/e/H7K2-9QWD",
            "https://acme.example/e/h7k29qwd?x=1",
            "http://192.168.1.10:8080/e/H7K2-9QWD",
            "Your code is H7K2-9QWD, valid for ten minutes.",
            "code: H7K2-9QWD",
            "H7K2-9QWD is the code",
            "Open https://acme.example/e/H7K2-9QWD on your computer",
        ] {
            assert_eq!(
                extract(input).as_deref(),
                Ok("H7K29QWD"),
                "extract({input:?})"
            );
        }
    }

    #[test]
    fn extraction_refuses_what_is_not_a_code_rather_than_inventing_one() {
        // A word that happens to be eight alphabet characters is a real
        // risk, so a run must stand on its own — but one that does is
        // taken, because we cannot tell it from a code and the person
        // sees the field before they press Enter.
        assert_eq!(extract(""), Err(CodeError::Empty));
        assert_eq!(extract("   "), Err(CodeError::Empty));
        assert_eq!(extract("H7K29QW"), Err(CodeError::TooShort(7)));
        assert_eq!(extract("H7K2-9QW0"), Err(CodeError::BadChar('0')));
        // A link with the code on some other path still yields the code:
        // this function finds a code, and the code is plainly there. What
        // it does NOT do is decide which server to talk to — that needs
        // the `/e/<code>` shape, and the caller parses the link for it.
        assert_eq!(
            extract("https://acme.example/enrol/H7K29QWD").as_deref(),
            Ok("H7K29QWD")
        );
        assert_eq!(
            extract("https://acme.example/e/H7K29QW"),
            Err(CodeError::TooShort(7)),
            "a link with a short code names the real fault"
        );
        assert_eq!(
            extract("please install the agent when you can"),
            Err(CodeError::NotFound)
        );
        // A fragment inside a longer word is never offered as a code. A
        // single run that is too long says how long it is, which is more
        // use than "no code in that".
        assert_eq!(extract("xH7K29QWDx"), Err(CodeError::TooLong(10)));
        assert_eq!(extract("H7K29QWDEFHJ"), Err(CodeError::TooLong(12)));
        assert_eq!(
            extract("the code H7K29QWDEFHJ is wrong"),
            Err(CodeError::NotFound),
            "and inside a sentence there is simply no code to find"
        );
    }
}
