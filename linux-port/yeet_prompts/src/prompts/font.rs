//! Glyph outlines from the system's font files, for the key caps' labels: PengVIn's
//! crates/rico/src/prompts/font_native.rs, which reads TrueType itself, as a Linux process has no
//! GDI. Changed here: where the files are looked for (also under Windows and Wine), and signs
//! drawn by hand for a system whose fonts lack them.


use std::collections::HashMap;
use std::path::{Path, PathBuf};

use larp_formats::gfx::{Contour, Edge};

use super::{EmPoint, Glyph};

#[derive(Clone, Copy, Debug)]
enum Face {
    Letters,
    Signs,
}

impl Face {
    fn files(self) -> &'static [&'static str] {
        match self {
            Self::Letters => &[
                "segoeuib.ttf",
                "liberationsans-bold.ttf",
                "arialbd.ttf",
                "dejavusans-bold.ttf",
                "notosans-bold.ttf",
                "tahomabd.ttf",
            ],
            Self::Signs => &[
                "seguisym.ttf",
                "dejavusans.ttf",
                "notosanssymbols-regular.ttf",
                "notosanssymbols2-regular.ttf",
            ],
        }
    }
}

pub(super) struct Fonts {
    letters: Option<Font>,
    signs: Option<Font>,
}

impl Fonts {
    pub(super) fn open() -> Self {
        let files = font_files();
        let open = |face: Face| {
            let found = face.files().iter().find_map(|name| {
                let path = files.get(*name)?;
                Some((path, Font::read(path)?))
            });
            match &found {
                Some((path, _)) => crate::log(&format!("prompts: {face:?} are drawn with {}", path.display())),
                None => crate::log(&format!("prompts: no font of the system for {face:?}")),
            }
            found.map(|(_, font)| font)
        };
        Self {
            letters: open(Face::Letters),
            signs: open(Face::Signs),
        }
    }

    pub(super) fn glyph(&self, character: char) -> Option<Glyph> {
        let from = |font: &Option<Font>| font.as_ref()?.glyph(character);
        from(&self.letters).or_else(|| from(&self.signs)).or_else(|| drawn_sign(character))
    }
}

/// The folders fonts are in: Windows', and those of Linux, which Wine and the native process
/// (rust/yeet_kernel32) show as drive Z:. Inside Steam's container the system's own are under
/// /run/host.
fn font_roots() -> Vec<PathBuf> {
    const UNIX: [&str; 4] =
        ["/usr/share/fonts", "/usr/local/share/fonts", "/run/host/fonts", "/run/host/usr/share/fonts"];
    let mut roots = Vec::new();
    if cfg!(windows) {
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\windows".into());
        roots.push(Path::new(&windows).join("Fonts"));
        roots.extend(UNIX.iter().map(|dir| PathBuf::from(format!("Z:{dir}"))));
    } else {
        roots.extend(UNIX.iter().map(PathBuf::from));
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        roots.push(home.join(".local/share/fonts"));
        roots.push(home.join(".fonts"));
    }
    roots
}

fn font_files() -> HashMap<String, PathBuf> {
    let mut files = HashMap::new();
    for root in font_roots() {
        walk(&root, 4, &mut files);
    }
    files
}

