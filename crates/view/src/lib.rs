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

/// Publishes the grid size the element actually got laid out at.
///
/// The entity that owns the emulator cannot know the pixel bounds of an element
/// until layout runs, and layout runs *after* `render()`. So the element writes the
/// resulting grid size here, and the owner picks it up on its next tick (a few
/// milliseconds later) and resizes the emulator and the pty.
#[derive(Debug, Clone, Default)]
pub struct LayoutWatcher(Arc<std::sync::Mutex<Option<(usize, usize)>>>);

impl LayoutWatcher {
    /// New watcher with no size recorded yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Take the latest grid size, clearing it. `None` when nothing changed.
    #[must_use]
    pub fn take(&self) -> Option<(usize, usize)> {
        self.0.lock().ok().and_then(|mut g| g.take())
    }

    fn publish(&self, size: (usize, usize)) {
        if let Ok(mut guard) = self.0.lock()
            && *guard != Some(size)
        {
            *guard = Some(size);
        }
    }
}

/// Paint-path counters and geometry, printed every [`STATS_EVERY`] frames when
/// `ASPI_STATS=1`.
///
/// This exists because the M1 go/no-go decision is a measurement, not an opinion —
/// and because a geometry bug is invisible without the numbers.
#[derive(Debug, Default)]
pub struct PaintStats {
    pub frames: u64,
    pub runs: u64,
    pub cells: u64,
    /// Nanoseconds spent shaping runs.
    pub shape_ns: u64,
    /// Nanoseconds spent in `paint()` overall.
    pub paint_ns: u64,
    pub cols: usize,
    pub rows: usize,
    pub cell_w: f32,
    pub cell_h: f32,
    pub bounds_w: f32,
    pub bounds_h: f32,
}

impl PaintStats {
    fn report(&self) {
        if self.frames == 0 {
            return;
        }
        let f = self.frames as f64;
        eprintln!(
            "aspi-k stats: {:.2} ms/paint | {:.2} ms shaping | {:.0} runs/frame | {:.0} cells/frame",
            self.paint_ns as f64 / f / 1e6,
            self.shape_ns as f64 / f / 1e6,
            self.runs as f64 / f,
            self.cells as f64 / f,
        );
        eprintln!(
            "aspi-k geometry: grid {}x{} | cell {:.2}x{:.2} | bounds {:.0}x{:.0} | grid covers {:.0}x{:.0}",
            self.cols,
            self.rows,
            self.cell_w,
            self.cell_h,
            self.bounds_w,
            self.bounds_h,
            self.cell_w * self.cols as f32,
            self.cell_h * self.rows as f32,
        );
    }
}

/// Frames between `PaintStats` lines.
pub const STATS_EVERY: u64 = 120;

/// A shaped line, keyed by everything that can change its glyphs.
///
/// Shaping measured at ~52 µs per run, and a colour-heavy frame has ~100 runs, so
/// without this the frame is dominated by re-shaping text that has not changed since
/// the last frame — which, for a static screen, is *all* of it.
#[derive(Debug)]
struct RunKey {
    text: String,
    font_size_bits: u32,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    color_bits: u32,
}

impl RunKey {
    fn new(text: &str, style: &CellStyle, font_size: Pixels) -> Self {
        Self {
            text: text.to_owned(),
            font_size_bits: f32::from(font_size).to_bits(),
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            strikethrough: style.strikethrough,
            color_bits: style.fg.to_u32(),
        }
    }
}

impl PartialEq for RunKey {
    fn eq(&self, other: &Self) -> bool {
        self.font_size_bits == other.font_size_bits
            && self.bold == other.bold
            && self.italic == other.italic
            && self.underline == other.underline
            && self.strikethrough == other.strikethrough
            && self.color_bits == other.color_bits
            && self.text == other.text
    }
}

impl Eq for RunKey {}

impl std::hash::Hash for RunKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.text.hash(state);
        self.font_size_bits.hash(state);
        self.bold.hash(state);
        self.italic.hash(state);
        self.underline.hash(state);
        self.strikethrough.hash(state);
        self.color_bits.hash(state);
    }
}

/// Shared shaped-line cache. Lives outside the element because elements are
/// rebuilt every frame, and a cache that dies with the frame is not a cache.
#[derive(Debug, Clone, Default)]
pub struct ShapedCache(Arc<std::sync::Mutex<ShapedLines>>);

#[derive(Debug, Default)]
struct ShapedLines {
    map: std::collections::HashMap<RunKey, Arc<gpui::ShapedLine>>,
    hits: u64,
    misses: u64,
}

/// Beyond this, drop everything. Scrollback-heavy sessions would otherwise grow the
/// cache without bound; a full clear is cheap compared to tracking LRU order.
const CACHE_CAPACITY: usize = 4096;

