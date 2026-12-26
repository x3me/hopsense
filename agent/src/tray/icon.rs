//! The tray mark, drawn at run time: an arc gauge whose sweep is the
//! index. Pure — `(mark, size, appearance) -> RGBA` — so every state is
//! unit-tested without a platform loop, and drawn at whatever size the
//! platform asks for rather than from one fixed bitmap.
//!
//! The states are the design page's: a scored arc in the band's colour, a
//! cross while a leg is confirmed down (the index is withheld then, and an
//! arc would be a number we do not have), a dashed ring when there is
//! nothing to say yet, two bars while paused, and a dot in the corner when
//! an update is waiting.
//!
//! Three rules were learnt by putting it on a real menu bar (2026-09-09)
//! rather than in a mockup, and they are why this file does not simply
//! scale the design page's SVG:
//!
//! 1. **Only the signal is drawn at full contrast.** The ring behind the
//!    arc is a *track*: the design draws it in `#3a3f4b` on a `#1c1d22`
//!    bar, which is barely a shade above the background. Drawing it in a
//!    mid grey — which is what this file used to do — turns outage and
//!    paused into a grey doughnut with a small mark inside, and at 18 px
//!    the doughnut is all anybody sees. The track is now the ink at
//!    [`TRACK_ALPHA`], so the arc, the cross and the bars carry the
//!    meaning on their own.
//! 2. **The colour has to be told which bar it is on.** The palette is
//!    Tokyo Night, which is built for a dark ground; on a light menu bar
//!    `#9ece6a` on `#f6f6f8` is about 1.6:1 and the mark washes out. A
//!    template image would fix the contrast by throwing the colour away,
//!    and the colour *is* the information here, so instead each
//!    [`Appearance`] gets the same hues at its own lightness.
//! 3. **Every feature has a floor in device pixels.** macOS asks for 18
//!    points and a 1× menu bar is 18 real pixels: a bar 1.9 px wide with
//!    a 1.9 px gap is one grey smudge. Widths, gaps and arms are a
//!    fraction of the box *and never below the floor*, so the mark
//!    degrades by getting simpler rather than by turning to mud.

use hopsense_core::score;

/// Which menu bar the mark is being drawn on.
///
/// Not a light/dark *theme* for the product: it is the appearance of the
/// strip the icon sits in, which on macOS is the menu bar's own and on
/// Windows the taskbar's. The platform layer asks the system; nothing in
/// here guesses.
///
/// `Light` is never constructed on Linux: StatusNotifierItem tells an item
/// nothing about the bar it is drawn in, so that backend names the dark
/// palette as its assumption and there is nothing to detect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub enum Appearance {
    Dark,
    Light,
}

/// Tokyo Night, as the reference's bar uses them: the palette for a dark
/// menu bar, which is the common case on both desktops.
pub const OK: [u8; 3] = [0x9e, 0xce, 0x6a];
pub const WARN: [u8; 3] = [0xe0, 0xaf, 0x68];
pub const BAD: [u8; 3] = [0xf7, 0x76, 0x8e];
/// Everything drawn when there is no score, and the ink the track is a
/// faint fraction of.
pub const IDLE: [u8; 3] = [0x9a, 0x9a, 0xa0];

/// The same four hues at the lightness a near-white menu bar needs. These
/// are the design page's own light-theme tokens (`--ok`, `--warn`,
/// `--bad`, `--muted`): green still reads green and red still reads red,
/// which is the whole reason the mark is not a template image.
pub const OK_LIGHT: [u8; 3] = [0x3d, 0x8b, 0x55];
pub const WARN_LIGHT: [u8; 3] = [0xd3, 0x74, 0x06];
pub const BAD_LIGHT: [u8; 3] = [0xb1, 0x43, 0x3b];
pub const IDLE_LIGHT: [u8; 3] = [0x5c, 0x66, 0x73];

/// The blue of the leg past the router in the menu, which says nothing
/// about health: not one of the mark's states, so the mark never draws it.
pub const ACCENT: [u8; 3] = [0x7a, 0xa2, 0xf7];
pub const ACCENT_LIGHT: [u8; 3] = [0x24, 0x65, 0xad];

/// How much of the ink the gauge's track carries. Low on purpose: see the
/// first rule at the top of this file.
const TRACK_ALPHA: f32 = 0.22;
/// The dashed ring is the whole of the no-data mark, so it is the signal
/// rather than a track and is drawn nearly solid.
const DASH_ALPHA: f32 = 0.85;

/// One appearance's colours: the mark's four and the menu's accent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub ok: [u8; 3],
    pub warn: [u8; 3],
    pub bad: [u8; 3],
    pub ink: [u8; 3],
    pub accent: [u8; 3],
}

pub fn palette(on: Appearance) -> Palette {
    match on {
        Appearance::Dark => Palette {
            ok: OK,
            warn: WARN,
            bad: BAD,
            ink: IDLE,
            accent: ACCENT,
        },
        Appearance::Light => Palette {
            ok: OK_LIGHT,
            warn: WARN_LIGHT,
            bad: BAD_LIGHT,
            ink: IDLE_LIGHT,
            accent: ACCENT_LIGHT,
        },
    }
}

/// A filled, anti-aliased dot in one colour on a transparent square: the
/// menu's hop and update pictures.
///
/// The geometry is the one the macOS menu drew from 0.1.8 (a radius of
/// 10.5 in a 32-pixel box, one pixel of edge ramp), scaled with the box so
/// a different size keeps the proportion. Pure, so all three platforms draw
/// the same pixels and a test can count them.
pub fn dot(rgb: [u8; 3], size: u32) -> Vec<u8> {
    let size = size.max(8);
    let centre = (size as f64 - 1.0) / 2.0;
    let radius = size as f64 * 10.5 / 32.0;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let distance = ((x as f64 - centre).powi(2) + (y as f64 - centre).powi(2)).sqrt();
            let alpha = ((radius - distance).clamp(0.0, 1.0) * 255.0).round() as u8;
            out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], alpha]);
        }
    }
    out
}

/// What the mark is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconState {
    /// A score to draw, 0–100.
    Scored(i64),
    /// A leg is confirmed down: the index is withheld, so no arc.
    Outage,
    /// Both legs answer and fresh names do not resolve: amber, the colour
    /// of a thing worth a look, as Nexthop draws it (2026-09-15). A ring
    /// with a dot at its centre, so it is neither a score nor the outage
    /// cross.
    Lookups,
    /// Nothing measured yet, a stale snapshot, or not enrolled.
    Idle,
    Paused,
}

/// The whole mark: a state, and whether an update is waiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub state: IconState,
    pub update: bool,
}

/// The band's colour, by the spec's own thresholds (`score::BANDS`):
/// excellent and good are well, okay and fair are worth a look, poor is
/// bad. One palette with the bar's.
pub fn band_colour(index: i64, on: Appearance) -> [u8; 3] {
    band_in(index, &palette(on))
}

