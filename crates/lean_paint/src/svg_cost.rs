//! Whether `resvg` gets through a drawing: no path reaches so far from the
//! pixmap that `tiny-skia` loses its place and panics, and what is to be
//! painted does not take all the memory or time there is.
//!
//! [`svg_work`](crate::svg_work) counts the elements of a document. This is
//! about their size: a pattern is drawn anew for each shape that uses it, a
//! group with a clip, a mask or some opacity gets a pixmap of its own, and a
//! filter one or two for each step, which can be 25 times as large as the
//! image. All of that depends on the scale.

use tiny_skia::{Rect, Transform};
use usvg::filter::Filter;
use usvg::filtra_types::{Input, Primitive};
use usvg::{Group, ImageKind, Node, Paint, Tree};

/// Pieces that the line of a path may be cut into, and how many if they are
/// wider than long, so that they overlap.
const MAX_DASHES: (f32, f32) = (1e5, 1e4);
/// Pixels of one tile of a pattern; `resvg` always draws all of them.
const MAX_PATTERN: f32 = (32 << 20) as f32;
/// Pixels from the first one to the end of a path. From 2e6 on, `tiny-skia`
/// panics at some paths.
const MAX_REACH: f32 = 5e5;
/// Pixels to paint for one picture, each as often as it is painted, and more
/// where that is slow. That is several seconds, or 16,000 layers of a whole
/// piece.
const MAX_PIXELS: f64 = (1u64 << 34) as f64;
/// Bytes of pixmaps that are needed at the same time.
const MAX_HELD: f64 = (1u64 << 30) as f64;

/// Whether a drawing is fit to be painted on a pixmap of some size.
pub(crate) fn is_modest(tree: &Tree, ts: Transform, size: (u32, u32)) -> bool {
    cost(tree, ts, size).is_some()
}

/// The pixels to paint, or `None` if it should not be painted.
fn cost(tree: &Tree, ts: Transform, (w, h): (u32, u32)) -> Option<f64> {
    let (w, h) = (w as f32, h as f32);
    let place = Place {
        seen: Rect::from_ltrb(0.0, 0.0, w, h)?,
        // What `resvg` allows for filters.
        wide: Rect::from_ltrb(-2.0 * w, -2.0 * h, 3.0 * w, 3.0 * h)?,
        held: 0.0,
    };
    let mut sum = Sum(0.0);
    sum.group(tree.root(), ts, &place)?;
    Some(sum.0)
}

/// Where something is drawn.
#[derive(Clone, Copy)]
struct Place {
    seen: Rect,
    /// The largest area of a layer with a filter.
    wide: Rect,
    /// Bytes of the pixmaps around.
    held: f64,
}

impl Place {
    /// The place with another pixmap for some pixels.
    fn with(&self, pixels: f64) -> Option<Self> {
        let held = self.held + pixels * 4.0;
        (held <= MAX_HELD).then_some(Self { held, ..*self })
    }
}

/// Pixels that are in both, and some around the edges.
fn overlap(a: Rect, b: Rect) -> f64 {
    let side = |a0: f32, a1: f32, b0: f32, b1: f32| {
        (f64::from(a1.min(b1)) - f64::from(a0.max(b0))).max(-4.0) + 4.0
    };
    side(a.left(), a.right(), b.left(), b.right()) * side(a.top(), a.bottom(), b.top(), b.bottom())
}

struct Sum(f64);

impl Sum {
    fn add(&mut self, pixels: f64) -> Option<()> {
        self.0 += pixels;
        (self.0 <= MAX_PIXELS).then_some(())
    }

