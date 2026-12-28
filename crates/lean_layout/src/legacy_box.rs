//! Used values for the old flexible box model. Keep the two sets of
//! declarations independent when a sheet includes both display fallbacks.

use lean_style::{Align, BoxAlign, BoxOrient, BoxPack, ComputedStyle, Display, FlexDirection};

pub(crate) fn legacy(st: &ComputedStyle) -> bool {
    matches!(
        st.layout.display,
        Display::WebkitBox | Display::WebkitInlineBox
    )
}

pub(crate) fn direction(st: &ComputedStyle) -> FlexDirection {
    if !legacy(st) {
        return st.rare.flex_direction;
    }
    match st.extra().box_orient {
        BoxOrient::Horizontal => FlexDirection::Row,
        BoxOrient::Vertical => FlexDirection::Column,
    }
}

pub(crate) fn pack(st: &ComputedStyle) -> Align {
    if !legacy(st) {
        return st.rare.justify_content;
    }
    match st.extra().box_pack {
        BoxPack::Start => Align::FlexStart,
        BoxPack::End => Align::FlexEnd,
        BoxPack::Center => Align::Center,
        BoxPack::Justify => Align::SpaceBetween,
    }
}

pub(crate) fn align(st: &ComputedStyle) -> Align {
    if !legacy(st) {
        return st.rare.align_items;
    }
    match st.extra().box_align {
        BoxAlign::Start => Align::FlexStart,
        BoxAlign::End => Align::FlexEnd,
        BoxAlign::Center => Align::Center,
        BoxAlign::Stretch => Align::Stretch,
        BoxAlign::Baseline => Align::Baseline,
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::page;

    #[test]
    fn legacy_distribution_and_alignment() {
        let p = page("<div style='display:-webkit-box;width:120px;height:60px;-webkit-box-pack:justify;-webkit-box-align:center'>
            <div style='width:20px'></div><div id=end style='width:30px;height:20px'></div></div>");
        let end = p.rect("end");
        assert_eq!((end.x, end.y), (90.0, 20.0));

        let p = page("<div style='display:-webkit-box;-webkit-box-orient:vertical;height:90px;-webkit-box-pack:end'>
            <div style='height:20px'></div><div id=end style='height:30px'></div></div>");
        assert_eq!(p.rect("end").y, 60.0);
    }

    #[test]
    fn only_a_legacy_parent_uses_box_flex() {
        for (display, width) in [("-webkit-inline-box", 100.0), ("flex", 20.0)] {
            let p = page(&format!("<div style='display:-webkit-box;display:{display};width:120px'>
                <div style='width:20px'></div><div id=g style='width:20px;-webkit-box-flex:1'></div></div>"));
            assert_eq!(p.rect("g").width, width, "{display}");
        }
    }
}
