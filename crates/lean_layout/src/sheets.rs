//! Pagination of a continuous horizontal layout. Only break hints are collected.
use crate::boxes::{Kind, INLINE_KIDS, NONE};
use crate::{LayoutResult, Rect, View};
use lean_paint::{DisplayList, FontContext};
use lean_style::{BreakBetween, BreakInside, Display};

const MOST: usize = 200_000;

/// The content slice and optional table heading of one printed page.
#[derive(Clone, Copy, Debug)]
pub struct PrintPage {
    /// Start in the continuous layout.
    pub top: f32,
    /// Height excluding a repeated heading.
    pub height: f32,
    header: Option<(Rect, u32)>,
}

impl PrintPage {
    /// Space above the content occupied by a repeated heading.
    pub fn heading(&self) -> f32 {
        self.header.map_or(0., |h| h.0.height)
    }
}

/// Break hints and cursor, independent of the number of sheets.
pub struct Pagination {
    tall: f32,
    long: f32,
    top: f32,
    forced: Vec<f32>,
    whole: Vec<(f32, f32)>,
    headers: Vec<(Rect, f32, u32)>,
    cursor: usize,
}

fn forced(b: BreakBetween) -> bool {
    matches!(b, BreakBetween::Page | BreakBetween::All)
}
fn avoid(b: BreakBetween) -> bool {
    matches!(b, BreakBetween::Avoid | BreakBetween::AvoidPage)
}

impl LayoutResult {
    /// Top and height of the first few sheets.
    pub fn sheets(&self, tall: f32, most: usize) -> Vec<(f32, f32)> {
        self.paginate(tall)
            .take(most)
            .map(|p| (p.top, p.height))
            .collect()
    }