impl ShapedCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lookup(&self, key: &RunKey) -> Option<Arc<gpui::ShapedLine>> {
        let mut guard = self.0.lock().ok()?;
        let found = guard.map.get(key).cloned();
        if found.is_some() {
            guard.hits += 1;
        } else {
            guard.misses += 1;
        }
        found
    }

    fn store(&self, key: RunKey, line: Arc<gpui::ShapedLine>) {
        if let Ok(mut guard) = self.0.lock() {
            if guard.map.len() >= CACHE_CAPACITY {
                guard.map.clear();
            }
            guard.map.insert(key, line);
        }
    }

    fn hit_rate(&self) -> (u64, u64) {
        self.0.lock().map(|g| (g.hits, g.misses)).unwrap_or((0, 0))
    }
}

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
    layout: LayoutWatcher,
    cache: ShapedCache,
    stats: Arc<std::sync::Mutex<PaintStats>>,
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
            layout: LayoutWatcher::new(),
            cache: ShapedCache::new(),
            stats: Arc::new(std::sync::Mutex::new(PaintStats::default())),
        }
    }

    /// Share a layout watcher so the owner learns the grid size the element got.
    #[must_use]
    pub fn on_layout(mut self, watcher: LayoutWatcher) -> Self {
        self.layout = watcher;
        self
    }

    /// Share a shaped-line cache across frames.
    #[must_use]
    pub fn with_cache(mut self, cache: ShapedCache) -> Self {
        self.cache = cache;
        self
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

    /// Cell size in pixels.
    ///
    /// Measured by **shaping** a probe string and dividing, rather than by asking
    /// the text system for a single glyph's advance. Those two numbers can disagree
    /// (different rounding, different code path), and when they do every glyph is
    /// still drawn at the shaped advance while every run is *positioned* at the
    /// other one — which shows up as text spreading apart across a row. Deriving
    /// both from the same shaper makes that class of bug impossible.
    ///
    /// Costs one shape per call; called once per `prepaint`, not per cell.
    fn cell_size(&self, window: &Window) -> (Pixels, Pixels) {
        const PROBE: &str = "MMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMM"; // 32 cells
        let run = TextRun {
            len: PROBE.len(),
            font: self.font.clone(),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(PROBE.into(), self.font_size, &[run], None);
        let width = px(f32::from(line.width()) / 32.0);
        (width, px(f32::from(self.font_size) * LINE_HEIGHT_RATIO))
    }

    /// Number of grid cells that fit in `bounds`.
    fn grid_size(&self, window: &Window, bounds: Bounds<Pixels>) -> (usize, usize) {
        let (cell_w, line_h) = self.cell_size(window);
        let cols = (f32::from(bounds.size.width) / f32::from(cell_w))
            .floor()
            .max(1.0) as usize;
        let rows = (f32::from(bounds.size.height) / f32::from(line_h))
            .floor()
            .max(1.0) as usize;
        (cols, rows)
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
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        // Layout is the only place we know the real pixel size, so derive the grid
        // size here and publish it for the owner to act on.
        let (cols, rows) = self.grid_size(window, bounds);
        self.layout.publish((cols, rows));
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
        let paint_start = std::time::Instant::now();
        let mut runs: u64 = 0;
        let mut cells: u64 = 0;
        let mut shape_ns: u64 = 0;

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

                runs += 1;
                cells += (col - start) as u64;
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
                // Shaping is the single most expensive thing in the frame, and on a
                // static screen it recomputes identical glyphs every frame. Look it up.
                let key = RunKey::new(&text, &style, self.font_size);
                let shaped = match self.cache.lookup(&key) {
                    Some(hit) => hit,
                    None => {
                        let shape_start = std::time::Instant::now();
                        let line = window.text_system().shape_line(
                            text.into(),
                            self.font_size,
                            &[run],
                            Some(run_w),
                        );
                        shape_ns += shape_start.elapsed().as_nanos() as u64;
                        let arc = Arc::new(line);
                        self.cache.store(key, arc.clone());
                        arc
                    }
                };
                let _ = shaped.paint(origin, line_h, TextAlign::Left, None, window, cx);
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

        // M1 exists to answer one question: is this fast enough? Report it.
        if std::env::var_os("ASPI_STATS").is_some()
            && let Ok(mut stats) = self.stats.lock()
        {
            stats.frames += 1;
            stats.runs += runs;
            stats.cells += cells;
            stats.shape_ns += shape_ns;
            stats.paint_ns += paint_start.elapsed().as_nanos() as u64;
            stats.cols = cols;
            stats.rows = rows;
            stats.cell_w = f32::from(cell_w);
            stats.cell_h = f32::from(line_h);
            stats.bounds_w = f32::from(bounds.size.width);
            stats.bounds_h = f32::from(bounds.size.height);
            // `ASPI_STATS=n` sets the reporting interval; `ASPI_STATS=1` prints every
            // frame, which is what you want when you need geometry on the first paint.
            let interval = std::env::var("ASPI_STATS")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|n| *n > 0)
                .unwrap_or(STATS_EVERY);
            if stats.frames >= interval {
                stats.report();
                let (hits, misses) = self.cache.hit_rate();
                if hits + misses > 0 {
                    eprintln!(
                        "aspi-k cache: {hits} hits / {misses} misses ({:.0}% hit)",
                        100.0 * hits as f64 / (hits + misses) as f64
                    );
                }
                *stats = PaintStats::default();
            }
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
