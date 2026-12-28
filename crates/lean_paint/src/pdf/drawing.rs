use super::*;
use crate::images::Images;
use tiny_skia::{Path, PathBuilder, PathSegment};

fn matrix(s: &mut String, t: Affine) -> Option<()> {
    if !t.is_finite() {
        return None;
    }
    writeln!(s, "{} {} {} {} {} {} cm", t.a, t.b, t.c, t.d, t.e, t.f).ok()
}

fn rect(s: &mut String, r: Rect) -> Option<()> {
    if r.is_empty() {
        s.push_str("0 0 0 0 re\n");
        return Some(());
    }
    writeln!(s, "{} {} {} {} re", r.x, r.y, r.width, r.height).ok()
}

pub(super) fn path(s: &mut String, path: &Path, t: Affine) -> Option<()> {
    let map = |p: tiny_skia::Point| t.apply(Point::new(p.x, p.y));
    let mut at = Point::new(0., 0.);
    let mut start = at;
    for segment in path.segments() {
        if s.len() > 64 << 20 {
            return None;
        }
        match segment {
            PathSegment::MoveTo(p) => {
                at = map(p);
                start = at;
                writeln!(s, "{} {} m", at.x, at.y).ok()?;
            }
            PathSegment::LineTo(p) => {
                at = map(p);
                writeln!(s, "{} {} l", at.x, at.y).ok()?;
            }
            PathSegment::QuadTo(c, p) => {
                let (c, p) = (map(c), map(p));
                let third = |a: f32, b: f32| (a + 2. * b) / 3.;
                writeln!(
                    s,
                    "{} {} {} {} {} {} c",
                    third(at.x, c.x),
                    third(at.y, c.y),
                    third(p.x, c.x),
                    third(p.y, c.y),
                    p.x,
                    p.y
                )
                .ok()?;
                at = p;
            }
            PathSegment::CubicTo(a, b, p) => {
                let (a, b) = (map(a), map(b));
                at = map(p);
                writeln!(s, "{} {} {} {} {} {} c", a.x, a.y, b.x, b.y, at.x, at.y).ok()?;
            }
            PathSegment::Close => {
                s.push_str("h\n");
                at = start;
            }
        }
    }
    Some(())
}

fn rounded(s: &mut String, r: Rect, radii: CornerRadii, t: Affine) -> Option<()> {
    if r.is_empty() || (radii.is_zero() && t == Affine::IDENTITY) {
        return rect(s, r);
    }
    let mut p = PathBuilder::new();
    crate::scan::add_box(&mut p, &r, &radii.fit(&r));
    path(s, &p.finish()?, t)
}

fn rgb(c: Color) -> String {
    format!(
        "{} {} {}",
        c.r as f32 / 255.,
        c.g as f32 / 255.,
        c.b as f32 / 255.
    )
}

impl Pdf {
    fn opacity(&mut self, s: &mut String, a: u8) -> Option<()> {
        if a != 255 {
            self.alpha[a as usize] = true;
            writeln!(s, "/A{a} gs").ok()?;
        }
        Some(())
    }
    pub(super) fn color(&mut self, s: &mut String, c: Color) -> Option<()> {
        self.opacity(s, c.a)?;
        writeln!(s, "{} rg", rgb(c)).ok()
    }
    pub(super) fn fill(&mut self, s: &mut String, r: Rect, c: Color) -> Option<()> {
        s.push_str("q\n");
        self.color(s, c)?;
        rect(s, r)?;
        s.push_str("f Q\n");
        Some(())
    }

