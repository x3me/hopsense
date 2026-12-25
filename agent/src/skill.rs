//! The skill that goes with `hopsense-agent mcp`:
//! `skills/diagnosing-with-hopsense`, an
//! Agent Skill an assistant loads when a question is about the connection.
//! `skill install` copies it where assistants read a person's own skills;
//! the agent brings the copies it wrote up to the skill it carries each
//! time it starts, and leaves alone a copy a person changed; `skill remove`
//! and `uninstall` take the copies away.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hopsense_core::atomic::{self, Claim};
use hopsense_core::wire::sha256_hex;
use serde::{Deserialize, Serialize};

/// The skill's name, and its folder in every place.
pub const NAME: &str = "diagnosing-with-hopsense";

/// The skill as this build carries it.
pub const TEXT: &str = include_str!("../../skills/diagnosing-with-hopsense/SKILL.md");

/// Where assistants read a person's own skills, under the home folder, and
/// which read each, from their own documentation (2026-10-06). Claude Code
/// reads only the first; opencode and VS Code read both and find the same
/// text in each.
pub const PLACES: [(&str, &str); 2] = [
    (".claude/skills", "Claude Code, opencode, VS Code"),
    (
        ".agents/skills",
        "Codex CLI, Gemini CLI, Cursor, opencode, VS Code",
    ),
];

/// The copies `install` wrote and the SHA-256 of what it wrote, in the
/// state directory: a copy that still hashes to it is the agent's to
/// update, and one that does not was changed by a person.
const RECORD: &str = "skill-copies.json";

#[derive(Default, Serialize, Deserialize)]
struct Record {
    copies: Vec<Written>,
}

#[derive(Serialize, Deserialize)]
struct Written {
    path: PathBuf,
    sha256: String,
}

/// The skill's file in one place under `home`.
pub fn file_in(home: &Path, place: &str) -> PathBuf {
    let mut path = home.to_path_buf();
    path.extend(place.split('/'));
    path.join(NAME).join("SKILL.md")
}

/// Only a path that ends in the skill's own folder and file is ever
/// written or removed from the record: whatever the record says, nothing
/// else in a home folder is touched.
fn is_skill_file(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some_and(|f| f == "SKILL.md")
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|d| d == NAME)
}

