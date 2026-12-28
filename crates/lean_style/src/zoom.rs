//! `zoom` (CSS Viewport 1): everything in an element is larger or smaller.
//!
//! Computed values are those without it, which is what scripts see. For the
//! layout there is a second map in which every length is multiplied: used
//! values are the same as if the style sheet had other numbers.

use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::{Document, NodeId};
use lean_sys::PageVec;

use crate::map::{PseudoStyles, NONE};
use crate::more::{ClipMargin, FloatShape, ImageSide, ImageSides, OffsetPath, OffsetPosition};
use crate::properties::{BoxStyle, ComputedStyle, RareStyle, TextStyle, VisualStyle};
use crate::space::{SpaceOp, Transforms};
use crate::values::*;
use crate::StyleMap;

/// Factors outside of these make no difference anymore.
const RANGE: (f32, f32) = (1e-3, 1e3);

impl StyleMap {
    /// Whether anything has a `zoom` other than 1.
    pub fn has_zoom(&self) -> bool {
        self.styles().iter().any(|s| s.extra().zoom != 1.0)
    }

    /// The styles with all lengths as they are used, if there is any `zoom`.
    /// `extra().zoom` is the product of those of the element and of everything
    /// around it there. This is only for reading: the map cannot be restyled.
    pub fn zoomed(&self, doc: &Document) -> Option<StyleMap> {
        if !self.has_zoom() {
            return None;
        }
        let mut z = Zoomer {
            old: &self.styles,
            new: Vec::new(),
            known: HashMap::new(),
            groups: Groups::default(),
        };
        let mut out = StyleMap {
            index: PageVec::from(&vec![NONE; self.index.len()][..]),
            pseudo: self.pseudo.clone(),
            top: self.top.clone(),
            scrollbar_room: self.scrollbar_room,
            font_faces: self.font_face_snapshot(),
            counter_styles: self.counter_styles.clone(),
            elements: self.elements,
            root: self.root,
            roots: self.roots.clone(),
            ..Default::default()
        };
        let mut factors = vec![1.0f32; self.index.len()];
        let mut open: Vec<(NodeId, f32)> = vec![(doc.root(), 1.0)];
        while let Some((n, around)) = open.pop() {
            let mut factor = around;
            if let Some(i) = self.style_index(n) {
                let new = z.style(i, around);
                factor = z.new.get(new as usize).map_or(1.0, |s| s.extra().zoom);
                if let Some(slot) = out.index.get_mut(n.index()) {
                    *slot = new;
                }
                if let Some(slot) = factors.get_mut(n.index()) {
                    *slot = factor;
                }
            }
            open.extend(doc.flat_children(n).map(|k| (k, factor)));
        }
        // Those that are not in the flat tree.
        for (i, slot) in out.index.iter_mut().enumerate() {
            let old = self.index.get(i).copied().unwrap_or(NONE);
            if *slot == NONE && old != NONE {
                *slot = z.style(old, 1.0);
            }
        }
        for p in out.pseudo.iter_mut() {
            let around = factors.get(p.index()).copied().unwrap_or(1.0);
            let PseudoStyles { styles, .. } = p;
            for s in styles.iter_mut().filter(|s| **s != NONE) {
                *s = z.style(*s, around);
            }
        }
        out.styles = z.new;
        Some(out)
    }
}

struct Zoomer<'a> {
    old: &'a [Rc<ComputedStyle>],
    new: Vec<Rc<ComputedStyle>>,
    /// By old index and the bits of the factor.
    known: HashMap<(u32, u32), u32>,
    groups: Groups,
}

impl Zoomer<'_> {
    /// The index of a style in an element that is zoomed already.
    fn style(&mut self, old: u32, around: f32) -> u32 {
        let Some(st) = self.old.get(old as usize) else {
            return NONE;
        };
        let z = (around * st.extra().zoom).clamp(RANGE.0, RANGE.1);
        let new = &mut self.new;
        let groups = &mut self.groups;
        *self.known.entry((old, z.to_bits())).or_insert_with(|| {
            new.push(match z == 1.0 && st.extra().zoom == 1.0 {
                true => st.clone(),
                false => Rc::new(groups.zoomed(st, z)),
            });
            new.len() as u32 - 1
        })
    }
}

type Group<T> = HashMap<(*const T, u32), Rc<T>>;

/// Equal groups are the same allocation here, too.
#[derive(Default)]
struct Groups {
    text: Group<TextStyle>,
    layout: Group<BoxStyle>,
    visual: Group<VisualStyle>,
    rare: Group<RareStyle>,
}

