// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GPUI terminal view: layout, painting, cursor.
//!
//! This is the only place where the emulator (`aspi-k-vt`) and the UI toolkit
//! (`gpui`) meet. Everything above it is a grid of styled cells; everything below it
//! is GPU draw calls (`ARCHITECTURE.md` rule R1, §5.1).
//!
//! # Painting strategy
//!
//! Per frame:
//!
//! 1. Fill the whole bounds with the palette background in one quad.
//! 2. Walk each row, grouping horizontally adjacent cells that share a [`Style`]
//!    into **runs**.
//! 3. Each run becomes one background quad (only if it differs from the default
//!    background) and one shaped line.
//!
//! Grouping by run is what makes this viable: a 200-column row of plain text costs
//! one shape + one paint, not 200. Styling-heavy output (`ls --color`, diffs) costs
//! one run per colour change, which is the theoretical minimum for this approach.
//!
//! # Not yet done
//!
//! - Shaped runs are not cached between frames. That is the next optimisation and
//!   the thing the 60 fps gate will judge.
//! - No mouse handling, no selection highlighting, no blinking cursor.

#![forbid(unsafe_code)]

use std::sync::Arc;

use aspi_k_vt::{Palette, Rgb, Snapshot, Style as CellStyle};
use gpui::{
    App, Bounds, Element, ElementId, Font, FontStyle, FontWeight, GlobalElementId, Hsla,
    InspectorElementId, LayoutId, Pixels, Style, TextAlign, TextRun, Window, fill, point, px,
    relative, size,
};

/// Font size in logical pixels. M3 makes this configurable.
pub const DEFAULT_FONT_SIZE: f32 = 14.0;
/// Extra vertical space per row, as a multiple of the font size. Terminals usually
/// sit between 1.2 and 1.45; below ~1.2 descenders collide with the next row.
const LINE_HEIGHT_RATIO: f32 = 1.32;

/// A terminal grid, ready to paint.
///
/// Holds an [`Arc<Snapshot>`] so the expensive grid copy happens once per *change*,
/// not once per frame (`ARCHITECTURE.md` rule R5).
/// Holds only cheap handles; `Debug` is derived for logging.
#[derive(Debug)]
pub struct TerminalView {
    snapshot: Arc<Snapshot>,
    palette: Palette,
    font: Font,
    font_size: Pixels,
}

impl TerminalView {
    /// Build a view for `snapshot`, drawn with `palette`.
    #[must_use]
    pub fn new(snapshot: Arc<Snapshot>, palette: Palette) -> Self {
        Self {
            snapshot,
            palette,
            font: Font {
                family: "DejaVu Sans Mono".into(),
                ..Font::default()
            },
            font_size: px(DEFAULT_FONT_SIZE),
        }
    }

    /// Override the font family (M3 replaces this with real font config).
    #[must_use]
    pub fn font_family(mut self, family: impl Into<gpui::SharedString>) -> Self {
        self.font.family = family.into();
        self
    }

    /// Override the font size.
    #[must_use]
    pub fn font_size(mut self, size: Pixels) -> Self {
        self.font_size = size;
        self
    }

    /// Cell size in pixels, derived from the font's advance for a representative
    /// glyph. This is the single source of truth for grid geometry.
    fn cell_size(&self, window: &Window) -> (Pixels, Pixels) {
        let font_id = window.text_system().resolve_font(&self.font);
        // 'M' is the conventional advance probe: it exists in every monospace face
        // and its advance equals the cell width.
        let width = window
            .text_system()
            .advance(font_id, self.font_size, 'M')
            .map_or(px(DEFAULT_FONT_SIZE * 0.6), |s| s.width);
        (width, px(f32::from(self.font_size) * LINE_HEIGHT_RATIO))
    }

    /// The font for one run, with bold/italic applied.
    fn run_font(&self, style: &CellStyle) -> Font {
        Font {
            weight: if style.bold {
                FontWeight::BOLD
            } else {
                self.font.weight
            },
            style: if style.italic {
                FontStyle::Italic
            } else {
                self.font.style
            },
            ..self.font.clone()
        }
    }
}