    /// Adds what is in a group, without what is done with all of it.
    fn group(&mut self, group: &Group, ts: Transform, place: &Place) -> Option<()> {
        for node in group.children() {
            self.add(64.0)?;
            let own = ts.pre_concat(node.abs_transform());
            match node {
                Node::Path(path) => self.path(path, own, place)?,
                Node::Text(text) => self.group(text.flattened(), ts, place)?,
                Node::Group(group) => self.layer(group, ts, own, place)?,
                Node::Image(image) => match image.kind() {
                    ImageKind::SVG(tree) => {
                        // Always as large as what it is drawn on.
                        let all = overlap(place.seen, place.seen);
                        self.add(2.0 * all)?;
                        self.group(tree.root(), own, &place.with(all)?)?;
                    }
                    _ => {
                        // It is decoded each time.
                        let size = image.size();
                        self.add(8.0 * f64::from(size.width()) * f64::from(size.height()))?;
                        let area = size.to_rect(0.0, 0.0).and_then(|r| r.transform(own));
                        self.add(area.map_or(0.0, |r| 8.0 * overlap(r, place.seen)))?;
                    }
                },
            }
        }
        Some(())
    }

    fn path(&mut self, path: &usvg::Path, own: Transform, place: &Place) -> Option<()> {
        // As far as the corners of its line may go.
        let line = path
            .stroke()
            .map_or(0.0, |s| s.width().get() * s.miterlimit().get());
        let bounds = path.data().bounds().outset(line, line);
        let area = bounds.and_then(|r| r.transform(own))?;
        let most = area.left().abs().max(area.right().abs());
        if most.max(area.top().abs()).max(area.bottom().abs()) > MAX_REACH {
            return None;
        }
        self.add(16.0 * path.data().points().len() as f64)?;
        if let Some(stroke) = path.stroke() {
            self.add(64.0 * f64::from(dashes(path.data(), stroke)?))?;
        }
        let pixels = overlap(area, place.seen);
        let paints = [
            path.fill().map(|f| f.paint()),
            path.stroke().map(|s| s.paint()),
        ];
        for paint in paints.into_iter().flatten() {
            let (each, stops) = match paint {
                Paint::Color(_) => (1.0, 0),
                Paint::LinearGradient(g) => (4.0, g.stops().len()),
                Paint::RadialGradient(g) => (8.0, g.stops().len()),
                Paint::Pattern(p) => {
                    self.pattern(p, own, place)?;
                    (16.0, 0)
                }
            };
            // Between two stops there may be hundreds of others.
            self.add(each * pixels + 256.0 * stops as f64)?;
        }
        Some(())
    }

    /// The tile, which is drawn on a pixmap of its own, whether it is seen or
    /// not.
    fn pattern(&mut self, pattern: &usvg::Pattern, own: Transform, place: &Place) -> Option<()> {
        let (x, y) = own.pre_concat(pattern.transform()).get_scale();
        let (w, h) = (pattern.rect().width() * x, pattern.rect().height() * y);
        // Not a number is too large as well.
        let fits = w * h <= MAX_PATTERN;
        if !fits {
            return None;
        }
        let tile = Rect::from_ltrb(0.0, 0.0, w.max(1.0), h.max(1.0))?;
        let pixels = overlap(tile, tile);
        self.add(2.0 * pixels)?;
        let place = Place {
            seen: tile,
            ..place.with(pixels)?
        };
        self.group(pattern.root(), Transform::from_scale(x, y), &place)
    }

    /// A group with all that is done with it.
    fn layer(&mut self, group: &Group, ts: Transform, own: Transform, place: &Place) -> Option<()> {
        if !group.should_isolate() {
            return self.group(group, ts, place);
        }
        let filtered = !group.filters().is_empty();
        let seen = if filtered { place.wide } else { place.seen };
        let bounds = group.abs_layer_bounding_box();
        let bounds = bounds.and_then(|b| b.to_rect().transform(ts));
        let pixels = bounds.map_or(0.0, |b| overlap(b, seen));
        self.add(4.0 * pixels)?;
        let inside = Place {
            seen: match bounds {
                Some(b) if filtered => b.intersect(&seen).unwrap_or(place.seen),
                _ => seen,
            },
            ..place.with(pixels)?
        };
        self.group(group, ts, &inside)?;
        for filter in group.filters() {
            self.filter(filter, pixels, own, &inside)?;
        }
        // Each of them is painted on one more pixmap.
        let one_more = inside.with(2.0 * pixels)?;
        for clip in std::iter::successors(group.clip_path(), |c| c.clip_path()) {
            self.add(4.0 * pixels)?;
            self.group(clip.root(), own.pre_concat(clip.transform()), &one_more)?;
        }
        for mask in std::iter::successors(group.mask(), |m| m.mask()) {
            self.add(8.0 * pixels)?;
            self.group(mask.root(), own, &one_more)?;
        }
        Some(())
    }

