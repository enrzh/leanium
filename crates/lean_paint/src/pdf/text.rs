//! Type 3 CharProcs are the actual subset. Outlines come from the same
//! instance (including variations and synthesis) as the screen rasterizer.
use super::*;
use crate::fonts::SharedFont;

#[derive(Clone, Debug)]
struct Letter {
    text: String,
    advance: f32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Sources {
    pending: Vec<Letter>,
    owner: u32,
    owners: HashMap<u32, u32>,
    runs: HashMap<u32, (Vec<Letter>, bool)>,
    rtl: bool,
    count: usize,
}

impl Sources {
    pub(crate) fn finish_run(&mut self, at: u32) {
        if !self.pending.is_empty() {
            if self.owner != 0 {
                self.owners.insert(at, self.owner);
            }
            self.runs
                .insert(at, (std::mem::take(&mut self.pending), self.rtl));
        }
    }
}

impl DisplayList {
    /// DOM node of the foreground glyphs being recorded, zero for none.
    #[inline]
    pub fn print_owner(&mut self, node: u32) {
        if let Some(p) = &mut self.print {
            p.owner = node;
        }
    }

    /// Retain the source of shaped glyphs while recording a PDF sheet.
    pub fn keep_clusters(&mut self) {
        self.print = Some(Box::default());
    }

    /// Layout advances the pen over spaces without emitting a glyph. Keep
    /// that text with the preceding cluster for copy and phrase search.
    #[inline]
    pub fn word_space(&mut self) {
        if let Some(last) = self.print.as_mut().and_then(|p| p.pending.last_mut()) {
            if last.text.len() < 256 {
                last.text.push(' ');
            }
        }
    }

    /// Associate the next positioned glyphs with their shaping input.
    #[inline]
    pub fn clusters(&mut self, r: &ShapedRun, text: &str) {
        let Some(p) = &mut self.print else { return };
        p.count = p.count.saturating_add(r.glyphs.len());
        if p.count > 500_000 {
            return;
        }
        p.rtl = r.is_rtl();
        let mut stops = r.cluster_boundaries();
        stops.push(r.text_range.end);
        let mut last = None;
        for g in &r.glyphs {
            let at = g.cluster as usize;
            let source = if last == Some(at) {
                ""
            } else {
                let end = stops
                    .get(stops.partition_point(|&b| b <= at))
                    .copied()
                    .unwrap_or(at);
                text.get(at..end).filter(|s| s.len() <= 256).unwrap_or("")
            };
            last = Some(at);
            p.pending.push(Letter {
                text: source.to_owned(),
                advance: g.x_advance,
            });
        }
    }
}

struct Char {
    id: usize,
    width: i32,
    mapping: String,
    bounds: [f32; 4],
}
#[derive(Default)]
pub(super) struct Subsets {
    codes: HashMap<(u32, u16, String, i32), (usize, usize)>,
    sets: Vec<Vec<Char>>,
    current: HashMap<u32, usize>,
}

impl Subsets {
    fn code(
        &mut self,
        file: &mut File,
        face: &SharedFont,
        g: u16,
        l: &Letter,
        size: f32,
    ) -> Option<(usize, usize)> {
        let width = (1000. * l.advance / size).round().clamp(-10000., 10000.) as i32;
        let key = (face.face, g, l.text.clone(), width);
        if let Some(&v) = self.codes.get(&key) {
            return Some(v);
        }
        if self.codes.len() >= 65536 {
            return None;
        }
        let n = match self.current.get(&face.face).copied() {
            Some(n) if self.sets.get(n)?.len() < 255 => n,
            _ => {
                let n = self.sets.len();
                self.current.insert(face.face, n);
                self.sets.push(vec![]);
                n
            }
        };
        let mut proc = String::new();
        let mut bounds = [0.; 4];
        if let Some(path) = face.glyph_path(g, 1000.) {
            let b = path.bounds();
            bounds = [
                b.left().floor(),
                (-b.bottom()).floor(),
                b.right().ceil(),
                (-b.top()).ceil(),
            ];
            let [x, y, right, top] = bounds;
            writeln!(proc, "{width} 0 {x} {y} {right} {top} d1").ok()?;
            drawing::path(&mut proc, &path, Affine::scale(1., -1.))?;
            proc.push_str("f\n");
        } else {
            writeln!(proc, "{width} 0 0 0 0 0 d1").ok()?;
        }
        if proc.contains("NaN") || proc.contains("inf") {
            return None;
        }
        let id = file.object("", Some(proc.as_bytes()))?;
        let set = self.sets.get_mut(n)?;
        set.push(Char {
            id,
            width,
            mapping: unicode(&l.text),
            bounds,
        });
        let v = (n, set.len());
        self.codes.insert(key, v);
        Some(v)
    }