/// The signs of Enter and Backspace and the arrows, for fonts without them; as in a font, outer
/// contours clockwise (y up) and holes the other way.
fn drawn_sign(character: char) -> Option<Glyph> {
    const BACKSPACE: [EmPoint; 5] = [[0.0, 0.35], [0.3, 0.7], [1.0, 0.7], [1.0, 0.0], [0.3, 0.0]];
    const CROSS: [EmPoint; 12] = [
        [0.42, 0.21], [0.56, 0.35], [0.42, 0.49], [0.49, 0.56], [0.63, 0.42], [0.77, 0.56],
        [0.84, 0.49], [0.70, 0.35], [0.84, 0.21], [0.77, 0.14], [0.63, 0.28], [0.49, 0.14],
    ];
    const ENTER: [EmPoint; 9] = [
        [0.0, 0.25], [0.3, 0.5], [0.3, 0.32], [0.76, 0.32], [0.76, 0.7], [0.9, 0.7], [0.9, 0.18],
        [0.3, 0.18], [0.3, 0.0],
    ];
    const LEFT: [EmPoint; 7] = [
        [0.0, 0.35], [0.35, 0.65], [0.35, 0.43], [0.9, 0.43], [0.9, 0.27], [0.35, 0.27], [0.35, 0.05],
    ];
    let outline = |points: &[EmPoint], turn: fn(EmPoint) -> EmPoint| {
        let start = turn(points[0]);
        let rest = points[1..].iter().map(|&p| Edge::Line(turn(p)));
        Contour { start, edges: rest.chain([Edge::Line(start)]).collect() }
    };
    let same: fn(EmPoint) -> EmPoint = |p| p;
    let contours = match character {
        '\u{232B}' => {
            let mut cross = CROSS;
            cross.reverse();
            vec![outline(&BACKSPACE, same), outline(&cross, same)]
        }
        '\u{21B5}' => vec![outline(&ENTER, same)],
        // Quarter turns of one arrow, which keep it clockwise.
        '\u{2190}' => vec![outline(&LEFT, same)],
        '\u{2191}' => vec![outline(&LEFT, |[x, y]| [y, 0.9 - x])],
        '\u{2192}' => vec![outline(&LEFT, |[x, y]| [0.9 - x, 0.7 - y])],
        '\u{2193}' => vec![outline(&LEFT, |[x, y]| [0.7 - y, x])],
        _ => return None,
    };
    Some(Glyph { contours, advance_ems: 1.05 })
}

fn walk(dir: &Path, depth: u32, files: &mut HashMap<String, PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if depth > 0 {
                walk(&path, depth - 1, files);
            }
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            files.entry(name.to_ascii_lowercase()).or_insert(path);
        }
    }
}

const LARGEST_FONT_BYTES: u64 = 64 << 20;
const DEEPEST_COMPOSITE: u32 = 4;

struct Font {
    bytes: Vec<u8>,
    units_per_em: f64,
    long_loca: bool,
    glyphs: u16,
    long_metrics: u16,
    cmap: usize,
    loca: usize,
    glyf: usize,
    hmtx: usize,
}

impl Font {
    fn read(path: &Path) -> Option<Self> {
        if std::fs::metadata(path).ok()?.len() > LARGEST_FONT_BYTES {
            return None;
        }
        Self::parse(std::fs::read(path).ok()?)
    }

    fn parse(bytes: Vec<u8>) -> Option<Self> {
        let b = Bytes(&bytes);
        if !matches!(b.u32(0)?, 0x0001_0000 | 0x7472_7565) {
            return None;
        }
        let table = |tag: &[u8; 4]| {
            (0..usize::from(b.u16(4)?))
                .map(|i| 12 + 16 * i)
                .find(|&at| bytes.get(at..at + 4) == Some(tag))
                .and_then(|at| usize::try_from(b.u32(at + 8)?).ok())
        };
        let head = table(b"head")?;
        let units_per_em = b.u16(head + 18).filter(|&u| u > 0)?;
        let font = Self {
            units_per_em: f64::from(units_per_em),
            long_loca: b.u16(head + 50)? != 0,
            glyphs: b.u16(table(b"maxp")? + 4)?,
            long_metrics: b.u16(table(b"hhea")? + 34)?,
            cmap: table(b"cmap")?,
            loca: table(b"loca")?,
            glyf: table(b"glyf")?,
            hmtx: table(b"hmtx")?,
            bytes,
        };
        font.long_metrics.checked_sub(1)?;
        Some(font)
    }