/// [`band_colour`] in a palette of the caller's: the theme's on Linux
/// (`tray::theme`).
pub fn band_in(index: i64, p: &Palette) -> [u8; 3] {
    match score::band(Some(index as f64)) {
        "excellent" | "good" => p.ok,
        "okay" | "fair" => p.warn,
        _ => p.bad,
    }
}

/// Supersampling factor: the mark is drawn large and box-filtered down, so
/// its edges and round caps are smooth without pulling in an image crate.
///
/// Four at the sizes a bar asks for, two above: the application icon is
/// drawn as far up as 1024 px, where 4× would be a 4096² float canvas for
/// features a hundred pixels wide.
fn supersample(size: u32) -> u32 {
    if size <= 128 { 4 } else { 2 }
}

struct Canvas {
    size: u32,
    ss: u32,
    px: Vec<[f32; 4]>,
}

impl Canvas {
    fn new(out_size: u32, ss: u32) -> Canvas {
        let size = out_size * ss;
        Canvas {
            size,
            ss,
            px: vec![[0.0; 4]; (size * size) as usize],
        }
    }

    /// `alpha` is 0.0–1.0 coverage of the ink, not of the pixel: the
    /// supersample grid supplies the geometric coverage.
    fn put(&mut self, x: u32, y: u32, rgb: [u8; 3], alpha: f32) {
        if x >= self.size || y >= self.size {
            return;
        }
        let i = (y * self.size + x) as usize;
        self.px[i] = [
            rgb[0] as f32,
            rgb[1] as f32,
            rgb[2] as f32,
            (alpha.clamp(0.0, 1.0)) * 255.0,
        ];
    }

    fn clear(&mut self, x: u32, y: u32) {
        if x >= self.size || y >= self.size {
            return;
        }
        let i = (y * self.size + x) as usize;
        self.px[i] = [0.0; 4];
    }