fn shared<T: Clone>(all: &mut Group<T>, old: &Rc<T>, z: f32, change: impl Fn(&mut T)) -> Rc<T> {
    let new = all
        .entry((Rc::as_ptr(old), z.to_bits()))
        .or_insert_with(|| {
            let mut new = T::clone(old);
            change(&mut new);
            Rc::new(new)
        });
    new.clone()
}

impl Groups {
    fn zoomed(&mut self, st: &ComputedStyle, z: f32) -> ComputedStyle {
        ComputedStyle {
            text: shared(&mut self.text, &st.text, z, |t| text(t, z)),
            layout: shared(&mut self.layout, &st.layout, z, |b| layout(b, z)),
            visual: shared(&mut self.visual, &st.visual, z, |v| visual(v, z)),
            rare: shared(&mut self.rare, &st.rare, z, |r| rare(r, z)),
            custom: st.custom.clone(),
        }
    }
}

/// Something with lengths in it.
pub(crate) trait Zoom {
    fn zoom(&mut self, z: f32);
}

impl Zoom for f32 {
    fn zoom(&mut self, z: f32) {
        let v = *self * z;
        *self = if v.is_finite() { v } else { *self };
    }
}

impl<T: Zoom> Zoom for Option<T> {
    fn zoom(&mut self, z: f32) {
        self.iter_mut().for_each(|v| v.zoom(z));
    }
}

impl<T: Zoom, const N: usize> Zoom for [T; N] {
    fn zoom(&mut self, z: f32) {
        self.iter_mut().for_each(|v| v.zoom(z));
    }
}

impl<A: Zoom, B: Zoom> Zoom for (A, B) {
    fn zoom(&mut self, z: f32) {
        self.0.zoom(z);
        self.1.zoom(z);
    }
}

impl<T: Zoom + Clone> Zoom for List<T> {
    fn zoom(&mut self, z: f32) {
        if self.is_empty() {
            return;
        }
        let mut all = self.to_vec();
        all.iter_mut().for_each(|v| v.zoom(z));
        *self = all.into();
    }
}

impl<T: Zoom + Clone> Zoom for Rc<T> {
    fn zoom(&mut self, z: f32) {
        Rc::make_mut(self).zoom(z);
    }
}

impl Zoom for CalcNode {
    fn zoom(&mut self, z: f32) {
        match self {
            CalcNode::Linear { px, .. } => px.zoom(z),
            CalcNode::Sum(all) | CalcNode::Min(all) | CalcNode::Max(all) => {
                all.iter_mut().for_each(|n| n.zoom(z))
            }
            CalcNode::Scale(_, n) => n.zoom(z),
            CalcNode::Within(_, l) => l.zoom(z),
            CalcNode::Sized(c) => {
                let (basis, value) = c.parts_mut();
                value.zoom(z);
                if let SizeBasis::Size(s) = basis {
                    s.zoom(z);
                }
            }
            CalcNode::Basis => {}
            CalcNode::Anchor(f) => {
                if let Some(l) = &mut f.fallback {
                    l.zoom(z);
                }
            }
            // Lengths may be multiplied or divided in there, so it is the
            // whole that grows, for a basis that has not.
            CalcNode::Math(_) if z > 0.0 => {
                let mut own = std::mem::replace(self, CalcNode::Sum(Vec::new()));
                own.widen(1.0 / z);
                *self = CalcNode::Scale(z, Box::new(own));
            }
            CalcNode::Math(_) => {}
        }
    }
}

impl Zoom for LengthPercentage {
    fn zoom(&mut self, z: f32) {
        match self {
            LengthPercentage::Px(v) => v.zoom(z),
            LengthPercentage::Percent(_) => {}
            LengthPercentage::Calc(n) => n.zoom(z),
        }
    }
}

/// For enums and structs whose parts can be zoomed.
macro_rules! zoom_parts {
    ($($t:ty: $v:ident, $z:ident => $e:expr;)*) => {$(
        impl Zoom for $t {
            fn zoom(&mut self, $z: f32) {
                let $v = self;
                $e
            }
        }
    )*};
}