    /// The steps of a filter for a layer with some pixels.
    fn filter(
        &mut self,
        filter: &Filter,
        pixels: f64,
        own: Transform,
        place: &Place,
    ) -> Option<()> {
        let nodes = filter.nodes();
        // How many results are not needed any more after each step.
        let mut last: Vec<usize> = (0..nodes.len()).collect();
        for (i, node) in nodes.iter().enumerate() {
            for input in &node.inputs {
                if let Input::Result(n) = input {
                    if let Some(last) = last.get_mut(*n) {
                        *last = i;
                    }
                }
            }
        }
        let mut free = vec![0u32; nodes.len()];
        for i in last {
            free[i] += 1;
        }
        let (mut live, mut most) = (0, 0);
        for (i, node) in nodes.iter().enumerate() {
            let each = match &node.primitive {
                Primitive::Turbulence(t) => 16.0 * f64::from(t.num_octaves.clamp(1, 24)),
                Primitive::ConvolveMatrix(c) => 8.0 + f64::from(c.order_x) * f64::from(c.order_y),
                Primitive::DiffuseLighting(_) | Primitive::SpecularLighting(_) => 16.0,
                Primitive::Flood(_) | Primitive::Image(_) => 1.0,
                _ => 8.0,
            };
            // Inputs may have to be converted to another space of colours.
            self.add((each + 4.0 * node.inputs.len() as f64) * pixels + 64.0)?;
            live += 1;
            most = most.max(live);
            live -= free[i];
        }
        // Each may be there in two spaces of colours.
        let place = place.with(2.0 * f64::from(most + 1) * pixels)?;
        let (x, y) = own.get_scale();
        for (node, area) in nodes.iter().zip(filter.subregions()) {
            if let Primitive::Image(root) = &node.primitive {
                let (left, top) = (area.x * x + own.tx, area.y * y + own.ty);
                let ts = Transform::from_row(x, 0.0, 0.0, y, left, top);
                self.group(root, ts, &place)?;
            }
        }
        Some(())
    }
}