    /// Box-downsample by `ss` into an 8-bit RGBA buffer with straight
    /// alpha, which is what both platforms' icon constructors take.
    fn resolve(&self, out_size: u32) -> Vec<u8> {
        let ss = self.ss;
        let mut out = vec![0u8; (out_size * out_size * 4) as usize];
        let n = (ss * ss) as f32;
        for y in 0..out_size {
            for x in 0..out_size {
                let (mut r, mut g, mut b, mut a) = (0.0, 0.0, 0.0, 0.0);
                for dy in 0..ss {
                    for dx in 0..ss {
                        let p = self.px[((y * ss + dy) * self.size + (x * ss + dx)) as usize];
                        r += p[0] * p[3];
                        g += p[1] * p[3];
                        b += p[2] * p[3];
                        a += p[3];
                    }
                }
                let i = ((y * out_size + x) * 4) as usize;
                if a > 0.0 {
                    // Un-premultiply: the average colour of what covered
                    // this pixel, with the coverage as its alpha.
                    out[i] = (r / a).round().clamp(0.0, 255.0) as u8;
                    out[i + 1] = (g / a).round().clamp(0.0, 255.0) as u8;
                    out[i + 2] = (b / a).round().clamp(0.0, 255.0) as u8;
                    out[i + 3] = (a / n).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        out
    }
}

/// The angle of a point from the centre, in turns clockwise from the top:
/// 0.0 at 12 o'clock, 0.25 at 3 o'clock.
fn turns_from_top(dx: f64, dy: f64) -> f64 {
    let a = dx.atan2(-dy); // 0 at the top, positive clockwise
    let t = a / std::f64::consts::TAU;
    if t < 0.0 { t + 1.0 } else { t }
}

/// The point on a circle of radius `r` about the origin, `t` turns
/// clockwise from the top.
fn on_circle(r: f64, t: f64) -> (f64, f64) {
    let a = t * std::f64::consts::TAU;
    (r * a.sin(), -r * a.cos())
}

/// Distance from `p` to the segment `a`–`b`.
fn dist_to_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (vx, vy) = (b.0 - a.0, b.1 - a.1);
    let (wx, wy) = (p.0 - a.0, p.1 - a.1);
    let len2 = vx * vx + vy * vy;
    let t = if len2 <= f64::EPSILON {
        0.0
    } else {
        ((wx * vx + wy * vy) / len2).clamp(0.0, 1.0)
    };
    let (cx, cy) = (a.0 + t * vx, a.1 + t * vy);
    ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt()
}

/// Everything the mark's geometry is, in device pixels, derived once from
/// the box so the proportions hold at every size and no feature falls
/// below the floor a real bar can show.
///
/// The fractions are the design page's, read off its 22-unit viewBox: a
/// ring of radius 8 with a 3-wide stroke, a cross whose arms reach 4, and
/// two bars 2.4 wide at ±2.4 with a half-height of 3.6.
struct Geometry {
    /// Half of `size * ss - 1`: the centre in supersampled coordinates.
    centre: f64,
    /// Radius of the middle of the ring's stroke.
    mid: f64,
    /// Half the ring's stroke.
    half: f64,
    /// Half the length of a cross arm, and half its stroke.
    cross_arm: f64,
    cross_half: f64,
    /// The pause bars: half-width, distance of each centre from the
    /// middle, and half-height.
    bar_half: f64,
    bar_gap: f64,
    bar_h: f64,
    /// The update dot's radius, and its centre.
    dot_r: f64,
    dot_c: (f64, f64),
}

impl Geometry {
    fn new(size: u32, ss: u32) -> Geometry {
        let s = (size * ss) as f64;
        let px = ss as f64; // one device pixel, in canvas units
        let centre = (s - 1.0) / 2.0;
        // Proportions from the design, floors in device pixels.
        let margin = f64::max(px, 0.055 * s);
        let stroke = f64::max(2.0 * px, 0.132 * s);
        let outer = centre - margin;
        let half = stroke / 2.0;
        let mid = outer - half;
        let inner = outer - stroke;

        // The cross fills the hole but never crosses the ring: its
        // corners sit at arm·√2 from the middle.
        let cross_arm = f64::max(2.0 * px, f64::min(0.20 * s, inner * 0.70));
        let cross_half = f64::max(px, 0.058 * s);

        // Two bars that stay two bars: at least two device pixels wide
        // with at least two between them, whatever the box.
        let bar_half = f64::max(px, 0.0545 * s);
        let bar_gap = f64::max(bar_half + px, 0.109 * s);
        let bar_h = f64::max(2.5 * px, f64::min(0.164 * s, inner * 0.80));

        let dot_r = f64::max(2.0 * px, 0.145 * s);
        let dot_c = (s - 1.0 - margin - dot_r, margin + dot_r);
        Geometry {
            centre,
            mid,
            half,
            cross_arm,
            cross_half,
            bar_half,
            bar_gap,
            bar_h,
            dot_r,
            dot_c,
        }
    }
}

/// An annulus segment, optionally with round caps, in canvas coordinates.
/// `sweep` of `None` means the whole turn.
fn stroke_arc(c: &mut Canvas, g: &Geometry, sweep: Option<f64>, rgb: [u8; 3], alpha: f32) {
    let caps = sweep.map(|s| {
        let end = on_circle(g.mid, s.clamp(0.0, 1.0));
        (on_circle(g.mid, 0.0), end)
    });
    for y in 0..c.size {
        for x in 0..c.size {
            let dx = x as f64 - g.centre;
            let dy = y as f64 - g.centre;
            let d = (dx * dx + dy * dy).sqrt();
            let in_band = (d - g.mid).abs() <= g.half;
            let hit = match (in_band, sweep, caps) {
                (_, None, _) => in_band,
                (_, Some(s), Some((a, b))) => {
                    let within = in_band && turns_from_top(dx, dy) <= s;
                    // The caps are what make a score of 0 visible at all:
                    // the needle sits at the top with nothing swept yet.
                    within
                        || ((dx - a.0).powi(2) + (dy - a.1).powi(2)).sqrt() <= g.half
                        || ((dx - b.0).powi(2) + (dy - b.1).powi(2)).sqrt() <= g.half
                }
                (_, Some(_), None) => in_band,
            };
            if hit {
                c.put(x, y, rgb, alpha);
            }
        }
    }
}

/// `n` dashes evenly round the ring, each covering `duty` of its slot.
///
/// Six long dashes rather than the design's eight short ones: at 18 px
/// eight dashes are eight two-pixel dots, which read as a spinner, and
/// the state they have to say is "nothing measured yet".
fn dashed_ring(c: &mut Canvas, g: &Geometry, n: f64, duty: f64, rgb: [u8; 3], alpha: f32) {
    for y in 0..c.size {
        for x in 0..c.size {
            let dx = x as f64 - g.centre;
            let dy = y as f64 - g.centre;
            let d = (dx * dx + dy * dy).sqrt();
            if (d - g.mid).abs() > g.half {
                continue;
            }
            if (turns_from_top(dx, dy) * n).fract() > duty {
                continue;
            }
            c.put(x, y, rgb, alpha);
        }
    }
}

/// A round-capped stroke from `a` to `b`, both relative to the centre.
fn capsule(
    c: &mut Canvas,
    g: &Geometry,
    a: (f64, f64),
    b: (f64, f64),
    half: f64,
    rgb: [u8; 3],
    alpha: f32,
) {
    for y in 0..c.size {
        for x in 0..c.size {
            let p = (x as f64 - g.centre, y as f64 - g.centre);
            if dist_to_segment(p, a, b) <= half {
                c.put(x, y, rgb, alpha);
            }
        }
    }
}

/// The last-resort mark: a filled disc in the state's colour, drawn with
/// the same supersampling as the arc.
///
/// An item with no icon is invisible, which is how a menu-bar agent goes
/// missing without a single line in the log. Whatever the arc does, this
/// can be drawn: no ring geometry, no dashes, no cross.
#[cfg_attr(all(target_os = "linux", feature = "tray-linux"), allow(dead_code))]
pub fn disc(mark: Mark, size: u32, on: Appearance) -> Vec<u8> {
    let size = size.max(8);
    let ss = supersample(size);
    let mut c = Canvas::new(size, ss);
    let g = Geometry::new(size, ss);
    let p = palette(on);
    let colour = match mark.state {
        IconState::Scored(i) => band_colour(i, on),
        IconState::Outage => p.bad,
        IconState::Lookups => p.warn,
        _ => p.ink,
    };
    let r = g.mid + g.half;
    for y in 0..c.size {
        for x in 0..c.size {
            let dx = x as f64 - g.centre;
            let dy = y as f64 - g.centre;
            if (dx * dx + dy * dy).sqrt() <= r {
                c.put(x, y, colour, 1.0);
            }
        }
    }
    c.resolve(size)
}

/// Draw the mark. `size` is in device pixels; the caller asks for what the
/// platform wants (the small-icon metric on Windows, 18 points times the
/// backing scale on macOS), and `on` is the appearance of the bar it will
/// sit in.
pub fn render(mark: Mark, size: u32, on: Appearance) -> Vec<u8> {
    render_in(mark, size, &palette(on))
}

/// [`render`] in a palette of the caller's.
pub fn render_in(mark: Mark, size: u32, p: &Palette) -> Vec<u8> {
    let size = size.max(8);
    let ss = supersample(size);
    let mut c = Canvas::new(size, ss);
    let g = Geometry::new(size, ss);
    let p = *p;

    match mark.state {
        IconState::Scored(index) => {
            stroke_arc(&mut c, &g, None, p.ink, TRACK_ALPHA);
            let sweep = (index.clamp(0, 100) as f64) / 100.0;
            stroke_arc(&mut c, &g, Some(sweep), band_in(index, &p), 1.0);
        }
        IconState::Outage => {
            stroke_arc(&mut c, &g, None, p.ink, TRACK_ALPHA);
            let a = g.cross_arm;
            capsule(&mut c, &g, (-a, -a), (a, a), g.cross_half, p.bad, 1.0);
            capsule(&mut c, &g, (a, -a), (-a, a), g.cross_half, p.bad, 1.0);
        }
        IconState::Lookups => {
            stroke_arc(&mut c, &g, None, p.warn, 1.0);
            let r = g.cross_half * 1.9;
            for y in 0..c.size {
                for x in 0..c.size {
                    let dx = x as f64 - g.centre;
                    let dy = y as f64 - g.centre;
                    if (dx * dx + dy * dy).sqrt() <= r {
                        c.put(x, y, p.warn, 1.0);
                    }
                }
            }
        }
        IconState::Idle => dashed_ring(&mut c, &g, 6.0, 0.62, p.ink, DASH_ALPHA),
        IconState::Paused => {
            stroke_arc(&mut c, &g, None, p.ink, TRACK_ALPHA);
            for sign in [-1.0f64, 1.0] {
                let x = sign * g.bar_gap;
                capsule(
                    &mut c,
                    &g,
                    (x, -g.bar_h + g.bar_half),
                    (x, g.bar_h - g.bar_half),
                    g.bar_half,
                    p.ink,
                    1.0,
                );
            }
        }
    }

    if mark.update {
        // A filled dot in the top-right corner. It is punched out of
        // whatever it lands on first, so the bar shows through as a hair
        // of separation: no ground colour is assumed, because the mark
        // does not know what is behind it.
        let halo = g.dot_r + f64::max(ss as f64, 0.022 * (size * ss) as f64);
        for y in 0..c.size {
            for x in 0..c.size {
                let dx = x as f64 - g.dot_c.0;
                let dy = y as f64 - g.dot_c.1;
                let d = (dx * dx + dy * dy).sqrt();
                if d <= g.dot_r {
                    c.put(x, y, p.warn, 1.0);
                } else if d <= halo {
                    c.clear(x, y);
                }
            }
        }
    }

    c.resolve(size)
}

// ------------------------------------------------------------ digits

/// The segments of each digit, `a` to `g` as bits 0 to 6: the top, the
/// top right, the bottom right, the bottom, the bottom left, the top left
/// and the middle.
// Drawn only by the Linux tray (`ksni_tray`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const SEGMENTS: [u8; 10] = [
    0b011_1111, // 0
    0b000_0110, // 1
    0b101_1011, // 2
    0b100_1111, // 3
    0b110_0110, // 4
    0b110_1101, // 5
    0b111_1101, // 6
    0b000_0111, // 7
    0b111_1111, // 8
    0b110_1111, // 9
];

/// How the digits sit in a box, in whole device pixels: each digit `w`
/// wide and `h` tall with strokes `t` thick, `gap` between digits, the
/// first at `x`, the top at `y`.
// Drawn only by the Linux tray (`ksni_tray`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Digits {
    w: u32,
    h: u32,
    t: u32,
    gap: u32,
    x: u32,
    y: u32,
}

