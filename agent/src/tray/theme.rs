//! The bar's own colours, where the desktop says what they are: Omarchy's
//! theme files, read by the tray on Linux to draw the index's digits in
//! the colours the bar draws everything else in (2026-12-25,
//! `design/bar-icon.md`).
//!
//! The rule is Nexthop's bar widget's, ported (`BarWidget.qml`,
//! `barstate.js`):
//!
//! - **Good is the bar's text colour**, as the clock and the other labels
//!   beside it are. The number says the score; only a score worth a look
//!   asks for a colour of its own.
//! - **Worth a look is the amber** (`spec/look.json`'s `warn`), never the
//!   theme's own `yellow`, which a monochrome theme maps to a blue. On a
//!   bar it reads under 3:1 against (the light themes, where it reads about
//!   2:1) and on a transparent bar, whose ground is the wallpaper, it is the
//!   bar's text colour, and the digits carry the state.
//! - **Bad is the bar's alert colour** (`[bar] active`, what its own
//!   modules call attention with), else the theme's red.
//!
//! Where no theme can be read (another desktop, an Omarchy that keeps its
//! files elsewhere) the mark keeps `look.json`'s dark colours
//! ([`icon::palette`]). Every file is read through the support collector's
//! door: never through a link, nothing but a regular file, at most
//! [`MAX_FILE`] bytes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::icon::{self, Appearance, Palette};

/// The most of a theme file read. Omarchy's `shell.toml` is about 8 KB.
pub const MAX_FILE: usize = 64 * 1024;

/// WCAG's floor for interface marks: Nexthop's line between the amber's
/// 1.8–2.0 on Omarchy's light bars and its 6.2 or more on the dark ones.
pub const MIN_CONTRAST: f64 = 3.0;

/// What the theme says about the bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarTheme {
    /// The bar's text, which is what it paints its labels and icons with.
    pub text: [u8; 3],
    /// The bar's ground and whether it is opaque: on a transparent bar the
    /// wallpaper shows through and the ground is not known.
    pub background: Option<[u8; 3]>,
    pub opaque: bool,
    /// The colour the bar calls attention with.
    pub active: Option<[u8; 3]>,
    pub accent: Option<[u8; 3]>,
}