impl Element for TerminalView {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        // Fill the parent.
        let style = Style {
            size: size(
                gpui::Length::Definite(relative(1.0)),
                gpui::Length::Definite(relative(1.0)),
            ),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (cell_w, line_h) = self.cell_size(window);
        let bg: Hsla = to_hsla(self.palette.background);

        // One quad for the whole viewport: cheaper than per-cell backgrounds and it
        // also covers any area beyond the grid.
        window.paint_quad(fill(bounds, bg));

        let cols = self.snapshot.cols;
        let rows = self.snapshot.rows;

        for row in 0..rows {
            let y = bounds.origin.y + line_h * row as f32;
            let mut col = 0;

            while col < cols {
                let Some(first) = self.snapshot.cell(row, col) else {
                    break;
                };
                let style = first.style;

                // Extend the run while the style is unchanged.
                let start = col;
                let mut text = String::new();
                while col < cols {
                    let Some(cell) = self.snapshot.cell(row, col) else {
                        break;
                    };
                    if cell.style != style {
                        break;
                    }
                    text.push(cell.ch);
                    col += 1;
                }
                if text.trim_end().is_empty() && style.bg == self.palette.background {
                    continue; // pure background: nothing to draw
                }

                let run_w = cell_w * (col - start) as f32;
                let origin = point(bounds.origin.x + cell_w * start as f32, y);

                if style.bg != self.palette.background {
                    window.paint_quad(fill(
                        Bounds {
                            origin,
                            size: size(run_w, line_h),
                        },
                        to_hsla(style.bg),
                    ));
                }

                if text.trim_end().is_empty() {
                    continue;
                }

                let run = TextRun {
                    len: text.len(),
                    font: self.run_font(&style),
                    color: to_hsla(style.fg),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                // `force_width` snaps the run to whole cells, so following runs and
                // the next row can never drift.
                let line = window.text_system().shape_line(
                    text.into(),
                    self.font_size,
                    &[run],
                    Some(run_w),
                );
                let _ = line.paint(origin, line_h, TextAlign::Left, None, window, cx);
            }
        }

        // Cursor: a filled quad in the cursor colour, drawn last so it sits on top.
        if let Some(cursor) = self.snapshot.cursor
            && cursor.row < rows
            && cursor.col < cols
        {
            let origin = point(
                bounds.origin.x + cell_w * cursor.col as f32,
                bounds.origin.y + line_h * cursor.row as f32,
            );
            window.paint_quad(fill(
                Bounds {
                    origin,
                    size: size(cell_w, line_h),
                },
                to_hsla(self.palette.cursor),
            ));
        }
    }
}

/// Our palette stores `0xRRGGBB`; GPUI wants `Hsla`.
fn to_hsla(color: Rgb) -> Hsla {
    gpui::rgb(color.to_u32()).into()
}

/// Convenience for callers that want the pixel geometry a window implies.
#[must_use]
pub fn grid_size_for(
    bounds: Bounds<Pixels>,
    window: &Window,
    font: &Font,
    font_size: Pixels,
) -> (usize, usize) {
    let font_id = window.text_system().resolve_font(font);
    let cell_w = window
        .text_system()
        .advance(font_id, font_size, 'M')
        .map_or(px(f32::from(font_size) * 0.6), |s| s.width)
        .max(px(1.0));
    let line_h = px(f32::from(font_size) * LINE_HEIGHT_RATIO);
    let cols = (f32::from(bounds.size.width) / f32::from(cell_w))
        .floor()
        .max(1.0) as usize;
    let rows = (f32::from(bounds.size.height) / f32::from(line_h))
        .floor()
        .max(1.0) as usize;
    (cols, rows)
}

/// Re-export so downstream crates pin one GPUI version (see `Cargo.toml`).
pub use gpui;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_colours_reach_gpui_intact() {
        let h = to_hsla(Rgb::new(0x28, 0x2c, 0x34));
        let rgba: gpui::Rgba = h.into();
        // Rgba stores channels as f32 in 0.0..=1.0.
        assert!((rgba.r - 0x28 as f32 / 255.0).abs() < 0.01, "red channel");
        assert!((rgba.g - 0x2c as f32 / 255.0).abs() < 0.01, "green channel");
        assert!((rgba.b - 0x34 as f32 / 255.0).abs() < 0.01, "blue channel");
    }
}