fn read_record(state_dir: &Path) -> Option<Record> {
    let bytes = std::fs::read(state_dir.join(RECORD)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_record(state_dir: &Path, record: &Record) -> Result<(), String> {
    let path = state_dir.join(RECORD);
    let bytes = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
    atomic::write(&path, &bytes, Claim::Replace).map_err(|e| format!("{}: {e}", path.display()))
}

fn write_skill(path: &Path) -> Result<(), String> {
    let dir = path.parent().ok_or("a skill file has a folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    atomic::write(path, TEXT.as_bytes(), Claim::Replace)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// `skill install`: the skill in every place, and the record of what was
/// written. The lines say where, and who reads each.
pub fn install(home: &Path, state_dir: &Path) -> Result<Vec<String>, String> {
    let sha256 = sha256_hex(TEXT.as_bytes());
    let mut record = read_record(state_dir).unwrap_or_default();
    let mut lines = vec!["Added the HopSense skill for AI assistants:".to_string()];
    for (place, readers) in PLACES {
        let path = file_in(home, place);
        write_skill(&path)?;
        record.copies.retain(|c| c.path != path);
        record.copies.push(Written {
            path: path.clone(),
            sha256: sha256.clone(),
        });
        lines.push(format!("  {}  ({readers})", path.display()));
    }
    write_record(state_dir, &record)?;
    lines.push(
        "An assistant loads it when you ask about your connection; start a new session to \
         pick it up. HopSense keeps it up to date, and `skill remove` takes it away."
            .to_string(),
    );
    Ok(lines)
}

/// What `refresh` did to one copy.
#[derive(Debug, PartialEq, Eq)]
pub enum Refreshed {
    Updated(PathBuf),
    /// Deleted by a person: forgotten, and never written again.
    Gone(PathBuf),
}

/// Bring the copies `install` wrote up to the skill this build carries, as
/// the agent starts: a copy still as it was written is replaced, a copy a
/// person changed is left as it is, and a copy that is gone is forgotten.
/// Nothing is written where nothing was installed.
pub fn refresh(state_dir: &Path) -> Result<Vec<Refreshed>, String> {
    let Some(mut record) = read_record(state_dir) else {
        return Ok(Vec::new());
    };
    let sha256 = sha256_hex(TEXT.as_bytes());
    let mut done = Vec::new();
    let mut kept = Vec::new();
    for mut copy in std::mem::take(&mut record.copies) {
        if !is_skill_file(&copy.path) {
            continue;
        }
        match std::fs::read(&copy.path) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                done.push(Refreshed::Gone(copy.path));
                continue;
            }
            // Unreadable now: tried again at the next start.
            Err(_) => {}
            Ok(bytes) => {
                let found = sha256_hex(&bytes);
                if found != sha256 && found == copy.sha256 {
                    write_skill(&copy.path)?;
                    copy.sha256 = sha256.clone();
                    done.push(Refreshed::Updated(copy.path.clone()));
                }
            }
        }
        kept.push(copy);
    }
    record.copies = kept;
    if !done.is_empty() {
        write_record(state_dir, &record)?;
    }
    Ok(done)
}

/// `skill remove` and `uninstall`: the skill out of every place, changed
/// or not, and the folder it was in when nothing else is left there; the
/// record goes too. `Err` holds the lines of what could not be removed.
pub fn remove(home: &Path, state_dir: &Path) -> Result<Vec<String>, Vec<String>> {
    let mut paths: Vec<PathBuf> = PLACES.iter().map(|(p, _)| file_in(home, p)).collect();
    // Copies written under another home (a changed HOME) are this
    // skill's too.
    for copy in read_record(state_dir).map(|r| r.copies).unwrap_or_default() {
        if is_skill_file(&copy.path) && !paths.contains(&copy.path) {
            paths.push(copy.path);
        }
    }
    let (mut lines, mut failed) = (Vec::new(), Vec::new());
    for path in &paths {
        match std::fs::remove_file(path) {
            Ok(()) => {
                lines.push(format!("Removed {}", path.display()));
                if let Some(dir) = path.parent() {
                    // Fails, and is meant to, when something else is there.
                    let _ = std::fs::remove_dir(dir);
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => failed.push(format!("Could not remove {}: {e}", path.display())),
        }
    }
    match std::fs::remove_file(state_dir.join(RECORD)) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => failed.push(format!("Could not remove {}: {e}", RECORD)),
    }
    if !failed.is_empty() {
        lines.extend(failed);
        return Err(lines);
    }
    if lines.is_empty() {
        lines.push("The HopSense skill was not installed.".to_string());
    }
    Ok(lines)
}

/// `skill status`: each place, and what is there.
pub fn status(home: &Path, state_dir: &Path) -> Vec<String> {
    let sha256 = sha256_hex(TEXT.as_bytes());
    let record = read_record(state_dir).unwrap_or_default();
    PLACES
        .iter()
        .map(|(place, readers)| {
            let path = file_in(home, place);
            let what = match std::fs::read(&path) {
                Ok(bytes) => {
                    let found = sha256_hex(&bytes);
                    let written = record
                        .copies
                        .iter()
                        .any(|c| c.path == path && c.sha256 == found);
                    if found == sha256 {
                        "installed, this version"
                    } else if written {
                        "installed, an older version: updated when HopSense next starts"
                    } else {
                        "installed and changed here: left as it is"
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => "not installed",
                Err(_) => "cannot be read",
            };
            format!("{}: {what} ({readers})", path.display())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let state = root.path().join("state");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        (root, home, state)
    }

    fn copies(home: &Path) -> Vec<PathBuf> {
        PLACES.iter().map(|(p, _)| file_in(home, p)).collect()
    }

    #[test]
    fn the_skill_carried_is_the_one_in_the_repository() {
        assert!(TEXT.starts_with("---\nname: diagnosing-with-hopsense\n"));
        assert!(TEXT.contains("\ndescription: Use when "));
        assert_eq!(
            file_in(Path::new("/h"), ".claude/skills"),
            Path::new("/h/.claude/skills/diagnosing-with-hopsense/SKILL.md")
        );
    }

    #[test]
    fn install_writes_every_place_and_says_who_reads_it() {
        let (_root, home, state) = dirs();
        let lines = install(&home, &state).unwrap();
        for path in copies(&home) {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), TEXT);
            assert!(
                lines
                    .iter()
                    .any(|l| l.contains(&path.display().to_string()))
            );
        }
        assert!(lines.iter().any(|l| l.contains("Claude Code")));
        assert!(lines.iter().any(|l| l.contains("Codex CLI")));
        // Twice is the same as once.
        install(&home, &state).unwrap();
        assert_eq!(read_record(&state).unwrap().copies.len(), 2);
        assert!(
            status(&home, &state)
                .iter()
                .all(|l| l.contains("this version"))
        );
    }

    #[test]
    fn refresh_updates_its_own_copies_and_leaves_a_changed_one_alone() {
        let (_root, home, state) = dirs();
        install(&home, &state).unwrap();
        let [ours, theirs] = [copies(&home)[0].clone(), copies(&home)[1].clone()];
        // An older build wrote both: the record holds what it wrote.
        let old = "---\nname: diagnosing-with-hopsense\ndescription: Use when old\n---\n";
        std::fs::write(&ours, old).unwrap();
        std::fs::write(&theirs, old).unwrap();
        let mut record = read_record(&state).unwrap();
        for c in &mut record.copies {
            c.sha256 = sha256_hex(old.as_bytes());
        }
        write_record(&state, &record).unwrap();
        // Then a person changed one of them.
        std::fs::write(&theirs, format!("{old}\nMy own note.\n")).unwrap();
        assert!(status(&home, &state)[0].contains("an older version"));
        assert!(status(&home, &state)[1].contains("changed here"));
        assert_eq!(refresh(&state).unwrap(), [Refreshed::Updated(ours.clone())]);
        assert_eq!(std::fs::read_to_string(&ours).unwrap(), TEXT);
        assert!(
            std::fs::read_to_string(&theirs)
                .unwrap()
                .contains("My own note.")
        );
        assert_eq!(refresh(&state).unwrap(), [], "nothing left to do");
    }

    #[test]
    fn a_copy_a_person_deleted_is_never_written_again() {
        let (_root, home, state) = dirs();
        install(&home, &state).unwrap();
        let gone = copies(&home)[1].clone();
        std::fs::remove_file(&gone).unwrap();
        assert_eq!(refresh(&state).unwrap(), [Refreshed::Gone(gone.clone())]);
        assert!(!gone.exists());
        assert_eq!(refresh(&state).unwrap(), []);
        assert_eq!(read_record(&state).unwrap().copies.len(), 1);
    }

    #[test]
    fn nothing_is_written_where_nothing_was_installed() {
        let (_root, home, state) = dirs();
        assert_eq!(refresh(&state).unwrap(), []);
        assert!(copies(&home).iter().all(|p| !p.exists()));
        assert!(!state.join(RECORD).exists());
        assert!(
            status(&home, &state)
                .iter()
                .all(|l| l.contains("not installed"))
        );
    }

    #[test]
    fn a_record_never_reaches_past_the_skills_own_file() {
        let (_root, home, state) = dirs();
        let elsewhere = home.join("notes.txt");
        std::fs::write(&elsewhere, "mine").unwrap();
        let record = Record {
            copies: vec![Written {
                path: elsewhere.clone(),
                sha256: sha256_hex(b"mine"),
            }],
        };
        write_record(&state, &record).unwrap();
        refresh(&state).unwrap();
        remove(&home, &state).unwrap();
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "mine");
    }

    #[test]
    fn remove_takes_every_copy_and_keeps_what_else_is_there() {
        let (_root, home, state) = dirs();
        install(&home, &state).unwrap();
        let [first, second] = [copies(&home)[0].clone(), copies(&home)[1].clone()];
        // Something a person put beside one copy keeps its folder.
        let beside = first.parent().unwrap().join("notes.md");
        std::fs::write(&beside, "mine").unwrap();
        let lines = remove(&home, &state).unwrap();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(!first.exists() && !second.exists());
        assert!(beside.exists());
        assert!(!second.parent().unwrap().exists(), "an empty folder goes");
        assert!(
            second.parent().unwrap().parent().unwrap().exists(),
            "skills/ stays"
        );
        assert!(!state.join(RECORD).exists());
        assert_eq!(
            remove(&home, &state).unwrap(),
            ["The HopSense skill was not installed."]
        );
    }
}