    fn border(&mut self, s: &mut String, b: Border) -> Option<bool> {
        let r = b.rect;
        let [top, right, bottom, left] = b.sides.map(|v| v.width.max(0.));
        if b.sides
            .iter()
            .any(|side| side.width > 0. && side.style != LineStyle::Solid)
        {
            return Some(false);
        }
        let inner = Rect::new(
            r.x + left,
            r.y + top,
            r.width - left - right,
            r.height - top - bottom,
        );
        let radii = b.radii.fit(&r);
        let inside = radii.map(|i, (x, y)| {
            (
                (x - if i == 0 || i == 3 { left } else { right }).max(0.),
                (y - if i < 2 { top } else { bottom }).max(0.),
            )
        });
        rounded(s, r, radii, Affine::IDENTITY)?;
        if !inner.is_empty() {
            rounded(s, inner, inside, Affine::IDENTITY)?;
        }
        s.push_str("W* n\n");
        let corners = |r: Rect| {
            [
                (r.x, r.y),
                (r.right(), r.y),
                (r.right(), r.bottom()),
                (r.x, r.bottom()),
            ]
        };
        let (outer, inner) = (corners(r), corners(inner));
        for (i, v) in b.sides.iter().enumerate() {
            if v.width <= 0. {
                continue;
            }
            let j = (i + 1) % 4;
            let mut p = PathBuilder::new();
            crate::scan::add_polygon(&mut p, &[outer[i], outer[j], inner[j], inner[i]]);
            s.push_str("q\n");
            self.color(s, v.color)?;
            if let Some(p) = p.finish() {
                path(s, &p, Affine::IDENTITY)?;
            }
            s.push_str("f Q\n");
        }
        Some(true)
    }

    fn gradient(
        &mut self,
        s: &mut String,
        area: Rect,
        kind: GradientKind,
        stops: &[GradientStop],
    ) -> Option<bool> {
        let Some(first) = stops.first() else {
            return Some(false);
        };
        if !(2..=256).contains(&stops.len())
            || first.offset != 0.
            || stops.last()?.offset != 1.
            || stops
                .iter()
                .any(|v| v.color.a != first.color.a || !v.offset.is_finite())
            || stops.windows(2).any(|p| p[0].offset >= p[1].offset)
        {
            return Some(false);
        }
        let (ty, coords, t) = match kind {
            GradientKind::Linear { start, end } if start != end => (
                2,
                format!("{} {} {} {}", start.x, start.y, end.x, end.y),
                Affine::IDENTITY,
            ),
            GradientKind::Radial {
                center,
                radii: (x, y),
            } if x > 0. && y > 0. => (
                3,
                "0 0 0 0 0 1".into(),
                Affine::new(x, 0., 0., y, center.x, center.y),
            ),
            _ => return Some(false),
        };
        let (mut functions, mut bounds, mut encode) = (String::new(), String::new(), String::new());
        for (i, p) in stops.windows(2).enumerate() {
            if i > 0 {
                write!(bounds, "{} ", p[0].offset).ok()?;
            }
            write!(
                functions,
                "<< /FunctionType 2 /Domain [0 1] /N 1 /C0 [{}] /C1 [{}] >> ",
                rgb(p[0].color),
                rgb(p[1].color)
            )
            .ok()?;
            encode.push_str("0 1 ");
        }
        if coords.contains("NaN") || coords.contains("inf") {
            return None;
        }
        let id=self.file.object(&format!("/ShadingType {ty} /ColorSpace /DeviceRGB /Coords [{coords}] /Extend [true true] /Function << /FunctionType 3 /Domain [0 1] /Functions [{functions}] /Bounds [{bounds}] /Encode [{encode}] >>"),None)?;
        write!(self.shadings, "/S{id} {id} 0 R ").ok()?;
        rect(s, area)?;
        s.push_str("W n\n");
        self.opacity(s, first.color.a)?;
        matrix(s, t)?;
        writeln!(s, "/S{id} sh").ok()?;
        Some(true)
    }