zoom_parts! {
    LengthOrAuto: v, z => if let LengthOrAuto::Length(l) = v { l.zoom(z) };
    Size: v, z => if let Size::Length(l) = v { l.zoom(z) };
    FlexBasis: v, z => match v {
        FlexBasis::Length(l) => l.zoom(z),
        FlexBasis::Size(s) => s.zoom(z),
        _ => {}
    };
    LineHeight: v, z => if let LineHeight::Px(l) = v { l.zoom(z) };
    BorderSpacing: v, z => { v.x.zoom(z); v.y.zoom(z) };
    CornerRadius: v, z => { v.x.zoom(z); v.y.zoom(z) };
    Position2D: v, z => { v.x.zoom(z); v.y.zoom(z) };
    BackgroundSize: v, z => if let BackgroundSize::Size(w, h) = v { w.zoom(z); h.zoom(z) };
    Shadow: v, z => [&mut v.x, &mut v.y, &mut v.blur, &mut v.spread].into_iter().for_each(|l| l.zoom(z));
    ColorStop: v, z => {
        v.position.zoom(z);
        if let Some(b) = v.blend.as_mut().filter(|b| b.hint.is_some()) {
            Rc::make_mut(b).hint.zoom(z);
        }
    };
    RadialSize: v, z => if let RadialSize::Radii(a, b) = v { a.zoom(z); b.zoom(z) };
    LinearGradient: v, z => v.stops.iter_mut().for_each(|s| s.zoom(z));
    RadialGradient: v, z => {
        v.size.zoom(z);
        v.position.zoom(z);
        v.stops.iter_mut().for_each(|s| s.zoom(z))
    };
    // Its stops are angles.
    ConicGradient: v, z => v.position.zoom(z);
    BackgroundImage: v, z => match v {
        BackgroundImage::LinearGradient(g) => g.zoom(z),
        BackgroundImage::RadialGradient(g) => g.zoom(z),
        BackgroundImage::ConicGradient(g) => g.zoom(z),
        BackgroundImage::None | BackgroundImage::Url(_, _) | BackgroundImage::Unsupported => {}
    };
    TransformOp: v, z => match v {
        TransformOp::Translate(x, y) => { x.zoom(z); y.zoom(z) }
        TransformOp::Matrix(m) => { m[4].zoom(z); m[5].zoom(z) }
        _ => {}
    };
    SpaceOp: v, z => match v {
        SpaceOp::Flat(op) => op.zoom(z),
        SpaceOp::Translate(x, y, depth) => { x.zoom(z); y.zoom(z); depth.zoom(z) }
        SpaceOp::Perspective(d) => d.zoom(z),
        SpaceOp::Matrix(m) => {
            // Lengths are moved, and lengths are made into perspective.
            let m = Rc::make_mut(m);
            [12, 13, 14].into_iter().for_each(|i| m[i].zoom(z));
            [3, 7, 11].into_iter().for_each(|i| m[i].zoom(1.0 / z));
        }
        SpaceOp::Scale(_) | SpaceOp::Rotate(..) => {}
    };
    Transforms: v, z => if !v.is_empty() {
        let mut all = v.all();
        all.iter_mut().for_each(|op| op.zoom(z));
        *v = all.into();
    };
    FilterFunction: v, z => match v {
        FilterFunction::Blur(b) => b.zoom(z),
        FilterFunction::DropShadow { x, y, blur, .. } => { x.zoom(z); y.zoom(z); blur.zoom(z) }
        _ => {}
    };
    TrackBreadth: v, z => if let TrackBreadth::Length(l) = v { l.zoom(z) };
    TrackSize: v, z => match v {
        TrackSize::Breadth(b) => b.zoom(z),
        TrackSize::MinMax(a, b) => { a.zoom(z); b.zoom(z) }
        TrackSize::FitContent(l) => l.zoom(z),
    };
    GridTrack: v, z => match v {
        GridTrack::Size(s) => s.zoom(z),
        GridTrack::Repeat(_, all) => all.zoom(z),
        GridTrack::LineNames(_) | GridTrack::Subgrid => {}
    };
    FitTolerance: v, z => if let FitTolerance::Length(l) = v { l.zoom(z) };
    IntrinsicLength: v, z => *v = IntrinsicLength::new(v.is_auto(), v.px().map(|l| l * z));
    ShapeRadius: v, z => if let ShapeRadius::Length(l) = v { l.zoom(z) };
    ClipPath: v, z => match v {
        ClipPath::Inset(sides, corners) => { sides.zoom(z); corners.zoom(z) }
        ClipPath::Circle(r, at) => { r.zoom(z); at.zoom(z) }
        ClipPath::Ellipse(r, at) => { r.zoom(z); at.zoom(z) }
        ClipPath::Polygon(points, _) => points.iter_mut().for_each(|p| p.zoom(z)),
        // The numbers of a path stay as they are written.
        ClipPath::Path(..) | ClipPath::Fragment(_) | ClipPath::Other => {}
    };
    ClipRect: v, z => [&mut v.top, &mut v.right, &mut v.bottom, &mut v.left].into_iter().for_each(|l| l.zoom(z));
    ImageSide: v, z => if let ImageSide::Length(l) = v { l.zoom(z) };
    ImageSides: v, z => match v {
        ImageSides::All(side) => side.zoom(z),
        ImageSides::Each(sides) => sides.zoom(z),
    };
    ClipMargin: v, z => v.margin.zoom(z);
    FloatShape: v, z => match v {
        FloatShape::Shape(s, _) => s.zoom(z),
        FloatShape::Image(i) => i.zoom(z),
        FloatShape::Box(_) => {}
    };
    OffsetPath: v, z => match v {
        OffsetPath::Ray { at, .. } => at.zoom(z),
        OffsetPath::Shape(s, _) => s.zoom(z),
        OffsetPath::Box(_) | OffsetPath::Url(_) => {}
    };
    OffsetPosition: v, z => if let OffsetPosition::At(p) = v { p.zoom(z) };
}