    /// Find places where a page must break or should stay together.
    pub fn paginate(&self, tall: f32) -> Pagination {
        let tall = tall.max(1.);
        let mut pages = Pagination {
            tall,
            long: self.content_size().height.max(1.),
            top: 0.,
            forced: vec![],
            whole: vec![],
            headers: vec![],
            cursor: 0,
        };
        let t = &self.tree;
        // Postorder so that the first and last in-flow children can pass
        // their breaks to the enclosing block. Forced beats avoid beats auto.
        let hint = |b| if forced(b) { 2u8 } else { u8::from(avoid(b)) };
        let mut edges = vec![[0u8; 2]; t.boxes.len()];
        let mut open = vec![(self.root.0, false)];
        while let Some((id, visited)) = open.pop() {
            if id == NONE {
                continue;
            }
            let b = t.b(id);
            if matches!(b.kind, Kind::Text | Kind::Break) {
                continue;
            }
            let st = &self.styles[b.style as usize];
            if !visited {
                edges[id as usize] = [hint(st.rare.break_before), hint(st.rare.break_after)];
                if t.turns
                    && (crate::turn::is_inner(st)
                        || crate::turn::Turn::around(st) != crate::turn::Turn::None)
                {
                    continue;
                }
                open.push((id, true));
                open.extend(t.children(id).map(|child| (child, false)));
                continue;
            }
            let mut previous: Option<u32> = None;
            for child in t.children(id) {
                let next = t.b(child);
                if !next.in_flow() || matches!(next.kind, Kind::Inline | Kind::Text | Kind::Break) {
                    continue;
                }
                let before = edges[child as usize][0];
                if let Some(prev) = previous {
                    let gap = before.max(edges[prev as usize][1]);
                    if gap == 2 {
                        pages.forced.push(self.page_rect(child).y);
                    } else if gap == 1 {
                        let a = self.page_rect(prev);
                        let b = self.page_rect(child);
                        pages.keep(a.y, b.bottom().min(b.y + 1.));
                    }
                } else {
                    edges[id as usize][0] = edges[id as usize][0].max(before);
                }
                previous = Some(child);
            }
            if let Some(last) = previous {
                edges[id as usize][1] = edges[id as usize][1].max(edges[last as usize][1]);
            }
            let r = &st.rare;
            let rect = self.page_rect(id);
            let (y, end) = (rect.y, rect.bottom());
            if b.in_flow() && b.kind != Kind::Inline {
                if matches!(r.break_inside, BreakInside::Avoid | BreakInside::AvoidPage) {
                    pages.keep(y, end);
                }
            }
            if b.kind == Kind::RowGroup
                && st.layout.display == Display::TableHeaderGroup
                && b.parent != NONE
                && rect.height > 0.
                && rect.height <= tall / 2.
            {
                pages
                    .headers
                    .push((rect, self.page_rect(b.parent).bottom(), id));
                pages.keep(y, end);
            }
            if matches!(b.kind, Kind::Replaced | Kind::Control | Kind::Row) {
                pages.keep(y, end);
            } else if b.has(INLINE_KIDS) {
                let lines = t.lines_of(id);
                let fine = st.fine();
                let n = lines.len();
                if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
                    if let Some(l) = lines.get(n.min(fine.orphans as usize).saturating_sub(1)) {
                        pages.keep(y + first.y, y + l.y + l.h);
                    }
                    if let Some(l) = lines.get(n.saturating_sub(fine.widows as usize)) {
                        pages.keep(y + l.y, y + last.y + last.h);
                    }
                }
                for l in lines.iter().take(MOST.saturating_sub(pages.whole.len())) {
                    pages.keep(y + l.y, y + l.y + l.h);
                }
            }
        }
        pages.connect();
        pages.forced.sort_unstable_by(f32::total_cmp);
        pages
            .headers
            .sort_unstable_by(|a, b| a.0.y.total_cmp(&b.0.y));
        pages
    }

    /// Paint one page. The two clips prevent the neighbouring rows from showing through.
    pub fn print_list(
        &self,
        fonts: &FontContext,
        page: PrintPage,
        backgrounds: bool,
    ) -> DisplayList {
        self.sheet_list(
            fonts,
            page,
            backgrounds,
            false,
            &mut vec![None; self.styles.len()],
        )
    }

    /// Keep shaping clusters only for sheets going to the PDF writer.
    pub fn pdf_list(&self, fonts: &FontContext, page: PrintPage, backgrounds: bool) -> DisplayList {
        self.sheet_list(
            fonts,
            page,
            backgrounds,
            true,
            &mut vec![None; self.styles.len()],
        )
    }

    /// Reuse style facts across all sheets of this immutable layout.
    pub fn print_lists<'a>(
        &'a self,
        fonts: &'a FontContext,
        tall: f32,
        backgrounds: bool,
        pdf: bool,
    ) -> impl Iterator<Item = (PrintPage, DisplayList)> + 'a {
        let mut blank = vec![None; self.styles.len()];
        self.paginate(tall).map(move |page| {
            (
                page,
                self.sheet_list(fonts, page, backgrounds, pdf, &mut blank),
            )
        })
    }

    fn sheet_list(
        &self,
        fonts: &FontContext,
        page: PrintPage,
        backgrounds: bool,
        pdf: bool,
        blank: &mut Vec<Option<bool>>,
    ) -> DisplayList {
        let width = self.viewport.width;
        let clip = Rect::new(0., page.top, width, page.height);
        let mut p = crate::paint::painter_with_cache(
            self,
            fonts,
            &View {
                viewport: clip,
                clip,
                fixed: true,
            },
            None,
            std::mem::take(blank),
        );
        p.backgrounds = backgrounds;
        if pdf {
            p.list.keep_clusters();
        }
        let h = page.heading();
        p.origin.y -= h;
        p.visible.y += h;
        p.port.y += h;
        p.list.push_clip_rect(Rect::new(0., h, width, page.height));
        p.draw();
        p.list.pop_clip();
        if let Some((header, id)) = page
            .header
            .filter(|&(_, id)| (id as usize) < self.tree.boxes.len())
        {
            p.origin.y = header.y;
            p.visible = Rect::new(header.x, 0., header.width, h);
            p.port.y = 0.;
            p.list.push_clip_rect(p.visible);
            p.atomic(id, header.x, 0.);
            p.list.pop_clip();
        }
        *blank = p.blank;
        p.list
    }
}

impl Pagination {
    // For each possible first interval, cache the end of its connected
    // suffix. Keep later starts too: an earlier interval expires at page top.
    fn connect(&mut self) {
        self.whole.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut runs: Vec<(f32, f32)> = Vec::new();
        for (start, end) in self.whole.iter_mut().rev() {
            while let Some((_, right)) = runs.pop_if(|(left, _)| *left < *end) {
                *end = end.max(right);
            }
            runs.push((*start, *end));
        }
    }

    fn keep(&mut self, start: f32, end: f32) {
        if self.whole.len() < MOST && end > start && end - start <= self.tall {
            self.whole.push((start, end));
        }
    }
}