    fn b(&self) -> Bytes<'_> {
        Bytes(&self.bytes)
    }

    fn glyph(&self, character: char) -> Option<Glyph> {
        let index = self.index(u32::from(character)).filter(|&i| i != 0)?;
        let mut contours = Vec::new();
        self.outline(index, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 0, &mut contours)?;
        let metric = self.hmtx + 4 * usize::from(index.min(self.long_metrics - 1));
        let em = self.units_per_em;
        Some(Glyph {
            contours: contours
                .iter()
                .map(|c| c.map(|[x, y]| [x / em, y / em]))
                .collect(),
            advance_ems: f64::from(self.b().u16(metric)?) / em,
        })
    }

    fn index(&self, code: u32) -> Option<u16> {
        let b = self.b();
        let records = usize::from(b.u16(self.cmap + 2)?);
        let mut best: Option<(u16, usize)> = None;
        for i in 0..records {
            let at = self.cmap + 4 + 8 * i;
            let (platform, encoding) = (b.u16(at)?, b.u16(at + 2)?);
            let unicode = platform == 0 || (platform == 3 && matches!(encoding, 1 | 10));
            let table = self.cmap + usize::try_from(b.u32(at + 4)?).ok()?;
            let format = b.u16(table)?;
            if unicode && matches!(format, 4 | 12) && best.is_none_or(|(f, _)| f < format) {
                best = Some((format, table));
            }
        }
        match best? {
            (12, t) => (0..usize::try_from(b.u32(t + 12)?).ok()?)
                .map(|g| t + 16 + 12 * g)
                .find_map(|g| {
                    let (start, end) = (b.u32(g)?, b.u32(g + 4)?);
                    (start..=end).contains(&code).then(|| {
                        u16::try_from(b.u32(g + 8)? + (code - start)).ok()
                    })?
                }),
            (_, t) => {
                let code = u16::try_from(code).ok()?;
                let segments = usize::from(b.u16(t + 6)? / 2);
                let ends = t + 14;
                let starts = ends + 2 * segments + 2;
                let deltas = starts + 2 * segments;
                let ranges = deltas + 2 * segments;
                let s = (0..segments).find(|&s| b.u16(ends + 2 * s).is_some_and(|e| e >= code))?;
                let start = b.u16(starts + 2 * s)?;
                if code < start {
                    return None;
                }
                let delta = b.u16(deltas + 2 * s)?;
                let range = b.u16(ranges + 2 * s)?;
                if range == 0 {
                    return Some(code.wrapping_add(delta));
                }
                let at = ranges + 2 * s + usize::from(range) + 2 * usize::from(code - start);
                let glyph = b.u16(at)?;
                Some(if glyph == 0 { 0 } else { glyph.wrapping_add(delta) })
            }
        }
    }

    fn data(&self, index: u16) -> Option<(usize, usize)> {
        if index >= self.glyphs {
            return None;
        }
        let b = self.b();
        let i = usize::from(index);
        let (from, to) = if self.long_loca {
            (b.u32(self.loca + 4 * i)? as usize, b.u32(self.loca + 4 * i + 4)? as usize)
        } else {
            (
                2 * usize::from(b.u16(self.loca + 2 * i)?),
                2 * usize::from(b.u16(self.loca + 2 * i + 2)?),
            )
        };
        (to > from).then_some((self.glyf + from, self.glyf + to))
    }

    fn outline(&self, index: u16, m: [f64; 6], depth: u32, out: &mut Vec<Contour<EmPoint>>) -> Option<()> {
        let Some((at, end)) = self.data(index) else {
            return Some(());
        };
        let b = Bytes(self.bytes.get(..end)?);
        let contours = b.u16(at)?.cast_signed();
        if contours < 0 {
            return self.composite(&b, at + 10, m, depth, out);
        }
        let ends: Vec<usize> = (0..usize::try_from(contours).ok()?)
            .map(|c| b.u16(at + 10 + 2 * c).map(usize::from))
            .collect::<Option<_>>()?;
        let points = ends.last().map_or(0, |&e| e + 1);
        let instructions = at + 10 + 2 * ends.len();
        let mut p = instructions + 2 + usize::from(b.u16(instructions)?);
        let mut flags = Vec::with_capacity(points);
        while flags.len() < points {
            let flag = b.u8(p)?;
            p += 1;
            let repeat = if flag & 8 != 0 {
                p += 1;
                b.u8(p - 1)?
            } else {
                0
            };
            for _ in 0..=repeat {
                flags.push(flag);
            }
        }
        flags.truncate(points);
        let mut coordinate = |short: u8, same: u8| -> Option<Vec<i32>> {
            let mut value = 0i32;
            flags
                .iter()
                .map(|&f| {
                    if f & short != 0 {
                        let d = i32::from(b.u8(p)?);
                        p += 1;
                        value += if f & same != 0 { d } else { -d };
                    } else if f & same == 0 {
                        value += i32::from(b.u16(p)?.cast_signed());
                        p += 2;
                    }
                    Some(value)
                })
                .collect()
        };
        let xs = coordinate(2, 0x10)?;
        let ys = coordinate(4, 0x20)?;
        let mut from = 0;
        for end in ends {
            let points: Vec<(EmPoint, bool)> = (from..=end.min(points.saturating_sub(1)))
                .map(|i| {
                    let (x, y) = (f64::from(xs[i]), f64::from(ys[i]));
                    ([m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]], flags[i] & 1 != 0)
                })
                .collect();
            out.extend(contour(&points));
            from = end + 1;
        }
        Some(())
    }

    fn composite(
        &self,
        b: &Bytes<'_>,
        mut at: usize,
        m: [f64; 6],
        depth: u32,
        out: &mut Vec<Contour<EmPoint>>,
    ) -> Option<()> {
        if depth >= DEEPEST_COMPOSITE {
            return None;
        }
        let f2dot14 = |at: usize| Some(f64::from(b.u16(at)?.cast_signed()) / 16384.0);
        loop {
            let (flags, index) = (b.u16(at)?, b.u16(at + 2)?);
            at += 4;
            let (dx, dy) = if flags & 1 != 0 {
                at += 4;
                (b.u16(at - 4)?.cast_signed(), b.u16(at - 2)?.cast_signed())
            } else {
                at += 2;
                (i16::from(b.u8(at - 2)?.cast_signed()), i16::from(b.u8(at - 1)?.cast_signed()))
            };
            let (mut a, mut bb, mut c, mut d) = (1.0, 0.0, 0.0, 1.0);
            if flags & 0x08 != 0 {
                a = f2dot14(at)?;
                d = a;
                at += 2;
            } else if flags & 0x40 != 0 {
                (a, d) = (f2dot14(at)?, f2dot14(at + 2)?);
                at += 4;
            } else if flags & 0x80 != 0 {
                (a, bb, c, d) = (f2dot14(at)?, f2dot14(at + 2)?, f2dot14(at + 4)?, f2dot14(at + 6)?);
                at += 8;
            }
            // Components placed by matching points are left out: no label character has one.
            if flags & 2 != 0 {
                let (e, f) = (f64::from(dx), f64::from(dy));
                let inner = [
                    m[0] * a + m[2] * bb,
                    m[1] * a + m[3] * bb,
                    m[0] * c + m[2] * d,
                    m[1] * c + m[3] * d,
                    m[0] * e + m[2] * f + m[4],
                    m[1] * e + m[3] * f + m[5],
                ];
                self.outline(index, inner, depth + 1, out)?;
            }
            if flags & 0x20 == 0 {
                return Some(());
            }
        }
    }
}