/// The layout of `n` digits in a `size` box, with the top `top` pixels
/// left free (the update dot's corner). Strokes are whole pixels and never
/// thinner than one, so the digits stay crisp at a bar's real size rather
/// than a smoothed blur: 15 px, Omarchy's 12-point icon at 1.25×, draws
/// two digits 6 px wide and 12 tall in 2 px strokes.
// Drawn only by the Linux tray (`ksni_tray`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn digits_layout(size: u32, n: u32, top: u32) -> Digits {
    let n = n.max(1);
    let room = size.saturating_sub(top).max(5);
    let mut t = (size as f32 / 8.0).round().max(1.0) as u32;
    loop {
        let gap = (t / 2).max(1);
        // The tallest that leaves an even gap between the bars of a 3t+2g
        // digit, at most three quarters of the box.
        let tall = room.min(((size as f32) * 0.78).round() as u32);
        let g = (tall.saturating_sub(3 * t) / 2).max(1);
        let h = 3 * t + 2 * g;
        let fit = size.saturating_sub(gap * (n - 1) + 2) / n;
        let w = fit.min(((h as f32) * 0.62).round() as u32);
        if w > 2 * t || t == 1 {
            let w = w.max(3);
            let total = n * w + (n - 1) * gap;
            return Digits {
                w,
                h,
                t,
                gap,
                x: size.saturating_sub(total) / 2,
                y: top + room.saturating_sub(h) / 2 + room.saturating_sub(h) % 2,
            };
        }
        t -= 1;
    }
}