impl Iterator for Pagination {
    type Item = PrintPage;
    fn next(&mut self) -> Option<PrintPage> {
        let top = self.top;
        if top >= self.long {
            return None;
        }
        let heads = self.headers.partition_point(|(r, _, _)| r.y < top);
        let header = self
            .headers
            .get(..heads)?
            .last()
            .filter(|(r, end, _)| r.bottom() <= top && top < *end)
            .map(|p| (p.0, p.2));
        let limit = (top + (self.tall - header.map_or(0., |h| h.0.height))).min(self.long);
        let at = self.forced.partition_point(|&y| y <= top);
        let mut end = limit;
        if let Some(&cut) = self.forced.get(at).filter(|&&y| y <= limit) {
            end = cut;
        } else if end < self.long {
            while let Some(&(y, reach)) = self.whole.get(self.cursor) {
                if y >= end {
                    break;
                }
                self.cursor += 1;
                if y > top && reach > end {
                    end = y;
                    break;
                }
            }
        }
        if end <= top {
            return None;
        }
        self.top = end;
        Some(PrintPage {
            top,
            height: end - top,
            header,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::{fonts, page};
    #[test]
    fn print_retains_sources_only_for_pdf() {
        let p = page("<p>Test word</p>");
        let first = p.out.paginate(200.).next().unwrap();
        let f = fonts();
        let list = p.out.pdf_list(&f, first, false);
        assert_eq!(
            list.commands(),
            p.out.print_list(&f, first, false).commands()
        );
        let mut pdf =
            lean_paint::pdf::Pdf::new([400., 200., 0., 0., 400.], "", "", 1 << 20).unwrap();
        pdf.sheet(
            &list,
            &f,
            &lean_paint::ImageStore::default(),
            (400., 200.),
            1.,
            std::iter::empty(),
        )
        .unwrap();
        let bytes = pdf.finish().unwrap();
        let doc = String::from_utf8_lossy(&bytes);
        assert!(doc.contains("<0054>") && doc.contains("<0077>"));
        assert!(!doc.contains("/Subtype /Image"));
    }

    #[test]
    fn print_breaks_survive_vertical_siblings() {
        let p = page("<div style='height:25px;writing-mode:vertical-rl'>x</div><div style='break-before:page;height:90px'></div>");
        assert_eq!(p.out.sheets(100., 1), [(0., 25.)]);
    }

    #[test]
    fn print_child_breaks_reach_both_section_edges() {
        let p = page("<div style='height:10px'></div><section><div style='height:20px;break-before:page;break-after:page'></div></section><div style='height:80px'></div>");
        assert_eq!(p.out.sheets(100., 2), [(0., 10.), (10., 20.)]);
    }

    #[test]
    fn print_overlapping_avoids_expire_once() {
        let p = page("<div style='height:20000px'></div>");
        let mut pages = p.out.paginate(100.);
        pages.whole = (1..10000).map(|i| (i as f32, i as f32 + 2.)).collect();
        pages.connect();
        for i in 1..9000 {
            assert_eq!(pages.next().unwrap().height, 1.);
            assert_eq!(pages.cursor, i);
        }
    }

    #[test]
    fn print_breaks() {
        let p=page("<div style='height:35px;break-after:page'></div><div style='height:60px'></div><div style='height:70px;break-inside:avoid-page'></div><div style='page-break-before:always;height:50px'></div>");
        assert_eq!(p.out.sheets(100., 3), [(0., 35.), (35., 60.), (95., 70.)]);
        let p =
            page("<div style='height:50px'></div><div style='orphans:3'>1<br>2<br>3<br>4</div>");
        assert_eq!(p.out.sheets(100., 1), [(0., 50.)]);
        let p = page("<div style='widows:3'>1<br>2<br>3<br>4<br>5<br>6</div>");
        assert_eq!(p.out.sheets(100., 1), [(0., 60.)]);
    }
    #[test]
    fn print_repeats_table_heading() {
        let p=page("<div style='position:absolute;top:0;width:10px;height:10px;background:blue'></div><table style='border-spacing:0'><thead><tr><th style='background:red'>head</th></tr></thead><tbody><tr><td>a</td></tr><tr><td>b</td></tr><tr><td>c</td></tr></tbody></table>");
        let mut pages = p.out.paginate(60.);
        assert_eq!(pages.next().unwrap().heading(), 0.);
        let next = pages.next().unwrap();
        assert!(next.heading() >= 20. && next.height + next.heading() <= 60.);
        let has_red = |enabled| {
            let list = p.out.print_list(&fonts(), next, enabled);
            assert!(!list.commands().iter().any(|cmd|matches!(cmd,lean_paint::Command::FillRect(r,c) if r.y>=0. && r.y<next.heading() && c.b==255 && c.r==0)));
            list.commands().iter().any(|cmd|matches!(cmd,lean_paint::Command::FillRect(r,c) if r.y<next.heading() && (c.r,c.g,c.b)==(255,0,0)))
        };
        assert!(has_red(true));
        assert!(!has_red(false));
    }
}