/// Lines do not vanish, and have whole pixels.
fn line(w: &mut f32, z: f32) {
    if *w > 0.0 {
        w.zoom(z);
        *w = if *w < 1.0 { 1.0 } else { w.floor() };
    }
}

fn text(t: &mut TextStyle, z: f32) {
    t.font_size.zoom(z);
    t.line_height.zoom(z);
    t.text_indent.zoom(z);
    t.text_shadow.zoom(z);
    t.letter_spacing.zoom(z);
    t.word_spacing.zoom(z);
    // Above zero it is a number of spaces.
    if t.tab_size < 0.0 {
        t.tab_size.zoom(z);
    }
    t.border_spacing.zoom(z);
    if let Some(f) = &mut t.fine {
        let f = Rc::make_mut(f);
        f.text_underline_offset.zoom(z);
        f.text_stroke_width.zoom(z);
    }
}

fn layout(b: &mut BoxStyle, z: f32) {
    let sizes = [
        &mut b.width,
        &mut b.height,
        &mut b.min_width,
        &mut b.min_height,
        &mut b.max_width,
        &mut b.max_height,
    ];
    sizes.into_iter().for_each(|v| v.zoom(z));
    let places = [
        &mut b.margin_top,
        &mut b.margin_right,
        &mut b.margin_bottom,
        &mut b.margin_left,
        &mut b.top,
        &mut b.right,
        &mut b.bottom,
        &mut b.left,
    ];
    places.into_iter().for_each(|v| v.zoom(z));
    let inside = [
        &mut b.padding_top,
        &mut b.padding_right,
        &mut b.padding_bottom,
        &mut b.padding_left,
    ];
    inside.into_iter().for_each(|v| v.zoom(z));
}

fn visual(v: &mut VisualStyle, z: f32) {
    let lines = [
        &mut v.border_top_width,
        &mut v.border_right_width,
        &mut v.border_bottom_width,
        &mut v.border_left_width,
    ];
    lines.into_iter().for_each(|w| line(w, z));
    let corners = [
        &mut v.border_top_left_radius,
        &mut v.border_top_right_radius,
        &mut v.border_bottom_right_radius,
        &mut v.border_bottom_left_radius,
    ];
    corners.into_iter().for_each(|c| c.zoom(z));
    v.background_image.zoom(z);
    v.background_position.zoom(z);
    v.background_size.zoom(z);
}