    fn picture(
        &mut self,
        w: u32,
        h: u32,
        space: &str,
        filter: &str,
        data: &[u8],
        mask: &str,
    ) -> Option<usize> {
        self.file.object(&format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /{space} /BitsPerComponent 8 /Filter /{filter} {mask}"),Some(data))
    }

    fn rgba(&mut self, w: u32, h: u32, data: &[u8]) -> Option<usize> {
        let pixels = w as usize * h as usize;
        if pixels > 16_777_216 || data.len() != pixels * 4 {
            return None;
        }
        let mut rgb = Vec::with_capacity(pixels * 3);
        let mut alpha = Vec::with_capacity(pixels);
        for p in data.chunks_exact(4) {
            let a = u32::from(p[3]);
            alpha.push(p[3]);
            for &v in &p[..3] {
                rgb.push(((u32::from(v) * 255 + a / 2) / a.max(1)).min(255) as u8);
            }
        }
        let compress = |bytes: &[u8]| {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(bytes).ok()?;
            z.finish().ok()
        };
        let mut mask = String::new();
        if alpha.iter().any(|a| *a != 255) {
            let m = self.picture(w, h, "DeviceGray", "FlateDecode", &compress(&alpha)?, "")?;
            mask = format!("/SMask {m} 0 R");
        }
        self.picture(w, h, "DeviceRGB", "FlateDecode", &compress(&rgb)?, &mask)
    }

    fn tiled(&mut self, s: &mut String, images: &ImageStore, d: TiledImage) -> Option<bool> {
        let t = d.tiling;
        if t.tile.is_empty() || d.area.is_empty() {
            return Some(true);
        }
        let axis = |lo: f32, hi: f32, origin: f32, len: f32, space: f32, repeat: bool| {
            let step = len + space.max(0.);
            let first = if repeat {
                origin + ((lo - origin) / step).floor() * step
            } else {
                origin
            };
            let count = if repeat {
                ((hi - first) / step).ceil() as usize
            } else {
                1
            };
            (first, step, count)
        };
        let (x, dx, n) = axis(
            d.area.x,
            d.area.right(),
            t.tile.x,
            t.tile.width,
            t.spacing.x,
            t.repeat_x,
        );
        let (y, dy, m) = axis(
            d.area.y,
            d.area.bottom(),
            t.tile.y,
            t.tile.height,
            t.spacing.y,
            t.repeat_y,
        );
        if n == 0 || m == 0 || n.saturating_mul(m) > 4096 {
            return Some(false);
        }
        // A partial tile must not expose the rest of the source.
        if d.src.is_some()
            || x < d.area.x
            || y < d.area.y
            || x + (n - 1) as f32 * dx + t.tile.width > d.area.right()
            || y + (m - 1) as f32 * dy + t.tile.height > d.area.bottom()
        {
            return Some(false);
        }
        rect(s, d.area)?;
        s.push_str("W n\n");
        for j in 0..m {
            for i in 0..n {
                let dest = Rect::new(
                    x + i as f32 * dx,
                    y + j as f32 * dy,
                    t.tile.width,
                    t.tile.height,
                );
                s.push_str("q\n");
                if !self.image(
                    s,
                    images,
                    ImageDraw {
                        image: d.image,
                        dest,
                        src: d.src,
                        sampling: d.sampling,
                    },
                )? {
                    return Some(false);
                }
                s.push_str("Q\n");
            }
        }
        Some(true)
    }

    fn image(&mut self, s: &mut String, images: &ImageStore, d: ImageDraw) -> Option<bool> {
        let Some(entry) = images.share(d.image) else {
            return Some(false);
        };
        let (w, h) = (entry.width, entry.height);
        let id = if let Some(&id) = self.images.get(&entry.serial()) {
            id
        } else {
            // Encoded files can contain EXIF, comments and thumbnails.
            let id = {
                if entry.vector.is_some() || u64::from(w) * u64::from(h) > 16_777_216 {
                    return Some(false);
                }
                let Some(p) = images.pixels(d.image, (w as f32, h as f32).into()) else {
                    return Some(false);
                };
                if p.cut.is_some() {
                    return Some(false);
                }
                self.rgba(p.width, p.height, &p.data)?
            };
            self.images.insert(entry.serial(), id);
            write!(self.pictures, "/I{id} {id} 0 R ").ok()?;
            id
        };
        place(s, id, d.dest)?;
        Some(true)
    }
}

fn place(s: &mut String, id: usize, r: Rect) -> Option<()> {
    matrix(s, Affine::new(r.width, 0., 0., -r.height, r.x, r.bottom()))?;
    writeln!(s, "/I{id} Do").ok()
}

impl Pdf {
    pub(super) fn draw(
        &mut self,
        s: &mut String,
        list: &DisplayList,
        fonts: &FontContext,
        images: &ImageStore,
        scale: f32,
        page: Rect,
    ) -> Option<()> {
        use Command::*;
        let sheet = page.round_out();
        let base = Affine::scale(scale, scale);
        let mut t = Affine::IDENTITY;
        let mut stack = Vec::new();
        let mut forms = Vec::new();
        let mut commands = list.packed();
        let mut clips = Vec::new();
        let mut masked = 0usize;
        let mut cost = None;
        loop {
            let start = commands.place();
            let Some(cmd) = commands.next() else { break };
            if s.len() > self.file.limit
                || stack.len() > 1024
                || clips.len() > 128
                || forms.len() > 32
            {
                return None;
            }
            let ts = base.concat(&t);
            match cmd {
                PushTransform(_) | PopTransform => {
                    list.follow(&cmd, &mut t, &mut stack);
                    continue;
                }
                PushClipRect(r) => {
                    s.push_str("q\n");
                    rounded(s, r, CornerRadii::ZERO, t)?;
                    s.push_str("W n\n");
                    clips.push((cmd, ts));
                    continue;
                }
                PushClipRoundedRect(n) => {
                    let r = list.rounded_at(n)?;
                    s.push_str("q\n");
                    rounded(s, r.rect, r.radii, t)?;
                    s.push_str("W n\n");
                    clips.push((cmd, ts));
                    continue;
                }
                PushClipPath(n) => {
                    s.push_str("q\n");
                    let parts = &list.clip_paths().get(n as usize)?.parts;
                    let [part] = parts.as_slice() else {
                        // Each part has its own winding rule. Let the raster
                        // clip mask union their coverage before compositing.
                        masked += 1;
                        clips.push((cmd, ts));
                        continue;
                    };
                    let mut b = PathBuilder::new();
                    crate::canvas2d::add_path(&mut b, &part.path);
                    if let Some(line) = b.finish() {
                        path(s, &line, t.concat(&part.transform))?;
                    }
                    s.push_str(if part.even_odd { "W* n\n" } else { "W n\n" });
                    clips.push((cmd, ts));
                    continue;
                }
                PopClip => {
                    if let (PushClipPath(n), _) = clips.pop()? {
                        if list.clip_paths().get(n as usize)?.parts.len() != 1 {
                            masked = masked.checked_sub(1)?;
                        }
                    }
                    s.push_str("Q\n");
                    continue;
                }
                PushOpacity(_) | PushBlend(BlendMode::Normal) if !list.has_backdrops() => {
                    let a = if let PushOpacity(v) = cmd {
                        (v.clamp(0., 1.) * 255.).round() as u8
                    } else {
                        255
                    };
                    forms.push((s.len(), a));
                    continue;
                }
                PopLayer => {
                    let (at, a) = forms.pop()?;
                    let body = s.split_off(at);
                    if body.contains("NaN") || body.contains("inf") {
                        return None;
                    }
                    let id=self.file.object(&format!("/Type /XObject /Subtype /Form /BBox [0 0 {} {}] /Group << /S /Transparency /I true /CS /DeviceRGB >>",sheet.r as f32/scale,sheet.b as f32/scale),Some(body.as_bytes()))?;
                    write!(self.pictures, "/I{id} {id} 0 R ").ok()?;
                    s.push_str("q\n");
                    self.opacity(s, a)?;
                    writeln!(s, "/I{id} Do Q").ok()?;
                    continue;
                }
                _ => {}
            }
            let at = s.len();
            s.push_str("q\n");
            if t != Affine::IDENTITY {
                matrix(s, t)?;
            }
            let mut backdrop = matches!(cmd, Backdrop(_) | PushBlend(_));
            let mut area = list
                .bounds(&cmd)
                .map(|r| ts.map_rect(&r).round_out())
                .unwrap_or(IRect::EMPTY);
            let visible = |r: Rect| {
                let inside = |outer: Rect, inner: Rect| {
                    inner.x >= outer.x
                        && inner.y >= outer.y
                        && inner.right() <= outer.right()
                        && inner.bottom() <= outer.bottom()
                };
                let dest = ts.map_rect(&r);
                inside(page, dest)
                    && clips.iter().all(|(clip, transform)| match clip {
                        PushClipRect(c) if transform.is_scale_translate() => {
                            inside(transform.map_rect(c), dest)
                        }
                        _ => false,
                    })
            };
            let vector = match cmd {
                PushFilter(_) | PushMask(_) | PushOpacity(_) | PushBlend(_) => {
                    let (end, bounds, _) = list.group_bounds(ts, commands.place());
                    commands = list.packed_at(end);
                    area = bounds;
                    if let PushFilter(n) = cmd {
                        area = area.inflate(crate::raster::filters_reach(list.filters(n), &ts));
                    }
                    backdrop |= list.has_backdrops();
                    false
                }
                _ if masked != 0 => false,
                FillRect(r, c) => {
                    self.fill(s, r, c)?;
                    true
                }
                FillRoundedRect(n, c) => {
                    let r = list.rounded_at(n)?;
                    self.color(s, c)?;
                    rounded(s, r.rect, r.radii, Affine::IDENTITY)?;
                    s.push_str("f\n");
                    true
                }
                Border(n) => self.border(s, list.border_at(n)?)?,
                TextRun(n) => {
                    let det = ts.a * ts.d - ts.b * ts.c;
                    det.is_finite() && det != 0. && self.text(s, list, n, fonts, visible)?
                }
                Image(n) => {
                    let d = *list.images().get(n as usize)?;
                    d.src.is_none() && visible(d.dest) && self.image(s, images, d)?
                }
                TiledImage(n) => {
                    let d = *list.tiled_images().get(n as usize)?;
                    visible(d.area) && self.tiled(s, images, d)?
                }
                LinearGradient(n) => {
                    let g = list.gradients().get(n as usize)?;
                    self.gradient(
                        s,
                        g.rect,
                        GradientKind::Linear {
                            start: g.start,
                            end: g.end,
                        },
                        list.stops(g),
                    )?
                }
                Gradient(n) => {
                    let g = list.any_gradients().get(n as usize)?;
                    !g.repeating
                        && g.tile.is_none()
                        && self.gradient(s, g.area, g.kind, list.gradient_stops(g))?
                }
                _ => false,
            };
            if vector {
                s.push_str("Q\n");
                continue;
            }
            s.truncate(at);
            // Backdrop-dependent operations need the prefix as it stood at
            // this command. Other patches are transparent isolated layers.
            let mut r = area.intersect(&sheet);
            for (clip, transform) in &clips {
                if let PushClipRect(rect) = clip {
                    r = r.intersect(&transform.map_rect(rect).round_out());
                }
            }
            if r.is_empty() {
                continue;
            }
            self.pixels = self
                .pixels
                .checked_sub(r.width() as usize * r.height() as usize)?;
            self.work = self
                .work
                .checked_sub(*cost.get_or_insert_with(|| list.memory_usage().max(4096)))?;
            let (from, transform, bg) = if backdrop {
                (0, base, Color::WHITE)
            } else {
                (start, ts, Color::TRANSPARENT)
            };
            let p = crate::raster::patch(
                list,
                images,
                fonts,
                r,
                transform,
                from..commands.place(),
                bg,
                if backdrop { &[] } else { &clips },
            )?;
            let id = self.rgba(p.width(), p.height(), p.data())?;
            write!(self.pictures, "/I{id} {id} 0 R ").ok()?;
            s.push_str("q\n");
            matrix(s, Affine::scale(1. / scale, 1. / scale))?;
            place(s, id, r.to_rect())?;
            s.push_str("Q\n");
        }
        (forms.is_empty() && clips.is_empty() && stack.is_empty()).then_some(())
    }
}