    pub(super) fn finish(self, file: &mut File) -> Option<String> {
        let mut names = String::new();
        for (n, set) in self.sets.into_iter().enumerate() {
            let mut cmap=String::from("/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Leanium-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n");
            let (mut widths, mut procs, mut encoding) =
                (String::new(), String::new(), String::new());
            let mut mappings = Vec::new();
            let mut bounds = [0f32; 4];
            for (i, c) in set.iter().enumerate() {
                for (i, v) in bounds.iter_mut().enumerate() {
                    *v = if i < 2 {
                        (*v).min(c.bounds[i])
                    } else {
                        (*v).max(c.bounds[i])
                    };
                }
                let k = i + 1;
                write!(widths, "{} ", c.width).ok()?;
                write!(procs, "/g{k} {} 0 R ", c.id).ok()?;
                write!(encoding, "/g{k} ").ok()?;
                if !c.mapping.is_empty() {
                    mappings.push(format!("<{k:02X}> <{}>\n", c.mapping));
                }
            }
            for part in mappings.chunks(100) {
                writeln!(cmap, "{} beginbfchar", part.len()).ok()?;
                for m in part {
                    cmap.push_str(m)
                }
                cmap.push_str("endbfchar\n");
            }
            cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend end\n");
            let map = file.object("", Some(cmap.as_bytes()))?;
            let [x, y, right, top] = bounds;
            let font=file.object(&format!("/Type /Font /Subtype /Type3 /Name /F{n} /FontBBox [{x} {y} {right} {top}] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << {procs} >> /Encoding << /Type /Encoding /Differences [1 {encoding}] >> /FirstChar 1 /LastChar {} /Widths [{widths}] /Resources << >> /ToUnicode {map} 0 R",set.len()),None)?;
            write!(names, "/F{n} {font} 0 R ").ok()?;
        }
        Some(names)
    }
}

impl Pdf {
    pub(super) fn text(
        &mut self,
        s: &mut String,
        list: &DisplayList,
        at: u32,
        fonts: &FontContext,
        visible: impl Fn(Rect) -> bool,
    ) -> Option<bool> {
        let (r, glyphs) = list.text_at(at)?;
        if list
            .decoration(&r)
            .is_some_and(|d| d.style != LineStyle::Solid)
        {
            return Some(false);
        }
        if r.stroke > 0. || !(r.size > 0. && r.size.is_finite()) {
            return Some(false);
        }
        if r.color.a != 0 && glyphs.size_hint().0 > 0 {
            let Some((letters, rtl)) = list.print.as_ref().and_then(|p| p.runs.get(&at)) else {
                return Some(false);
            };
            let Some(face) = fonts.share(r.font) else {
                return Some(false);
            };
            if glyphs.size_hint().0 != letters.len() {
                return Some(false);
            }
            // Check the whole run before recording ActualText or adding any
            // subset mappings. Use the same outlines and units as Subsets::code.
            let scale = r.size / 1000.;
            for (g, letter) in glyphs.clone().zip(letters) {
                if face.has_bitmap(g.id) {
                    return Some(false);
                }
                let x = r.origin.x + g.x;
                let y = r.origin.y + g.y;
                let bounds = if let Some(path) = face.glyph_path(g.id, 1000.) {
                    let b = path.bounds();
                    Rect::from_edges(
                        x + b.left() * scale,
                        y + b.top() * scale,
                        x + b.right() * scale,
                        y + b.bottom() * scale,
                    )
                } else if letter.text == " " {
                    Rect::from_edges(x + letter.advance.min(0.), y, x + letter.advance.max(0.), y)
                } else {
                    return Some(false);
                };
                if !visible(bounds) {
                    return Some(false);
                }
            }
            s.push_str("q\n");
            self.color(s, r.color)?;
            let actual = *rtl || letters.iter().any(|l| l.text.is_empty());
            if actual {
                s.push_str("/Span << /ActualText <FEFF");
                for i in 0..letters.len() {
                    let l = letters.get(if *rtl { letters.len() - 1 - i } else { i })?;
                    s.push_str(&unicode(&l.text));
                }
                s.push_str("> >> BDC\n");
            }
            s.push_str("BT\n");
            let mut font = None;
            for (g, l) in glyphs.clone().zip(letters) {
                let (n, k) = self.fonts.code(&mut self.file, &face, g.id, l, r.size)?;
                if font != Some(n) {
                    writeln!(s, "/F{n} {} Tf", r.size).ok()?;
                    font = Some(n);
                }
                writeln!(
                    s,
                    "1 0 0 -1 {} {} Tm <{k:02X}> Tj",
                    r.origin.x + g.x,
                    r.origin.y + g.y
                )
                .ok()?;
                if s.len() > self.file.limit {
                    return None;
                }
            }
            s.push_str("ET\n");
            if actual {
                s.push_str("EMC\n");
            }
            s.push_str("Q\n");
        }
        if let Some(d) = list.decoration(&r) {
            let m = fonts.metrics(r.font, r.size);
            for (line, y, t) in [
                (
                    DecorationLines::UNDERLINE,
                    m.underline_offset,
                    m.underline_thickness,
                ),
                (DecorationLines::OVERLINE, -m.ascent, m.underline_thickness),
                (
                    DecorationLines::LINE_THROUGH,
                    m.strikeout_offset,
                    m.strikeout_thickness,
                ),
            ] {
                if d.lines.contains(line) {
                    let t = d.thickness.unwrap_or(t).max(0.5);
                    let top = d
                        .offset
                        .filter(|_| line == DecorationLines::UNDERLINE)
                        .unwrap_or(y - t / 2.);
                    let mut gaps = Vec::new();
                    if d.skip_ink && line != DecorationLines::LINE_THROUGH {
                        let face = fonts.share(r.font)?;
                        let room = t.min(13.);
                        for g in glyphs.clone() {
                            if let Some((l, right)) =
                                face.glyph_path(g.id, r.size).and_then(|path| {
                                    crate::raster::lines::path_ink(&path, top - g.y, top + t - g.y)
                                })
                            {
                                gaps.push((g.x + l - room, g.x + right + room));
                            }
                        }
                        gaps.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                    }
                    let mut from = 0f32;
                    for (left, right) in gaps.into_iter().chain([(r.width, r.width)]) {
                        let end = left.min(r.width);
                        if end > from {
                            self.fill(
                                s,
                                Rect::new(r.origin.x + from, r.origin.y + top, end - from, t),
                                d.color,
                            )?;
                        }
                        from = from.max(right);
                    }
                }
            }
        }
        Some(true)
    }
}

fn intersection(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Rect::new(
        x,
        y,
        (a.right().min(b.right()) - x).max(0.),
        (a.bottom().min(b.bottom()) - y).max(0.),
    )
}

impl DisplayList {
    /// Link targets from painted foreground runs. Omit uncertain hits (complex
    /// clips, effects, later overlapping paint) and bound overlap checks.
    pub fn print_links(
        &self,
        fonts: &FontContext,
        page: Rect,
        mut anchor: impl FnMut(u32) -> Option<u32>,
    ) -> Vec<(Rect, u32)> {
        use Command::*;
        let Some(sources) = &self.print else {
            return Vec::new();
        };
        let mut links: Vec<(Rect, u32)> = Vec::new();
        let mut transform = Affine::IDENTITY;
        let mut stack = Vec::new();
        let mut clips = Vec::new();
        let mut clip = page;
        let mut layers = 0usize;
        let mut work = 2_000_000usize;
        for cmd in self.packed() {
            match cmd {
                PushTransform(_) | PopTransform => self.follow(&cmd, &mut transform, &mut stack),
                PushClipRect(r) if transform.is_scale_translate() => {
                    clips.push((clip, false));
                    clip = intersection(clip, transform.map_rect(&r));
                }
                PushClipRect(_) | PushClipPath(_) | PushClipRoundedRect(_) => {
                    clips.push((clip, true));
                    layers += 1;
                }
                PopClip => {
                    let (old, complex) = clips.pop().unwrap_or((page, false));
                    clip = old;
                    if complex {
                        layers = layers.saturating_sub(1);
                    }
                }
                PushOpacity(_) | PushBlend(_) | PushFilter(_) | PushMask(_) => layers += 1,
                PopLayer => layers = layers.saturating_sub(1),
                _ => {
                    let mut owner = None;
                    let r = if let TextRun(n) = cmd {
                        let Some((run, glyphs)) = self.text_at(n) else {
                            continue;
                        };
                        if run.color.a == 0 || glyphs.size_hint().0 == 0 {
                            continue;
                        }
                        if layers == 0 && transform.is_scale_translate() {
                            owner = sources.owners.get(&n).and_then(|&node| anchor(node));
                        }
                        // A clip may expose only the leading or spaces of a run.
                        // Accumulate the surviving ink, never the entire advance.
                        if let Some(face) = owner.and_then(|_| fonts.share(run.font)) {
                            let mut ink: Option<Rect> = None;
                            for g in glyphs {
                                let Some(path) = face.glyph_path(g.id, run.size) else {
                                    continue;
                                };
                                let b = path.bounds();
                                let bounds = Rect::new(
                                    run.origin.x + g.x + b.left(),
                                    run.origin.y + g.y + b.top(),
                                    b.width(),
                                    b.height(),
                                );
                                let part = intersection(clip, transform.map_rect(&bounds));
                                if !part.is_empty() {
                                    ink = Some(ink.map_or(part, |old| {
                                        Rect::from_edges(
                                            old.x.min(part.x),
                                            old.y.min(part.y),
                                            old.right().max(part.right()),
                                            old.bottom().max(part.bottom()),
                                        )
                                    }));
                                }
                            }
                            let Some(ink) = ink else { continue };
                            ink
                        } else {
                            owner = None;
                            let m = fonts.metrics(run.font, run.size);
                            intersection(
                                clip,
                                transform.map_rect(&Rect::new(
                                    run.origin.x,
                                    run.origin.y - m.ascent,
                                    run.width,
                                    m.ascent + m.descent,
                                )),
                            )
                        }
                    } else {
                        let Some(r) = self.bounds(&cmd) else { continue };
                        intersection(clip, transform.map_rect(&r))
                    };
                    if r.is_empty() {
                        continue;
                    }
                    let Some(left) = work.checked_sub(links.len()) else {
                        return Vec::new();
                    };
                    work = left;
                    links
                        .retain(|(old, id)| Some(*id) == owner || intersection(*old, r).is_empty());
                    if let Some(id) = owner {
                        links.push((r, id));
                    }
                }
            }
        }
        links
    }
}