fn rare(r: &mut RareStyle, z: f32) {
    r.text_decoration_thickness.zoom(z);
    r.flex_basis.zoom(z);
    r.row_gap.zoom(z);
    r.column_gap.zoom(z);
    r.grid_template_columns.zoom(z);
    r.grid_template_rows.zoom(z);
    r.grid_auto_columns.zoom(z);
    r.grid_auto_rows.zoom(z);
    r.fit_tolerance.zoom(z);
    r.column_width.zoom(z);
    line(&mut r.column_rule_width, z);
    r.contain_intrinsic_width.zoom(z);
    r.contain_intrinsic_height.zoom(z);
    r.filter.zoom(z);
    r.backdrop_filter.zoom(z);
    r.clip_path.zoom(z);
    r.mask_image.zoom(z);
    r.mask_position.zoom(z);
    r.mask_size.zoom(z);
    r.translate.zoom(z);
    r.transform.zoom(z);
    if let Some(p) = &mut r.transform_origin.0 {
        let p = Rc::make_mut(p);
        p.x.zoom(z);
        p.y.zoom(z);
        p.z.zoom(z);
    }
    r.box_shadow.zoom(z);
    line(&mut r.outline_width, z);
    r.outline_offset.zoom(z);
    r.object_position.zoom(z);
    if let Some(s) = &mut r.scroll {
        let s = Rc::make_mut(s);
        let margins = [
            &mut s.scroll_margin_top,
            &mut s.scroll_margin_right,
            &mut s.scroll_margin_bottom,
            &mut s.scroll_margin_left,
        ];
        margins.into_iter().for_each(|v| v.zoom(z));
        let padding = [
            &mut s.scroll_padding_top,
            &mut s.scroll_padding_right,
            &mut s.scroll_padding_bottom,
            &mut s.scroll_padding_left,
        ];
        padding.into_iter().for_each(|v| v.zoom(z));
    }
    let e = Rc::make_mut(r.extra.get_or_insert_default());
    e.zoom = z;
    e.clip.zoom(z);
    e.perspective.zoom(z);
    e.perspective_origin.zoom(z);
    e.border_image_source.zoom(z);
    e.border_image_width.zoom(z);
    e.border_image_outset.zoom(z);
    e.mask_border_source.zoom(z);
    e.mask_border_width.zoom(z);
    e.mask_border_outset.zoom(z);
    e.offset_path.zoom(z);
    e.offset_distance.zoom(z);
    e.offset_anchor.zoom(z);
    e.offset_position.zoom(z);
    e.overflow_clip_margin.zoom(z);
    e.shape_outside.zoom(z);
    e.shape_margin.zoom(z);
    if !e.try_places.is_empty() {
        let mut all = e.try_places.to_vec();
        for place in &mut all {
            layout(Rc::make_mut(&mut place.layout), z);
        }
        e.try_places = all.into();
    }
}

#[cfg(test)]
mod tests {
    use crate::space::SpaceOp;
    use crate::*;

    fn node(doc: &lean_dom::Document, id: &str) -> lean_dom::NodeId {
        doc.descendants(doc.root())
            .find(|n| doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    }

    #[test]
    fn lengths_are_larger_in_a_second_map() {
        let html = "<style>#a{zoom:2;font-size:10px;width:calc(5px + 50%);border:1px solid;line-height:1.5}
            #b{zoom:1.5;padding:4px;margin:10%;border:1px solid;background-position:1px 50%;transform:translate3d(1px,0,4px)}
            #b::before{content:'';width:3px} #c{width:7px}</style>
            <div id=a><div id=b><p id=t></div></div><div id=c></div>";
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let map = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
        let zoomed = map.zoomed(&doc).unwrap();
        let of = |id: &str| zoomed.get(node(&doc, id)).unwrap().clone();
        let (a, b, t, c) = (of("a"), of("b"), of("t"), of("c"));
        assert_eq!(
            [&a, &b, &t, &c].map(|s| s.extra().zoom),
            [2.0, 3.0, 3.0, 1.0]
        );
        assert_eq!([&a, &b, &t].map(|s| s.text.font_size), [20.0, 30.0, 30.0]);
        assert_eq!(a.text.line_height, LineHeight::Number(1.5));
        let Size::Length(w) = &a.layout.width else {
            panic!("{:?}", a.layout.width)
        };
        assert_eq!(w.resolve(100.0), 60.0);
        assert_eq!(
            (a.visual.border_top_width, b.visual.border_top_width),
            (2.0, 3.0)
        );
        assert_eq!(b.layout.padding_top, LengthPercentage::Px(12.0));
        assert_eq!(b.layout.margin_top.resolve(100.0), Some(10.0));
        let space = b.rare.transform.space();
        let depth = matches!(space, [SpaceOp::Translate(_, _, z)] if *z == 12.0);
        assert!(depth, "{space:?}");
        let before = zoomed.before(node(&doc, "b")).unwrap();
        assert_eq!(before.layout.width, Size::Length(LengthPercentage::Px(9.0)));
        // What scripts see is as before, and nothing else is copied.
        let own = map.get(node(&doc, "c")).unwrap();
        assert!(std::rc::Rc::ptr_eq(own, &c));
        assert_eq!(map.get(node(&doc, "b")).unwrap().text.font_size, 10.0);
        let plain = lean_dom::parse_html(b"<p>x", None);
        let map = compute_styles(&plain, &StyleContext::new(800.0, 600.0));
        assert!(map.zoomed(&plain).is_none());
    }
}