/// How many dashes the line of a path has, or `None` if there are too many.
/// The time that `tiny-skia` needs grows with their square if they overlap.
fn dashes(path: &tiny_skia::Path, stroke: &usvg::Stroke) -> Option<f32> {
    let Some(dashes) = stroke.dasharray() else {
        return Some(0.0);
    };
    // The way through all points is as long as the line or longer.
    let way: f32 = path.points().windows(2).map(|p| p[0].distance(p[1])).sum();
    let round: f32 = dashes.iter().sum();
    let wide = stroke.width().get() > round;
    let most = if wide { MAX_DASHES.1 } else { MAX_DASHES.0 };
    let count = way / round * dashes.len() as f32;
    (count <= most).then_some(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cost to paint something on 1000 x 1000 pixels.
    fn pixels(body: &str) -> Option<f64> {
        let text = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='1000' height='1000'>{body}</svg>"
        );
        let options = usvg::Options::default();
        let tree = Tree::from_str(&text, &options, &usvg::Resolvers::default()).unwrap();
        cost(&tree, Transform::identity(), (1000, 1000))
    }

    #[test]
    fn pixels_are_counted_as_often_as_they_are_painted() {
        let near = |body: &str, millions: f64| {
            let found = pixels(body).unwrap() / 1e6;
            assert!((found - millions).abs() < 0.1 * millions, "{body}: {found}");
        };
        let all = "width='1000' height='1000'";
        near(&format!("<rect {all}/>").repeat(3), 3.0);
        // Only what is seen.
        near("<rect x='500' width='9000' height='9000'/>", 0.5);
        near(&format!("<g opacity='.5'><rect {all}/></g>"), 5.0);
        near(
            &format!("<clipPath id='c'><rect {all}/></clipPath><rect {all} clip-path='url(#c)'/>"),
            10.0,
        );
        near(&format!("<pattern id='p' patternUnits='userSpaceOnUse' width='2000' height='1000'><rect {all}/></pattern><rect {all} fill='url(#p)'/>"), 21.0);
        // The region is larger than the box by a fifth in both directions.
        near(&format!("<filter id='f'><feGaussianBlur stdDeviation='3'/></filter><rect {all} filter='url(#f)'/>"), 1.44 * 17.0);
    }

    /// Each of these took minutes, or more memory than there is.
    #[test]
    fn small_files_cannot_paint_forever() {
        let all = "width='1000' height='1000'";
        let filter = |steps: &str| {
            let region =
                "x='-2000' y='-2000' width='5000' height='5000' filterUnits='userSpaceOnUse'";
            format!("<filter id='f' {region}>{steps}</filter><rect {all} filter='url(#f)'/>")
        };
        let results: String = (0..40)
            .map(|i| format!("<feFlood result='r{i}'/>"))
            .collect();
        let merge: String = (0..40)
            .map(|i| format!("<feMergeNode in='r{i}'/>"))
            .collect();
        let kernel = "1 ".repeat(40 * 40);
        for (bad, good) in [
            // A tile of 20 million pixels for each of many small shapes.
            (
                format!("<pattern id='p' patternUnits='userSpaceOnUse' width='5000' height='4000'><path d='M0 0h9'/></pattern>{}", "<rect width='1' height='1' fill='url(#p)'/>".repeat(1000)),
                format!("<pattern id='p' patternUnits='userSpaceOnUse' width='50' height='40'><path d='M0 0h9'/></pattern>{}", "<rect width='9' height='9' fill='url(#p)'/>".repeat(1000)),
            ),
            (
                format!("<g opacity='.5'><rect {all}/></g>").repeat(4000),
                "<g opacity='.5'><rect width='50' height='50'/></g>".repeat(4000),
            ),
            (
                filter(&"<feTurbulence numOctaves='99' baseFrequency='1'/><feOffset/>".repeat(3)),
                filter("<feTurbulence numOctaves='4' baseFrequency='1'/><feOffset/>"),
            ),
            (
                filter(&format!("<feConvolveMatrix order='40' kernelMatrix='{kernel}'/>")),
                filter("<feConvolveMatrix order='3' kernelMatrix='1 1 1 1 1 1 1 1 1'/>"),
            ),
            // All results are needed until the end.
            (
                filter(&format!("{results}<feMerge>{merge}</feMerge>")),
                filter("<feOffset in='SourceAlpha'/><feGaussianBlur stdDeviation='9' result='a'/><feFlood/><feComposite in2='a' operator='in'/><feMerge><feMergeNode/><feMergeNode in='SourceGraphic'/></feMerge>"),
            ),
            // Layers inside of each other.
            (
                filter("<feOffset/>") + &"<g filter='url(#f)'>".repeat(20) + "<rect width='9' height='9'/>" + &"</g>".repeat(20),
                "<g opacity='.9'>".repeat(20) + "<rect width='9' height='9'/>" + &"</g>".repeat(20),
            ),
            // What a filter draws was not looked at before.
            (
                "<defs><circle id='c' r='1e8'/></defs><filter id='f'><feImage href='#c'/></filter>".to_owned() + "<rect width='9' height='9' filter='url(#f)'/>",
                "<defs><circle id='c' r='10'/></defs><filter id='f'><feImage href='#c'/></filter><rect width='9' height='9' filter='url(#f)'/>".to_owned(),
            ),
        ] {
            assert!(pixels(&bad).is_none(), "{:.200}", bad);
            assert!(pixels(&good).is_some(), "{:.200}", good);
        }
    }
}