/// The index as digits in the band's colour, for a bar that shows them
/// (Linux, `tray::display`, `design/bar-icon.md`). Pixel-exact bars of a seven-segment face drawn
/// here, so no font is linked or loaded. A state with no index (an outage,
/// a pause, nothing measured, names failing) is the mark as [`render_in`]
/// draws it: the cross, the bars, the dashed ring, the ring and dot.
// Drawn only by the Linux tray (`ksni_tray`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn render_digits(mark: Mark, size: u32, p: &Palette) -> Vec<u8> {
    let IconState::Scored(index) = mark.state else {
        return render_in(mark, size, p);
    };
    let size = size.max(8);
    let text = index.clamp(0, 100).to_string();
    let colour = band_in(index, p);
    // The update dot keeps the top right corner: the digits sit under it.
    let dot = if mark.update {
        ((size as f32) * 0.2).round().max(3.0) as u32
    } else {
        0
    };
    let l = digits_layout(size, text.len() as u32, dot);
    let mut out = vec![0u8; (size * size * 4) as usize];
    let mut fill = |x0: u32, y0: u32, w: u32, h: u32, rgb: [u8; 3]| {
        for y in y0..(y0 + h).min(size) {
            for x in x0..(x0 + w).min(size) {
                let i = ((y * size + x) * 4) as usize;
                out[i..i + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
    };
    let (w, t, g) = (l.w, l.t, (l.h - 3 * l.t) / 2);
    for (k, ch) in text.bytes().enumerate() {
        let on = SEGMENTS[(ch - b'0') as usize];
        let x = l.x + k as u32 * (w + l.gap);
        let y = l.y;
        let bars: [(u32, u32, u32, u32); 7] = [
            (x, y, w, t),                         // a
            (x + w - t, y, t, 2 * t + g),         // b
            (x + w - t, y + t + g, t, 2 * t + g), // c
            (x, y + 2 * t + 2 * g, w, t),         // d
            (x, y + t + g, t, 2 * t + g),         // e
            (x, y, t, 2 * t + g),                 // f
            (x, y + t + g, w, t),                 // g
        ];
        for (bit, (bx, by, bw, bh)) in bars.iter().enumerate() {
            if on & (1 << bit) != 0 {
                fill(*bx, *by, *bw, *bh, colour);
            }
        }
    }
    if mark.update {
        // The arc's dot, in the corner the digits left free.
        let r = (dot as f32 - 1.0) / 2.0;
        let (cx, cy) = (size as f32 - r - 0.5, r);
        for y in 0..dot {
            for x in size.saturating_sub(dot)..size {
                let (dx, dy) = (x as f32 + 0.5 - cx - 0.5, y as f32 + 0.5 - cy - 0.5);
                if dx * dx + dy * dy <= (r + 0.35) * (r + 0.35) {
                    fill(x, y, 1, 1, p.warn);
                }
            }
        }
    }
    out
}

/// The application icon: the product's mark on a plate.
///
/// The tray mark alone is a thin ring on nothing, which is right beside a
/// clock and wrong in Finder, where every neighbour is a filled rounded
/// square on Apple's icon grid. Same drawing code, same arc, with the
/// plate and the inset the grid asks for.
pub fn app_icon(size: u32) -> Vec<u8> {
    let size = size.max(16);
    let ss = supersample(size);
    let mut c = Canvas::new(size, ss);
    let s = (size * ss) as f64;
    // Apple's grid: the rounded square is 824 of 1024 wide, with a corner
    // radius of about 185 of that square.
    let inset = s * (1024.0 - 824.0) / 2.0 / 1024.0;
    let radius = s * 824.0 / 1024.0 * 185.0 / 824.0;
    let (x0, y0, x1, y1) = (inset, inset, s - inset, s - inset);
    for y in 0..c.size {
        for x in 0..c.size {
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            // Distance to the rounded rectangle, done as a rectangle
            // shrunk by the radius plus a circle of that radius.
            let cx = px.clamp(x0 + radius, x1 - radius);
            let cy = py.clamp(y0 + radius, y1 - radius);
            let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
            if d > radius {
                continue;
            }
            // A plain vertical ramp: the reference bar's ground, a shade
            // lighter at the top so the plate is not a flat rectangle.
            let t = ((py - y0) / (y1 - y0)).clamp(0.0, 1.0) as f32;
            let top = [0x25u8, 0x2a, 0x36];
            let bottom = [0x14u8, 0x17, 0x1f];
            let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
            c.put(
                x,
                y,
                [
                    mix(top[0], bottom[0]),
                    mix(top[1], bottom[1]),
                    mix(top[2], bottom[2]),
                ],
                1.0,
            );
        }
    }
    // The mark, drawn into the middle of the plate at the size the grid
    // leaves for it, then composited over the plate.
    let inner_px = ((s - 2.0 * inset) * 0.62 / ss as f64).round().max(8.0) as u32;
    let mark = render(app_mark(), inner_px, Appearance::Dark);
    let off = ((size as f64 - inner_px as f64) / 2.0).round() as i64;
    let mut out = c.resolve(size);
    for y in 0..inner_px {
        for x in 0..inner_px {
            let sx = x as i64 + off;
            let sy = y as i64 + off;
            if sx < 0 || sy < 0 || sx >= size as i64 || sy >= size as i64 {
                continue;
            }
            let si = ((y * inner_px + x) * 4) as usize;
            let a = mark[si + 3] as f32 / 255.0;
            if a <= 0.0 {
                continue;
            }
            let di = ((sy as u32 * size + sx as u32) * 4) as usize;
            for k in 0..3 {
                let over = mark[si + k] as f32;
                let under = out[di + k] as f32;
                out[di + k] = (over * a + under * (1.0 - a)).round() as u8;
            }
            out[di + 3] = out[di + 3].max(mark[si + 3]);
        }
    }
    out
}

/// The six states the design page names, in its order, with the name it
/// gives each.
///
/// One list, three readers: the tests that prove the six are six
/// different pictures, the PNG dump, and the `HOPSENSE_TRAY_SHOT` walk
/// that puts each of them on a real menu bar in turn. What is asserted
/// and what is looked at cannot drift apart while they read the same
/// array.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn design_states() -> [(&'static str, Mark); 6] {
    [
        (
            "excellent",
            Mark {
                state: IconState::Scored(94),
                update: false,
            },
        ),
        (
            "degraded",
            Mark {
                state: IconState::Scored(61),
                update: false,
            },
        ),
        (
            "outage",
            Mark {
                state: IconState::Outage,
                update: false,
            },
        ),
        (
            "no-data",
            Mark {
                state: IconState::Idle,
                update: false,
            },
        ),
        (
            "paused",
            Mark {
                state: IconState::Paused,
                update: false,
            },
        ),
        (
            "update-ready",
            Mark {
                state: IconState::Scored(94),
                update: true,
            },
        ),
    ]
}

/// The mark the application icon shows: the scored arc, which is the
/// product's own mark and the one the tray draws all day.
pub fn app_mark() -> Mark {
    Mark {
        state: IconState::Scored(96),
        update: false,
    }
}

/// The bounding box of the update dot in device pixels, `(x0, y0, x1, y1)`
/// inclusive. Used by the test that proves the dot leaves the arc alone.
#[cfg(test)]
pub fn update_dot_box(size: u32) -> (u32, u32, u32, u32) {
    let size = size.max(8);
    let ss = supersample(size);
    let g = Geometry::new(size, ss);
    let halo = g.dot_r + f64::max(ss as f64, 0.022 * (size * ss) as f64);
    let to_px = |v: f64| (v / ss as f64).floor().max(0.0) as u32;
    let hi = |v: f64| ((v / ss as f64).ceil() as u32).min(size - 1);
    (
        to_px(g.dot_c.0 - halo),
        to_px(g.dot_c.1 - halo),
        hi(g.dot_c.0 + halo),
        hi(g.dot_c.1 + halo),
    )
}

#[cfg(test)]
mod tests {

    // ------------------------------------------------------------ digits

    fn alphas(px: &[u8]) -> Vec<u8> {
        px.chunks_exact(4).map(|p| p[3]).collect()
    }

    /// The box a drawing covers, as (left, top, right, bottom), inclusive.
    fn covered(px: &[u8], size: u32) -> Option<(u32, u32, u32, u32)> {
        let mut b: Option<(u32, u32, u32, u32)> = None;
        for (i, a) in alphas(px).iter().enumerate() {
            if *a == 0 {
                continue;
            }
            let (x, y) = (i as u32 % size, i as u32 / size);
            b = Some(match b {
                None => (x, y, x, y),
                Some((l, t, r, bt)) => (l.min(x), t.min(y), r.max(x), bt.max(y)),
            });
        }
        b
    }

    fn scored(i: i64, update: bool) -> Mark {
        Mark {
            state: IconState::Scored(i),
            update,
        }
    }

    /// Every index from 0 to 100 fits every bar size, in whole pixels of
    /// the band's colour and nothing else: no smoothing to blur a 15 px
    /// digit, no ink outside the box.
    #[test]
    fn the_digits_fit_every_size_in_whole_pixels_of_the_bands_colour() {
        let p = palette(Appearance::Dark);
        for size in [12, 15, 16, 18, 20, 22, 24, 32, 44] {
            for i in [0, 7, 42, 58, 88, 94, 99, 100] {
                let px = render_digits(scored(i, false), size, &p);
                assert_eq!(px.len(), (size * size * 4) as usize);
                let want = band_in(i, &p);
                for c in px.chunks_exact(4) {
                    assert!(c[3] == 0 || c[3] == 255, "{size} {i}: alpha {}", c[3]);
                    if c[3] == 255 {
                        assert_eq!([c[0], c[1], c[2]], want, "{size} {i}");
                    }
                }
                let (l, t, r, b) = covered(&px, size).unwrap();
                assert!(
                    r < size && b < size && l > 0 || size < 16,
                    "{size} {i}: {l} {t} {r} {b}"
                );
                // Tall enough to read: over half the box.
                assert!((b - t + 1) * 2 > size, "{size} {i}: {} tall", b - t + 1);
            }
        }
    }

    /// Two different indexes are two different pictures at the smallest
    /// size, and the strokes are at least two pixels from 15 px up.
    #[test]
    fn each_index_is_its_own_picture_at_a_bars_size() {
        let p = palette(Appearance::Dark);
        for size in [12, 15] {
            let all: std::collections::HashSet<Vec<u8>> = (0..=100)
                .map(|i| alphas(&render_digits(scored(i, false), size, &p)))
                .collect();
            assert_eq!(all.len(), 101, "{size}");
        }
        let l = digits_layout(15, 2, 0);
        assert_eq!((l.w, l.h, l.t), (6, 12, 2));
        assert!(digits_layout(15, 3, 0).w * 3 + 2 * digits_layout(15, 3, 0).gap <= 15);
    }

    /// The update dot takes the top right corner and the digits move under
    /// it, so neither covers the other.
    #[test]
    fn the_update_dot_sits_above_the_digits() {
        let p = palette(Appearance::Dark);
        for size in [15, 22, 32] {
            let px = render_digits(scored(88, true), size, &p);
            let plain = render_digits(scored(88, false), size, &p);
            let warn: Vec<usize> = px
                .chunks_exact(4)
                .enumerate()
                .filter(|(_, c)| c[3] == 255 && [c[0], c[1], c[2]] == p.warn)
                .map(|(i, _)| i)
                .collect();
            assert!(!warn.is_empty(), "{size}: a dot");
            assert!(
                warn.iter().all(|i| (*i as u32 / size) < size / 3),
                "{size}: in the top third"
            );
            assert_ne!(px, plain);
        }
    }

    /// A state with no index draws the mark it always drew: the cross, the
    /// bars, the ring.
    #[test]
    fn without_an_index_the_digits_are_the_mark() {
        let p = palette(Appearance::Dark);
        for state in [
            IconState::Outage,
            IconState::Paused,
            IconState::Idle,
            IconState::Lookups,
        ] {
            let m = Mark {
                state,
                update: false,
            };
            assert_eq!(render_digits(m, 22, &p), render_in(m, 22, &p));
        }
        assert_eq!(
            render_in(scored(91, false), 22, &p),
            render(scored(91, false), 22, Appearance::Dark)
        );
    }

    /// `HOPSENSE_ICON_SHOT=<dir>`: every size and a few states as PNGs, to
    /// look at what a bar will draw.
    #[test]
    fn digits_written_to_look_at() {
        let Some(dir) = std::env::var_os("HOPSENSE_ICON_SHOT") else {
            return;
        };
        let p = palette(Appearance::Dark);
        let dir = std::path::PathBuf::from(dir);
        for size in [12, 15, 16, 22, 32] {
            for (name, m) in [
                ("94", scored(94, false)),
                ("58", scored(58, false)),
                ("7", scored(7, false)),
                ("100", scored(100, false)),
                ("88u", scored(88, true)),
                (
                    "down",
                    Mark {
                        state: IconState::Outage,
                        update: false,
                    },
                ),
            ] {
                let png = crate::png::encode_rgba(&render_digits(m, size, &p), size);
                std::fs::write(dir.join(format!("d{size}-{name}.png")), png).unwrap();
            }
        }
    }
    use super::*;

    const BOTH: [Appearance; 2] = [Appearance::Dark, Appearance::Light];

    fn hash(px: &[u8]) -> u64 {
        // FNV-1a: a golden value per state, so an accidental restyle shows
        // up as a changed number in the diff.
        let mut h: u64 = 0xcbf29ce484222325;
        for b in px {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }

    fn opaque_pixels(px: &[u8]) -> usize {
        px.chunks_exact(4).filter(|p| p[3] > 0).count()
    }

    /// Pixels the eye actually sees as the mark: the track is deliberately
    /// faint, so "did it draw anything" has to mean "anything solid".
    fn solid_pixels(px: &[u8]) -> usize {
        px.chunks_exact(4).filter(|p| p[3] > 128).count()
    }

    fn mark(state: IconState) -> Mark {
        Mark {
            state,
            update: false,
        }
    }

    /// Write every state at every size a platform asks for, as PNGs, when
    /// `HOPSENSE_ICON_DUMP` names a directory. Not an assertion: the point
    /// of this repository's tray history is that nobody could see the mark,
    /// so this is the hook that puts it on a screen. Silent and skipped
    /// when the variable is unset, so CI never writes anything.
    #[test]
    fn the_dump_writes_every_state_when_asked() {
        let Ok(dir) = std::env::var("HOPSENSE_ICON_DUMP") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("dump dir");
        for size in [16u32, 18, 22, 32, 36, 44, 64] {
            for (name, m) in design_states() {
                for (suffix, on) in [("", Appearance::Dark), ("-light", Appearance::Light)] {
                    let png = crate::png::encode_rgba(&render(m, size, on), size);
                    std::fs::write(dir.join(format!("{name}{suffix}-{size}.png")), png)
                        .expect("write");
                }
            }
        }
        for size in [128u32, 512] {
            std::fs::write(
                dir.join(format!("app-{size}.png")),
                crate::png::encode_rgba(&app_icon(size), size),
            )
            .expect("write");
        }
    }

    #[test]
    fn every_state_draws_something_and_they_differ_at_both_sizes() {
        for on in BOTH {
            for size in [16u32, 18, 32] {
                let states: Vec<Mark> = design_states().iter().map(|(_, m)| *m).collect();
                let buffers: Vec<Vec<u8>> = states.iter().map(|m| render(*m, size, on)).collect();
                for (m, px) in states.iter().zip(&buffers) {
                    assert_eq!(px.len(), (size * size * 4) as usize, "{m:?} at {size}");
                    assert!(
                        opaque_pixels(px) > (size as usize * size as usize) / 20,
                        "{m:?} at {size} on {on:?} drew almost nothing"
                    );
                    // The margin keeps the corners clear.
                    assert_eq!(px[3], 0, "{m:?} at {size} touches the top-left corner");
                }
                for i in 0..buffers.len() {
                    for j in (i + 1)..buffers.len() {
                        assert_ne!(
                            buffers[i], buffers[j],
                            "{:?} and {:?} look the same at {size} on {on:?}",
                            states[i], states[j]
                        );
                    }
                }
            }
        }
    }

    /// The defect a screenshot found and a unit test did not: at the size
    /// a menu bar actually asks for, the six states have to be six
    /// different pictures *of the part you can see*. Comparing whole
    /// buffers passes on a one-pixel difference in a 22 %-alpha track,
    /// which is invisible, so this compares only the solid ink.
    #[test]
    fn the_states_differ_in_what_is_solid_not_only_in_the_track() {
        for on in BOTH {
            for size in [16u32, 18, 22, 36] {
                let states = design_states();
                let solid: Vec<Vec<bool>> = states
                    .iter()
                    .map(|(_, m)| {
                        render(*m, size, on)
                            .chunks_exact(4)
                            .map(|p| p[3] > 128)
                            .collect()
                    })
                    .collect();
                for (i, (name, _)) in states.iter().enumerate() {
                    let n = solid[i].iter().filter(|b| **b).count();
                    assert!(
                        n >= size as usize,
                        "{name} at {size} on {on:?} has only {n} solid pixels: \
                         it will read as a smudge"
                    );
                }
                for i in 0..states.len() {
                    for j in (i + 1)..states.len() {
                        let differing = solid[i]
                            .iter()
                            .zip(&solid[j])
                            .filter(|(a, b)| a != b)
                            .count();
                        assert!(
                            differing >= size as usize / 2,
                            "{} and {} differ in only {differing} solid pixels at {size} \
                             on {on:?}: two states that look alike on a real bar",
                            states[i].0,
                            states[j].0
                        );
                    }
                }
            }
        }
    }

    /// The bug that would put a Tokyo Night green on a white menu bar:
    /// every colour the mark can draw has to carry against the ground its
    /// appearance implies.
    #[test]
    fn every_ink_reads_against_the_bar_it_is_drawn_on() {
        // WCAG relative luminance, and the contrast ratio from it.
        fn lum(c: [u8; 3]) -> f64 {
            let f = |v: u8| {
                let v = v as f64 / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
        }
        fn ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
            let (x, y) = (lum(a), lum(b));
            (x.max(y) + 0.05) / (x.min(y) + 0.05)
        }
        // The two grounds: the design page's own menu-bar colours.
        let dark_bar = [0x1cu8, 0x1d, 0x22];
        let light_bar = [0xf6u8, 0xf6, 0xf8];
        for (on, bar) in [(Appearance::Dark, dark_bar), (Appearance::Light, light_bar)] {
            let p = palette(on);
            for (what, ink) in [
                ("ok", p.ok),
                ("warn", p.warn),
                ("bad", p.bad),
                ("ink", p.ink),
                ("accent", p.accent),
            ] {
                let r = ratio(ink, bar);
                assert!(
                    r >= 3.0,
                    "{what} on the {on:?} bar is {r:.2}:1; a 16 px mark needs 3:1"
                );
            }
        }
        // And the light palette is not the dark one: a single palette is
        // exactly the defect this test exists for.
        assert_ne!(palette(Appearance::Dark), palette(Appearance::Light));
        // The hues stay: green is still the greenest channel, red still
        // the reddest, so the meaning survives the lightness change.
        for p in [palette(Appearance::Dark), palette(Appearance::Light)] {
            assert!(p.ok[1] > p.ok[0] && p.ok[1] > p.ok[2], "ok is green");
            assert!(p.bad[0] > p.bad[1] && p.bad[0] > p.bad[2], "bad is red");
            assert!(
                p.warn[0] > p.warn[2] && p.warn[1] > p.warn[2],
                "warn is amber"
            );
        }
    }

    #[test]
    fn the_arc_grows_with_the_index_and_the_colour_follows_the_band() {
        for on in BOTH {
            let coloured = |index: i64| {
                let px = render(mark(IconState::Scored(index)), 32, on);
                let want = band_colour(index, on);
                px.chunks_exact(4)
                    .filter(|p| p[3] > 128 && p[0] == want[0] && p[1] == want[1] && p[2] == want[2])
                    .count()
            };
            let arcs: Vec<usize> = [0i64, 25, 50, 75, 100]
                .iter()
                .map(|i| coloured(*i))
                .collect();
            // A score of zero is a score: the needle's cap sits at the top
            // rather than the mark vanishing into a bare track.
            assert!(arcs[0] > 0, "a score of 0 must still draw its cap");
            for w in arcs.windows(2) {
                assert!(w[1] > w[0], "the sweep must grow: {arcs:?}");
            }
            // The band thresholds are the spec's.
            let p = palette(on);
            assert_eq!(band_colour(95, on), p.ok);
            assert_eq!(band_colour(85, on), p.ok);
            assert_eq!(band_colour(75, on), p.warn);
            assert_eq!(band_colour(60, on), p.warn);
            assert_eq!(band_colour(20, on), p.bad);
            // An index outside 0..=100 cannot draw more than a full turn.
            assert_eq!(
                render(mark(IconState::Scored(100)), 32, on),
                render(mark(IconState::Scored(150)), 32, on)
            );
            assert_eq!(
                render(mark(IconState::Scored(0)), 32, on),
                render(mark(IconState::Scored(-5)), 32, on)
            );
        }
    }

    #[test]
    fn the_same_mark_draws_the_same_bytes_twice() {
        for on in BOTH {
            for size in [16u32, 22, 32, 44] {
                for state in [
                    IconState::Scored(72),
                    IconState::Outage,
                    IconState::Lookups,
                    IconState::Idle,
                    IconState::Paused,
                ] {
                    let m = mark(state);
                    assert_eq!(
                        render(m, size, on),
                        render(m, size, on),
                        "{state:?} at {size}"
                    );
                    let u = Mark {
                        state,
                        update: true,
                    };
                    assert_eq!(render(u, size, on), render(u, size, on));
                }
            }
        }
    }

    #[test]
    fn the_update_dot_changes_only_its_own_corner() {
        let size = 36;
        for on in BOTH {
            for state in [
                IconState::Scored(94),
                IconState::Outage,
                IconState::Lookups,
                IconState::Idle,
                IconState::Paused,
            ] {
                let plain = render(mark(state), size, on);
                let with_dot = render(
                    Mark {
                        state,
                        update: true,
                    },
                    size,
                    on,
                );
                assert_ne!(plain, with_dot, "{state:?}: the dot must be visible");
                let (x0, y0, x1, y1) = update_dot_box(size);
                for y in 0..size {
                    for x in 0..size {
                        let i = ((y * size + x) * 4) as usize;
                        if plain[i..i + 4] != with_dot[i..i + 4] {
                            assert!(
                                (x0..=x1).contains(&x) && (y0..=y1).contains(&y),
                                "{state:?}: pixel ({x}, {y}) changed outside the dot's corner"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Golden hashes at 36 px, which is 18 points on a Retina menu bar and
    /// what macOS actually rasterises. A restyle is a deliberate change:
    /// update these numbers in the same commit and say why.
    #[test]
    fn golden_hashes_at_36_px() {
        let mut got: Vec<(String, u64)> = Vec::new();
        for (on, tag) in [(Appearance::Dark, "dark"), (Appearance::Light, "light")] {
            for (name, m) in design_states() {
                got.push((format!("{name}-{tag}"), hash(&render(m, 36, on))));
            }
        }
        let want: [(&str, u64); 12] = [
            ("excellent-dark", 0xe18e6616ef7bc279),
            ("degraded-dark", 0xc1d30828f5d44a14),
            ("outage-dark", 0x92851fd617ed47c5),
            ("no-data-dark", 0xa4711ecf32818da9),
            ("paused-dark", 0x14759997d1daaaa5),
            ("update-ready-dark", 0xd16c440b9ef7c8d1),
            ("excellent-light", 0xd21c26213dc4717b),
            ("degraded-light", 0x1623bcb326b6e9fb),
            ("outage-light", 0xc9c617d0a0260095),
            ("no-data-light", 0x93defdacdd251149),
            ("paused-light", 0x4d2cb710bec49345),
            ("update-ready-light", 0x27fc32a544d1a5cf),
        ];
        if std::env::var("HOPSENSE_PRINT_ICON_HASHES").is_ok() {
            for (n, h) in &got {
                println!("(\"{n}\", 0x{h:016x}),");
            }
            return;
        }
        for ((name, want), (_, got)) in want.iter().zip(&got) {
            assert_eq!(
                *want, *got,
                "{name} changed: update the golden hash on purpose"
            );
        }
    }

    #[test]
    fn every_size_a_platform_asks_for_draws_something() {
        // 36 is what macOS asks for (18 points at 2×) and 18 the 1× case;
        // 16, 20 and 24 are Windows's small-icon metric at 100 %, 125 %
        // and 150 %. The buffer's length is the contract `Icon::from_rgba`
        // checks, and an empty picture is an invisible item, so both are
        // asserted.
        let marks = [
            Mark {
                state: IconState::Scored(96),
                update: false,
            },
            Mark {
                state: IconState::Scored(0),
                update: false,
            },
            Mark {
                state: IconState::Scored(42),
                update: true,
            },
            Mark {
                state: IconState::Outage,
                update: false,
            },
            Mark {
                state: IconState::Idle,
                update: false,
            },
            Mark {
                state: IconState::Paused,
                update: true,
            },
        ];
        for on in BOTH {
            for size in [8u32, 16, 18, 20, 22, 24, 32, 36, 44, 64, 88, 128, 256] {
                for mark in marks {
                    for (what, px) in [
                        ("arc", render(mark, size, on)),
                        ("disc", disc(mark, size, on)),
                    ] {
                        assert_eq!(
                            px.len(),
                            (size as usize) * (size as usize) * 4,
                            "{what} at {size}px is not {size}\u{d7}{size} RGBA"
                        );
                        // Four solid pixels is the floor for *anything*:
                        // an empty or all-transparent bitmap is an
                        // invisible menu-bar item, which is the bug this
                        // whole file is careful about. A gauge reading
                        // zero is legitimately small — it is one round cap
                        // at twelve o'clock — so the stronger "reads as a
                        // picture" floor is asserted for the six design
                        // states in `the_states_differ_in_what_is_solid…`.
                        assert!(
                            solid_pixels(&px) >= 4,
                            "{what} at {size}px for {mark:?} on {on:?} drew almost nothing: \
                             {} solid pixels",
                            solid_pixels(&px)
                        );
                    }
                }
            }
        }
    }

    /// The menu's dot: the right length, the colour everywhere, solid in
    /// the middle, clear in the corners, and the same pixels the macOS
    /// menu drew before the drawing moved here.
    #[test]
    fn the_menu_dot_is_a_solid_disc_in_its_colour_with_clear_corners() {
        let rgb = [0x12, 0x34, 0x56];
        let px = dot(rgb, 32);
        assert_eq!(px.len(), 32 * 32 * 4);
        assert!(px.chunks_exact(4).all(|p| p[..3] == rgb), "one colour");
        let alpha = |x: usize, y: usize| px[(y * 32 + x) * 4 + 3];
        assert_eq!(alpha(15, 15), 255, "solid in the middle");
        assert_eq!(alpha(0, 0), 0, "clear in the corner");
        assert_eq!(alpha(15, 2), 0, "the radius stops short of the edge");
        // The old macOS arithmetic, written out once more: a byte-for-byte
        // match means the Mac's menu did not change when it moved.
        let mut old = Vec::new();
        for y in 0..32u32 {
            for x in 0..32u32 {
                let d = ((x as f64 - 15.5).powi(2) + (y as f64 - 15.5).powi(2)).sqrt();
                let a = ((10.5 - d).clamp(0.0, 1.0) * 255.0).round() as u8;
                old.extend_from_slice(&[rgb[0], rgb[1], rgb[2], a]);
            }
        }
        assert_eq!(px, old);
        assert_eq!(dot(rgb, 0).len(), 8 * 8 * 4, "the floor, as `render` has");
    }

    #[test]
    fn a_size_below_the_floor_still_returns_the_floor_squared() {
        // `render` will not draw below 8 px. The caller clamps to the same
        // floor, so the length and the width it declares always agree.
        let m = Mark {
            state: IconState::Idle,
            update: false,
        };
        assert_eq!(render(m, 1, Appearance::Dark).len(), 8 * 8 * 4);
        assert_eq!(disc(m, 0, Appearance::Light).len(), 8 * 8 * 4);
        assert_eq!(app_icon(1).len(), 16 * 16 * 4);
    }

    #[test]
    fn the_disc_carries_the_state_colour() {
        for on in BOTH {
            let centre = |px: &[u8]| {
                let i = ((16 * 32) + 16) * 4;
                [px[i], px[i + 1], px[i + 2]]
            };
            assert_eq!(
                centre(&disc(
                    Mark {
                        state: IconState::Scored(96),
                        update: false
                    },
                    32,
                    on
                )),
                palette(on).ok
            );
            assert_eq!(
                centre(&disc(
                    Mark {
                        state: IconState::Outage,
                        update: false
                    },
                    32,
                    on
                )),
                palette(on).bad
            );
            assert_eq!(
                centre(&disc(
                    Mark {
                        state: IconState::Lookups,
                        update: false
                    },
                    32,
                    on
                )),
                palette(on).warn
            );
            // The drawn mark: amber at its centre, where a score arc and the
            // outage cross have nothing of that colour.
            let lookups = render(mark(IconState::Lookups), 32, on);
            let at = |px: &[u8]| {
                [
                    px[16 * 32 * 4 + 16 * 4],
                    px[16 * 32 * 4 + 16 * 4 + 1],
                    px[16 * 32 * 4 + 16 * 4 + 2],
                ]
            };
            assert_eq!(at(&lookups), palette(on).warn);
            assert_ne!(
                render(mark(IconState::Lookups), 32, on),
                render(mark(IconState::Outage), 32, on)
            );
        }
    }

    /// The application icon is a plate, not the bare tray ring: in Finder
    /// every neighbour is a filled rounded square, and a floating ring
    /// reads as a broken image.
    #[test]
    fn the_app_icon_is_a_plate_with_the_mark_on_it() {
        let size = 128u32;
        let px = app_icon(size);
        assert_eq!(px.len(), (size * size * 4) as usize);
        let at = |x: u32, y: u32| {
            let i = ((y * size + x) * 4) as usize;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        // The corners are outside the rounded square.
        assert_eq!(at(0, 0)[3], 0, "top-left corner is not painted");
        assert_eq!(at(size - 1, size - 1)[3], 0, "bottom-right corner is clear");
        // The middle of each edge is inside it, and opaque.
        assert_eq!(
            at(size / 2, size / 8 + 2)[3],
            255,
            "the plate covers the top"
        );
        assert_eq!(
            at(size / 2, size / 2)[3],
            255,
            "the plate covers the middle"
        );
        // The mark is on it: some pixel carries the band's green.
        let green = palette(Appearance::Dark).ok;
        let hits = px
            .chunks_exact(4)
            .filter(|p| p[0] == green[0] && p[1] == green[1] && p[2] == green[2])
            .count();
        assert!(
            hits > size as usize,
            "the arc is on the plate: {hits} pixels"
        );
        // And the tray mark is not the app icon: an app icon that is the
        // menu-bar picture is the bug this replaced.
        assert_ne!(px, render(app_mark(), size, Appearance::Dark));
    }

    /// `probe/spec/look.json` is the one copy of HopSense's colours
    /// (design/web-check.md, "One look"); this file's own
    /// constants are a second one, read at compile time rather than at
    /// run time so the mark never does file I/O. A drift test is what
    /// keeps the two from quietly disagreeing.
    #[test]
    fn mark_colours_match_look_json() {
        let look: serde_json::Value =
            serde_json::from_str(include_str!("../../../spec/look.json")).expect("parse look.json");

        fn hex3(s: &str) -> [u8; 3] {
            let s = s.trim_start_matches('#');
            let byte =
                |i: usize| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).expect("two hex digits");
            [byte(0), byte(1), byte(2)]
        }
        let role = |name: &str, appearance: &str| {
            hex3(
                look["colors"][name][appearance]
                    .as_str()
                    .unwrap_or_else(|| panic!("look.json colors.{name}.{appearance}")),
            )
        };

        assert_eq!(OK, role("ok", "dark"));
        assert_eq!(WARN, role("warn", "dark"));
        assert_eq!(BAD, role("bad", "dark"));
        assert_eq!(IDLE, role("tray-idle", "dark"));
        assert_eq!(OK_LIGHT, role("ok", "light"));
        assert_eq!(WARN_LIGHT, role("warn", "light"));
        assert_eq!(BAD_LIGHT, role("bad", "light"));
        assert_eq!(IDLE_LIGHT, role("tray-idle", "light"));
    }
}