fn contour(points: &[(EmPoint, bool)]) -> Option<Contour<EmPoint>> {
    let n = points.len();
    if n < 2 {
        return None;
    }
    let mid = |p: EmPoint, q: EmPoint| [(p[0] + q[0]) / 2.0, (p[1] + q[1]) / 2.0];
    let (start, first) = match points.iter().position(|&(_, on)| on) {
        Some(k) => (points[k].0, k + 1),
        None => (mid(points[0].0, points[1].0), 1),
    };
    let mut edges = Vec::new();
    let mut at = start;
    let mut control: Option<EmPoint> = None;
    let rest = (0..n).map(|i| points[(first + i) % n]);
    let rest: Vec<(EmPoint, bool)> = if points.iter().any(|&(_, on)| on) {
        rest.take(n - 1).collect()
    } else {
        rest.collect()
    };
    for (point, on) in rest.into_iter().chain([(start, true)]) {
        match (on, control.take()) {
            (true, Some(c)) => edges.push(Edge::Curve { control: c, to: point }),
            (true, None) if point != at => edges.push(Edge::Line(point)),
            (true, None) => continue,
            (false, Some(c)) => {
                let to = mid(c, point);
                edges.push(Edge::Curve { control: c, to });
                at = to;
                control = Some(point);
                continue;
            }
            (false, None) => {
                control = Some(point);
                continue;
            }
        }
        at = point;
    }
    (!edges.is_empty()).then_some(Contour { start, edges })
}

struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn u8(&self, at: usize) -> Option<u8> {
        self.0.get(at).copied()
    }

    fn u16(&self, at: usize) -> Option<u16> {
        Some(u16::from_be_bytes(*self.0.get(at..)?.first_chunk()?))
    }

    fn u32(&self, at: usize) -> Option<u32> {
        Some(u32::from_be_bytes(*self.0.get(at..)?.first_chunk()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Twice the area under a glyph's corners, clockwise (y up) positive.
    fn area(contour: &Contour<EmPoint>) -> f64 {
        let points: Vec<EmPoint> = contour.points().collect();
        let next = points.iter().cycle().skip(1);
        points.iter().zip(next).map(|(a, b)| a[1] * b[0] - a[0] * b[1]).sum()
    }

    #[test]
    fn drawn_signs_are_clockwise_with_holes_the_other_way() {
        for sign in "\u{232B}\u{21B5}\u{2190}\u{2191}\u{2192}\u{2193}".chars() {
            let glyph = drawn_sign(sign).unwrap();
            assert!(area(&glyph.contours[0]) > 0.0, "{sign}");
            assert!(glyph.contours[1..].iter().all(|hole| area(hole) < 0.0), "{sign}");
        }
        assert!(drawn_sign('A').is_none());
    }

    #[test]
    #[ignore = "reads the system's fonts"]
    fn the_system_has_the_letters() {
        crate::log_to(|line| println!("{line}"));
        let fonts = Fonts::open();
        assert!(fonts.letters.as_ref().and_then(|font| font.glyph('E')).is_some());
        assert!("ABCSpaceShiftCtrlEscTab0189".chars().all(|c| fonts.glyph(c).is_some()));
    }

    /// One TrueType triangle for 'A', from 0 to 1000 units each way at 1000 units an em.
    fn tiny_font() -> Vec<u8> {
        let be = |words: &[u16]| words.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
        let mut head = vec![0; 54];
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0; 36];
        hhea[34..36].copy_from_slice(&2u16.to_be_bytes());
        let cmap = be(&[0, 1, 3, 1, 0, 12, 4, 32, 0, 4, 0, 0, 0, 65, 0xFFFF, 0, 65, 0xFFFF,
            1u16.wrapping_sub(65), 1, 0, 0]);
        let mut glyf = be(&[1, 0, 0, 1000, 1000, 2, 0]);
        glyf.extend([1, 1, 1]);
        glyf.extend(be(&[0, 500, 500, 0, 1000, 1000u16.wrapping_neg()]));
        glyf.push(0);
        let loca = be(&[0, 0, (glyf.len() / 2) as u16]);
        let tables: [(&[u8; 4], Vec<u8>); 7] = [
            (b"cmap", cmap), (b"glyf", glyf), (b"head", head), (b"hhea", hhea),
            (b"hmtx", be(&[600, 0, 700, 0])), (b"loca", loca), (b"maxp", be(&[0, 1, 2])),
        ];
        let mut font = be(&[1, 0, 7, 0, 0, 0]);
        let mut at = 12 + 16 * tables.len();
        for (tag, body) in &tables {
            font.extend(*tag);
            font.extend(0u32.to_be_bytes());
            font.extend((at as u32).to_be_bytes());
            font.extend((body.len() as u32).to_be_bytes());
            at += body.len();
        }
        for (_, body) in tables {
            font.extend(body);
        }
        font
    }

    #[test]
    fn a_glyph_is_read_from_a_font_file() {
        let font = Font::parse(tiny_font()).unwrap();
        let glyph = font.glyph('A').unwrap();
        assert_eq!(glyph.advance_ems, 0.7);
        assert_eq!(glyph.contours.len(), 1);
        let mut points: Vec<EmPoint> = glyph.contours[0].points().collect();
        points.dedup(); // a line's end comes twice
        assert_eq!(points, [[0.0, 0.0], [0.5, 1.0], [1.0, 0.0], [0.0, 0.0]]);
        assert!(font.glyph('B').is_none());
        for cut in 0..tiny_font().len() {
            if let Some(font) = Font::parse(tiny_font()[..cut].to_vec()) {
                let _ = font.glyph('A'); // no panic
            }
        }
    }
}
