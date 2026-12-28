//! OpenType COLR version 0 layers become ordinary runs in the display list.

use crate::{Color, Decoration, DisplayList, FontContext, Point, PositionedGlyph, ShapedRun};
use skrifa::raw::{
    tables::{colr::Colr, cpal::Cpal},
    TableProvider,
};

fn colors<'a>(
    palettes: &Cpal<'a>,
    dark: Option<bool>,
) -> Option<&'a [skrifa::raw::tables::cpal::ColorRecord]> {
    let index = dark
        .and_then(|dark| {
            let mask = if dark { 2 } else { 1 };
            palettes
                .palette_types_array()?
                .ok()?
                .iter()
                .take(256)
                .position(|p| p.get().bits() & mask != 0)
        })
        .unwrap_or(0);
    let start = usize::from(palettes.color_record_indices().get(index)?.get());
    let count = usize::from(palettes.num_palette_entries());
    palettes
        .color_records_array()?
        .ok()?
        .get(start..start + count)
}

fn layers<'a>(table: &Colr<'a>, id: u16) -> Option<&'a [skrifa::raw::tables::colr::Layer]> {
    let bases = table.base_glyph_records()?.ok()?;
    let i = bases
        .binary_search_by_key(&id, |b| b.glyph_id().to_u16())
        .ok()?;
    let base = bases.get(i)?;
    let first = usize::from(base.first_layer_index());
    let n = usize::from(base.num_layers());
    if !(1..=64).contains(&n) {
        return None;
    }
    table.layer_records()?.ok()?.get(first..first + n)
}

impl DisplayList {
    /// Paint a horizontal colour run. A dark/light background selects the
    /// corresponding CPAL palette when available, otherwise palette zero.
    pub fn palette_run(
        &mut self,
        fonts: &FontContext,
        run: &ShapedRun,
        origin: Point,
        ink: Color,
        dark: Option<bool>,
        decoration: Option<Decoration>,
    ) {
        let Some(face) = fonts.share(run.font_id) else {
            return;
        };
        let tables = face.font.tables();
        let data = tables
            .colr()
            .ok()
            .zip(tables.cpal().ok().and_then(|p| colors(&p, dark)));
        let Some((table, colors)) = data else {
            return self.shaped_run(run, origin, ink, decoration);
        };
        let mut x = origin.x;
        let mut budget = 8192usize;
        for g in &run.glyphs {
            let at = Point::new(x, origin.y);
            let one = |id| {
                [PositionedGlyph {
                    id,
                    x: g.x_offset,
                    y: g.y_offset,
                }]
            };
            let stack = layers(&table, g.id).filter(|s| s.len() <= budget);
            if let Some(stack) = stack {
                budget -= stack.len();
                for (i, layer) in stack.iter().enumerate() {
                    let color = colors
                        .get(usize::from(layer.palette_index()))
                        .map_or(ink, |c| {
                            Color::rgba(c.red(), c.green(), c.blue(), c.alpha())
                                .fade(f32::from(ink.a) / 255.0)
                        });
                    self.text_run(
                        run.font_id,
                        run.size_px,
                        color,
                        at,
                        g.x_advance,
                        one(layer.glyph_id().to_u16()),
                        decoration.filter(|_| i == 0),
                    );
                }
            } else {
                self.text_run(
                    run.font_id,
                    run.size_px,
                    ink,
                    at,
                    g.x_advance,
                    one(g.id),
                    decoration,
                );
            }
            x += g.x_advance;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skrifa::raw::{FontData, FontRead};

    #[test]
    fn background_palette_and_layer_indices() {
        let bytes = [
            0, 1, 0, 1, 0, 2, 0, 2, 0, 0, 0, 28, 0, 0, 0, 1, 0, 0, 0, 36, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 255, 255, 255, 0, 0, 255, 0, 0, 0, 1, 0, 0, 0, 2,
        ];
        let p = Cpal::read(FontData::new(&bytes)).unwrap();
        assert_eq!(colors(&p, None).unwrap()[0].red(), 255);
        assert_eq!(colors(&p, Some(true)).unwrap()[0].blue(), 255);
        let bytes = [
            0, 0, 0, 1, 0, 0, 0, 14, 0, 0, 0, 20, 0, 1, 0, 7, 0, 0, 0, 1, 0, 9, 0, 0,
        ];
        let table = Colr::read(FontData::new(&bytes)).unwrap();
        assert!(layers(&table, 6).is_none());
        assert_eq!(layers(&table, 7).unwrap()[0].glyph_id().to_u16(), 9);
    }
}