/// `#rrggbb`, quoted or not, in a TOML value.
fn colour(value: &str) -> Option<[u8; 3]> {
    let v = value.trim().trim_matches(|c| c == '"' || c == '\'');
    let hex = v.strip_prefix('#')?;
    if str::len(hex) < 6 || !hex.is_char_boundary(6) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// Drop a trailing comment, keeping a quoted `#rrggbb` whole.
fn uncomment(line: &str) -> &str {
    let mut quoted = None;
    for (i, c) in line.char_indices() {
        match (c, quoted) {
            ('"' | '\'', None) => quoted = Some(c),
            (q, Some(open)) if q == open => quoted = None,
            ('#', None) => return &line[..i],
            _ => {}
        }
    }
    line
}

/// The `key = value` lines of one TOML section (`None`: the lines before
/// any section), comments dropped. Enough for Omarchy's flat files, which
/// is all this reads; anything else is ignored rather than guessed at.
fn sections(text: &str, name: Option<&str>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut here: Option<String> = None;
    for line in text.lines() {
        let line = uncomment(line).trim();
        if line.starts_with('[') && line.ends_with(']') {
            here = Some(line[1..line.len() - 1].trim().to_string());
            continue;
        }
        if here.as_deref() != name {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            out.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    out
}

fn get(map: &HashMap<String, String>, key: &str) -> Option<[u8; 3]> {
    map.get(key).and_then(|v| colour(v))
}

/// The bar's colours from the theme's `shell.toml` and `colors.toml` and
/// the person's own `shell.toml`, whose keys win as they do in the shell
/// (`Color.qml`). `None` without a text colour to draw in.
pub fn bar_theme(
    shell: Option<&str>,
    colors: Option<&str>,
    user: Option<&str>,
) -> Option<BarTheme> {
    let theme_bar = shell.map(|s| sections(s, Some("bar"))).unwrap_or_default();
    let user_bar = user.map(|s| sections(s, Some("bar"))).unwrap_or_default();
    let base = colors.map(|s| sections(s, None)).unwrap_or_default();
    let bar = |key: &str| get(&user_bar, key).or_else(|| get(&theme_bar, key));
    let pick = |keys: &[&str]| keys.iter().find_map(|k| get(&base, k));
    let text = bar("text").or_else(|| pick(&["foreground", "color7"]))?;
    let alpha = user_bar
        .get("background-alpha")
        .or_else(|| theme_bar.get("background-alpha"))
        .and_then(|v| v.trim().parse::<f64>().ok())
        .unwrap_or(1.0);
    Some(BarTheme {
        text,
        background: bar("background").or_else(|| pick(&["background", "color0"])),
        opaque: alpha >= 0.99,
        active: bar("active").or_else(|| pick(&["red", "color1"])),
        accent: pick(&["accent", "color4"]),
    })
}

/// WCAG relative luminance.
pub fn luminance(c: [u8; 3]) -> f64 {
    let lin = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
}

/// WCAG contrast ratio, 1 to 21.
pub fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The mark's palette on this bar: Nexthop's rule (the top of this file).
pub fn palette_for(t: &BarTheme) -> Palette {
    let look = icon::palette(Appearance::Dark);
    let readable = |c: [u8; 3]| {
        t.opaque
            && t.background
                .is_some_and(|bg| contrast(c, bg) >= MIN_CONTRAST)
    };
    Palette {
        ok: t.text,
        warn: if readable(look.warn) {
            look.warn
        } else {
            t.text
        },
        bad: t.active.unwrap_or(look.bad),
        ink: t.text,
        accent: t.accent.unwrap_or(look.accent),
    }
}

/// The files the theme is read from, in the order [`bar_theme`] takes them:
/// the theme's `shell.toml` and `colors.toml`, then the person's own
/// `shell.toml`. The shell reads `~/.local/state/omarchy/current/theme`;
/// an older Omarchy kept the theme in `~/.config/omarchy/current/theme`.
pub fn files(home: &Path) -> [PathBuf; 5] {
    let state = home.join(".local/state/omarchy/current/theme");
    let config = home.join(".config/omarchy/current/theme");
    [
        state.join("shell.toml"),
        state.join("colors.toml"),
        config.join("shell.toml"),
        config.join("colors.toml"),
        home.join(".config/omarchy/shell.toml"),
    ]
}

fn read(path: &Path) -> Option<String> {
    let raw = hopsense_core::support::read_state_file(path, MAX_FILE).ok()??;
    String::from_utf8(raw).ok()
}

/// The palette the theme gives, or `look.json`'s without one.
pub fn palette_from(home: &Path) -> Palette {
    let [shell, colors, old_shell, old_colors, user] = files(home).map(|p| read(&p));
    let (shell, colors) = if shell.is_some() || colors.is_some() {
        (shell, colors)
    } else {
        (old_shell, old_colors)
    };
    bar_theme(shell.as_deref(), colors.as_deref(), user.as_deref())
        .map(|t| palette_for(&t))
        .unwrap_or_else(|| icon::palette(Appearance::Dark))
}

/// A file's size, time and identity: what says it changed.
type Stamp = Option<(u64, Option<std::time::SystemTime>, u64)>;

fn stamp(path: &Path) -> Stamp {
    let m = std::fs::symlink_metadata(path).ok()?;
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&m);
    #[cfg(not(unix))]
    let ino = 0;
    Some((m.len(), m.modified().ok(), ino))
}

/// The theme as last read, read again only when one of its files moved:
/// five `lstat`s each look, and a look every few seconds, so a theme
/// switch reaches the bar without a read in between.
pub struct Watch {
    home: PathBuf,
    stamps: Vec<Stamp>,
    pub palette: Palette,
}

impl Watch {
    pub fn new(home: PathBuf) -> Watch {
        let stamps = files(&home).iter().map(|p| stamp(p)).collect();
        let palette = palette_from(&home);
        Watch {
            home,
            stamps,
            palette,
        }
    }

    /// The palette, when a file moved and the palette with it.
    pub fn look(&mut self) -> Option<Palette> {
        let now: Vec<Stamp> = files(&self.home).iter().map(|p| stamp(p)).collect();
        if now == self.stamps {
            return None;
        }
        self.stamps = now;
        let next = palette_from(&self.home);
        (next != self.palette).then(|| {
            self.palette = next;
            next
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKYO_SHELL: &str = r##"
# Omarchy shell surfaces.
[bar]
background       = "#1a1b26"
background-alpha = 1.0
text             = "#a9b1d6"
active           = "#f7768e"

[menu]
text = "#ffffff"
"##;
    const TOKYO_COLORS: &str = r##"mode = "dark"
accent = "#7aa2f7"
background = "#1a1b26"
foreground = "#a9b1d6"
red = "#f7768e"
yellow = "#e0af68"
"##;
    const LIGHT_SHELL: &str = r##"[bar]
background = "#f2f2f2" # a light bar
text = "#2b2b2b"
active = "#c4342d"
"##;

    /// A dark bar: good in its text colour, the amber where it reads, bad
    /// in the bar's alert colour.
    #[test]
    fn a_dark_bar_keeps_the_amber() {
        let t = bar_theme(Some(TOKYO_SHELL), Some(TOKYO_COLORS), None).unwrap();
        assert_eq!(t.text, [0xa9, 0xb1, 0xd6]);
        assert!(t.opaque);
        let p = palette_for(&t);
        assert_eq!(p.ok, [0xa9, 0xb1, 0xd6]);
        assert_eq!(p.warn, icon::palette(Appearance::Dark).warn);
        assert_eq!(p.bad, [0xf7, 0x76, 0x8e]);
        assert_eq!(p.accent, [0x7a, 0xa2, 0xf7]);
        assert!(contrast(p.warn, [0x1a, 0x1b, 0x26]) > 6.0);
    }

    /// On a light bar the amber reads about 2:1 and is swapped for the
    /// bar's text, as Nexthop swaps it (0.2.51).
    #[test]
    fn a_light_bar_swaps_the_amber_for_its_text() {
        let t = bar_theme(Some(LIGHT_SHELL), None, None).unwrap();
        let amber = icon::palette(Appearance::Dark).warn;
        assert!(contrast(amber, [0xf2, 0xf2, 0xf2]) < MIN_CONTRAST);
        let p = palette_for(&t);
        assert_eq!(p.warn, [0x2b, 0x2b, 0x2b]);
        assert_eq!(p.bad, [0xc4, 0x34, 0x2d]);
    }

    /// On a transparent bar the ground is the wallpaper: the amber is not
    /// trusted to read on it.
    #[test]
    fn a_transparent_bar_draws_warn_in_its_text() {
        let shell = TOKYO_SHELL.replace("background-alpha = 1.0", "background-alpha = 0.0");
        let p = palette_for(&bar_theme(Some(&shell), None, None).unwrap());
        assert_eq!(p.warn, [0xa9, 0xb1, 0xd6]);
    }

    /// The person's own `shell.toml` wins over the theme's, and a theme
    /// with no `[bar]` takes the foundational colours, as the shell does.
    #[test]
    fn the_persons_bar_wins_and_colors_fill_in() {
        let user = "[bar]\ntext = \"#ffffff\"\n";
        let t = bar_theme(Some(TOKYO_SHELL), Some(TOKYO_COLORS), Some(user)).unwrap();
        assert_eq!(t.text, [0xff; 3]);
        let t = bar_theme(None, Some(TOKYO_COLORS), None).unwrap();
        assert_eq!(t.text, [0xa9, 0xb1, 0xd6]);
        assert_eq!(t.active, Some([0xf7, 0x76, 0x8e]));
        assert!(bar_theme(None, None, None).is_none());
        assert!(bar_theme(Some("[menu]\ntext = \"#fff\"\n"), None, None).is_none());
    }

    /// No theme to read: `look.json`'s dark colours. A theme file is read
    /// from Omarchy's state folder, else from the older config folder, and
    /// never through a link.
    #[test]
    fn the_files_are_read_where_omarchy_keeps_them_and_never_through_a_link() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(palette_from(home.path()), icon::palette(Appearance::Dark));
        let old = home.path().join(".config/omarchy/current/theme");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("shell.toml"), LIGHT_SHELL).unwrap();
        assert_eq!(palette_from(home.path()).ok, [0x2b, 0x2b, 0x2b]);
        let state = home.path().join(".local/state/omarchy/current/theme");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("shell.toml"), TOKYO_SHELL).unwrap();
        assert_eq!(palette_from(home.path()).ok, [0xa9, 0xb1, 0xd6]);
        #[cfg(unix)]
        {
            std::fs::remove_file(state.join("shell.toml")).unwrap();
            std::os::unix::fs::symlink(old.join("shell.toml"), state.join("shell.toml")).unwrap();
            std::fs::write(state.join("colors.toml"), TOKYO_COLORS).unwrap();
            // The link is not read; the colours beside it are.
            let p = palette_from(home.path());
            assert_eq!(p.ok, [0xa9, 0xb1, 0xd6]);
            assert_eq!(p.bad, [0xf7, 0x76, 0x8e]);
        }
    }

    /// A theme switch is seen at the next look, and nothing is read while
    /// the files stand still.
    #[test]
    fn a_theme_switch_is_seen_and_a_still_theme_is_not_read() {
        let home = tempfile::tempdir().unwrap();
        let state = home.path().join(".local/state/omarchy/current/theme");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("shell.toml"), TOKYO_SHELL).unwrap();
        let mut w = Watch::new(home.path().to_path_buf());
        assert_eq!(w.palette.ok, [0xa9, 0xb1, 0xd6]);
        assert_eq!(w.look(), None);
        std::fs::write(state.join("shell.toml"), LIGHT_SHELL).unwrap();
        let next = w.look().expect("the switch");
        assert_eq!(next.ok, [0x2b, 0x2b, 0x2b]);
        assert_eq!(w.look(), None);
    }

    #[test]
    fn colours_parse_strictly() {
        assert_eq!(colour("\"#0a0B0c\""), Some([10, 11, 12]));
        assert_eq!(colour("'#ffffff'"), Some([255; 3]));
        assert_eq!(colour("#fff"), None);
        assert_eq!(colour("\"blue\""), None);
        assert_eq!(colour("\"#zzzzzz\""), None);
        assert_eq!(colour("\"#ff€€€\""), None);
    }
}
