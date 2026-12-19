// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GPUI terminal view: layout, painting, cursor.
//!
//! This is the only place where the emulator (`aspi-k-vt`) and the UI toolkit
//! (`gpui`) meet (`ARCHITECTURE.md` rule R1, §5.1).
//!
//! # One shaped line per row
//!
//! An earlier version painted each style **run** as its own shaped line and
//! positioned it at `x = col × cell_w`. That is structurally fragile: the row's
//! alignment then depends on our `cell_w` agreeing with the shaper's internal glyph
//! advances to the sub-pixel. They disagree, and the visible symptoms were runs
//! drifting right across a row (gaps) or compressing into the previous run
//! (overlap).
//!
//! So we no longer do per-run arithmetic. Each row is shaped **once**, as a single
//! line carrying one [`TextRun`] per style segment, with `force_width` equal to
//! `cols × cell_w`. The shaper lays the whole row out contiguously, which makes
//! intra-row drift impossible by construction rather than by tuning.
//!
//! Backgrounds are still quads (one per run whose background differs from the
//! palette), painted before the text.
//!
//! # What is deliberately missing
//!
//! Mouse handling, selection, blinking cursor, and keyboard input (input lands in
//! the app, not here).

#![forbid(unsafe_code)]

use std::sync::Arc;

use aspi_k_vt::{CursorShape, Damage, Palette, Rgb, Snapshot, Style as CellStyle};
use gpui::{
    App, Bounds, CursorStyle, Element, ElementId, Font, FontFeatures, FontStyle, FontWeight,
    GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, Pixels,
    ResizeEdge, StrikethroughStyle, Style, TextAlign, TextRun, UnderlineStyle, Window, fill, point,
    px, relative, size,
};

/// Font size in logical pixels. M3 makes this configurable.
pub const DEFAULT_FONT_SIZE: f32 = 14.0;

/// Extra vertical space per row, as a multiple of the font size. Below ~1.2
/// descenders collide with the next row.
const LINE_HEIGHT_RATIO: f32 = 1.32;

/// Cells in the shaping probe used to measure one cell's advance.
const PROBE_CELLS: usize = 32;

/// The cursor that advertises a resize direction.
fn cursor_for(edge: Option<ResizeEdge>, pointer: CursorStyle) -> CursorStyle {
    match edge {
        Some(ResizeEdge::Top | ResizeEdge::Bottom) => CursorStyle::ResizeUpDown,
        Some(ResizeEdge::Left | ResizeEdge::Right) => CursorStyle::ResizeLeftRight,
        Some(ResizeEdge::TopLeft | ResizeEdge::BottomRight) => CursorStyle::ResizeUpLeftDownRight,
        Some(ResizeEdge::TopRight | ResizeEdge::BottomLeft) => CursorStyle::ResizeUpRightDownLeft,
        None => pointer,
    }
}

/// Width of the invisible resize border, in logical pixels.
pub const RESIZE_MARGIN: f32 = 8.0;

/// Which window edge the pointer is within `margin` px of, if any.
///
/// GNOME does not implement `xdg-decoration` and GPUI never draws client-side
/// decorations, so the compositor provides neither a titlebar nor a resize border.
/// We supply both ourselves.
#[must_use]
pub fn edge_at(
    position: gpui::Point<Pixels>,
    size: gpui::Size<Pixels>,
    margin: f32,
) -> Option<ResizeEdge> {
    let x = f32::from(position.x);
    let y = f32::from(position.y);
    let w = f32::from(size.width);
    let h = f32::from(size.height);

    let left = x < margin;
    let right = x > w - margin;
    let top = y < margin;
    let bottom = y > h - margin;

    Some(match (top, bottom, left, right) {
        (true, _, true, _) => ResizeEdge::TopLeft,
        (true, _, _, true) => ResizeEdge::TopRight,
        (_, true, true, _) => ResizeEdge::BottomLeft,
        (_, true, _, true) => ResizeEdge::BottomRight,
        (true, _, _, _) => ResizeEdge::Top,
        (_, true, _, _) => ResizeEdge::Bottom,
        (_, _, true, _) => ResizeEdge::Left,
        (_, _, _, true) => ResizeEdge::Right,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Row geometry — pure, and unit-tested without a GPU
// ---------------------------------------------------------------------------

/// A maximal horizontal span of one row sharing a single [`CellStyle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowRun {
    /// First cell of the run, zero-based.
    pub start_col: usize,
    /// Number of cells the run covers (wide glyphs count 2).
    pub cols: usize,
    /// Style shared by every cell in the run.
    pub style: CellStyle,
}

/// Split `row` into runs of identical style.
///
/// This is the whole of the row's horizontal geometry: runs tile `0..cols`
/// contiguously and are painted in order, so there is no per-run x arithmetic
/// anywhere. Tested in [`tests`].
#[must_use]
pub fn row_runs(snapshot: &Snapshot, row: usize) -> Vec<RowRun> {
    let mut runs: Vec<RowRun> = Vec::new();
    if row >= snapshot.rows {
        return runs;
    }

    for col in 0..snapshot.cols {
        let Some(cell) = snapshot.cell(row, col) else {
            break;
        };
        match runs.last_mut() {
            Some(run) if run.style == cell.style => run.cols += 1,
            _ => runs.push(RowRun {
                start_col: col,
                cols: 1,
                style: cell.style,
            }),
        }
    }
    runs
}

// ---------------------------------------------------------------------------
// Shaped-line cache
// ---------------------------------------------------------------------------

/// Everything that can change a row's shaped output.
///
/// Deliberately *not* just the row index: a row's content changes constantly, and
/// keying by index would hand back stale glyphs.
#[derive(Debug, PartialEq, Eq, Hash)]
struct RowKey {
    text: String,
    /// `(byte length, fg, bold, italic, underline, strike, family)` per run.
    runs: Vec<(usize, u32, bool, bool, bool, bool, String)>,
    font_size_bits: u32,
    ligatures: bool,
    features: Vec<(String, u32)>,
}

impl RowKey {
    fn new(
        text: &str,
        runs: &[TextRun],
        font_size: Pixels,
        ligatures: bool,
        features: &[(String, u32)],
    ) -> Self {
        Self {
            text: text.to_owned(),
            runs: runs
                .iter()
                .map(|r| {
                    (
                        r.len,
                        to_u32(r.color),
                        r.font.weight == FontWeight::BOLD,
                        r.font.style == FontStyle::Italic,
                        r.underline.is_some(),
                        r.strikethrough.is_some(),
                        r.font.family.to_string(),
                    )
                })
                .collect(),
            font_size_bits: f32::from(font_size).to_bits(),
            ligatures,
            features: features.to_vec(),
        }
    }
}

/// Shared shaped-line cache. Lives outside the element because elements are rebuilt
/// every frame, and a cache that dies with the frame is not a cache.
#[derive(Debug, Clone, Default)]
pub struct ShapedCache(Arc<std::sync::Mutex<ShapedLines>>);

#[derive(Debug, Default)]
struct ShapedLines {
    map: std::collections::HashMap<RowKey, Arc<gpui::ShapedLine>>,
    hits: u64,
    misses: u64,
}

/// Beyond this, drop everything. Tracking LRU order is not worth the complexity.
const CACHE_CAPACITY: usize = 2048;

impl ShapedCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lookup(&self, key: &RowKey) -> Option<Arc<gpui::ShapedLine>> {
        let mut guard = self.0.lock().ok()?;
        let found = guard.map.get(key).cloned();
        if found.is_some() {
            guard.hits += 1;
        } else {
            guard.misses += 1;
        }
        found
    }

    fn store(&self, key: RowKey, line: Arc<gpui::ShapedLine>) {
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

// ---------------------------------------------------------------------------
// Dirty-row cache
// ---------------------------------------------------------------------------

/// A maximal span of one row with the same style and symbol-map family.
#[derive(Debug, Clone)]
struct RowSegment {
    start_col: usize,
    cols: usize,
    style: CellStyle,
    symbol_family: Option<gpui::SharedString>,
}

/// One prepared run: background metadata plus the shaped line (if it has ink).
#[derive(Debug, Clone)]
struct PreparedRun {
    start_col: usize,
    cols: usize,
    style: CellStyle,
    shaped: Option<Arc<gpui::ShapedLine>>,
    inked_cells: u64,
}

/// A row's prepared runs, reusable until the row is damaged.
#[derive(Debug, Clone, Default)]
struct PreparedRow {
    runs: Vec<PreparedRun>,
}

#[derive(Debug, Default)]
struct RowCacheState {
    config_key: String,
    cols: usize,
    rows: usize,
    entries: Vec<Option<Arc<PreparedRow>>>,
}

/// Per-row render cache shared with the element, like [`ShapedCache`].
///
/// The app invalidates only rows named by [`Damage`] when the snapshot updates;
/// the view rebuilds just those rows and reuses the prepared runs for the rest.
#[derive(Debug, Clone, Default)]
pub struct RowCache(Arc<std::sync::Mutex<RowCacheState>>);

impl RowCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop the rows marked by emulator damage.
    pub fn invalidate(&self, damage: &Damage) {
        let Ok(mut guard) = self.0.lock() else {
            return;
        };
        if damage.full {
            guard.entries.clear();
            return;
        }
        for dirty in &damage.rows {
            if let Some(slot) = guard.entries.get_mut(dirty.row) {
                *slot = None;
            }
        }
    }

    /// Drop every prepared row (palette/font/layout changes).
    pub fn clear(&self) {
        if let Ok(mut guard) = self.0.lock() {
            guard.entries.clear();
        }
    }

    fn ensure(&self, config_key: &str, cols: usize, rows: usize) {
        if let Ok(mut guard) = self.0.lock() {
            if guard.config_key != config_key || guard.cols != cols || guard.rows != rows {
                guard.config_key = config_key.to_string();
                guard.cols = cols;
                guard.rows = rows;
                let old = std::mem::take(&mut guard.entries);
                guard.entries = vec![None; rows];
                // If only the config changed (same shape), preserve nothing.
                let _ = old;
            } else if guard.entries.len() != rows {
                guard.entries.resize(rows, None);
            }
        }
    }

    fn get(&self, row: usize) -> Option<Arc<PreparedRow>> {
        self.0
            .lock()
            .ok()
            .and_then(|guard| guard.entries.get(row).cloned().flatten())
    }

    fn put(&self, row: usize, prepared: Arc<PreparedRow>) {
        if let Ok(mut guard) = self.0.lock()
            && row < guard.entries.len()
        {
            guard.entries[row] = Some(prepared);
        }
    }
}

// ---------------------------------------------------------------------------
// Layout publication & stats
// ---------------------------------------------------------------------------

/// Where the grid is on screen, for turning a pointer position into a cell.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GridGeometry {
    pub origin_x: f32,
    pub origin_y: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub cols: usize,
    pub rows: usize,
    /// Size of the element bounds in pixels.
    pub width: f32,
    pub height: f32,
}

impl GridGeometry {
    /// The `(row, col)` under a window-space point, clamped to the grid.
    #[must_use]
    pub fn cell_at(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        if self.cols == 0 || self.rows == 0 || self.cell_w <= 0.0 || self.cell_h <= 0.0 {
            return None;
        }
        let col = ((x - self.origin_x) / self.cell_w).floor();
        let row = ((y - self.origin_y) / self.cell_h).floor();
        if col < 0.0 || row < 0.0 {
            return None;
        }
        let col = (col as usize).min(self.cols - 1);
        let row = (row as usize).min(self.rows - 1);
        Some((row, col))
    }
}

/// Publishes the grid size the element actually got laid out at.
///
/// The entity that owns the emulator cannot know an element's pixel bounds until
/// layout runs, and layout runs *after* `render()`. So the element writes the grid
/// size here and the owner picks it up on its next tick.
#[derive(Debug, Clone, Default)]
pub struct LayoutWatcher(Arc<std::sync::Mutex<WatcherState>>);

#[derive(Debug, Default)]
struct WatcherState {
    /// Grid size waiting to be picked up by the owner.
    pending: Option<(usize, usize)>,
    /// Last value published, so an unchanged layout is not republished forever
    /// (the owner clears `pending` on every read).
    last: Option<(usize, usize)>,
    /// Latest geometry, read by the owner for mouse hit-testing.
    geometry: Option<GridGeometry>,
}

impl LayoutWatcher {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Take the latest grid size, clearing it. `None` when nothing changed.
    #[must_use]
    pub fn take(&self) -> Option<(usize, usize)> {
        self.0.lock().ok().and_then(|mut g| g.pending.take())
    }

    /// Latest grid geometry, for pointer hit-testing.
    #[must_use]
    pub fn geometry(&self) -> Option<GridGeometry> {
        self.0.lock().ok().and_then(|g| g.geometry)
    }

    fn publish(
        &self,
        grid: (usize, usize),
        cell: (f32, f32),
        bounds: (f32, f32),
        origin: (f32, f32),
    ) {
        if let Ok(mut guard) = self.0.lock() {
            guard.geometry = Some(GridGeometry {
                origin_x: origin.0,
                origin_y: origin.1,
                cell_w: cell.0,
                cell_h: cell.1,
                cols: grid.0,
                rows: grid.1,
                width: bounds.0,
                height: bounds.1,
            });
            if guard.last == Some(grid) {
                return; // unchanged layout: nothing for the owner to do
            }
            guard.last = Some(grid);
            guard.pending = Some(grid);
            if std::env::var_os("ASPI_DUMP").is_some() {
                eprintln!(
                    "aspi-k dump: grid {}x{} | cell {:.3}x{:.3} | bounds {:.1}x{:.1} | \
                     grid covers {:.1}x{:.1}",
                    grid.0,
                    grid.1,
                    cell.0,
                    cell.1,
                    bounds.0,
                    bounds.1,
                    cell.0 * grid.0 as f32,
                    cell.1 * grid.1 as f32,
                );
            }
        }
    }
}

/// Paint-path counters and geometry, printed every `ASPI_STATS` frames.
#[derive(Debug, Default)]
pub struct PaintStats {
    pub frames: u64,
    pub rows_built: u64,
    pub runs: u64,
    pub cells: u64,
    pub shape_ns: u64,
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
            "aspi-k stats: {:.2} ms/paint | {:.2} ms shaping | {:.0} runs/frame | {:.0} cells/frame | {:.1} rows rebuilt/frame",
            self.paint_ns as f64 / f / 1e6,
            self.shape_ns as f64 / f / 1e6,
            self.runs as f64 / f,
            self.cells as f64 / f,
            self.rows_built as f64 / f,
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

/// Frames between `PaintStats` lines when `ASPI_STATS` is set without a number.
pub const STATS_EVERY: u64 = 120;

// ---------------------------------------------------------------------------
// The element
// ---------------------------------------------------------------------------

/// A terminal grid, ready to paint.
///
/// Holds an [`Arc<Snapshot>`] so the grid copy happens once per *change*, not once
/// per frame (`ARCHITECTURE.md` rule R5).
pub struct TerminalView {
    snapshot: Arc<Snapshot>,
    /// Stable element/a11y id; set by the app per pane.
    element_id: Option<ElementId>,
    palette: Palette,
    font: Font,
    /// Per-style family overrides (bold, italic, bold+italic).
    bold_family: Option<gpui::SharedString>,
    italic_family: Option<gpui::SharedString>,
    bold_italic_family: Option<gpui::SharedString>,
    /// Unicode-range -> family overrides for symbol/powerline glyphs.
    symbol_map: Vec<(std::ops::RangeInclusive<u32>, gpui::SharedString)>,
    font_size: Pixels,
    ligatures: bool,
    transparent_background: bool,
    layout: LayoutWatcher,
    cache: ShapedCache,
    row_cache: RowCache,
    stats: Arc<std::sync::Mutex<PaintStats>>,
    /// Blink phase. The app toggles this on a timer.
    show_cursor: bool,
    /// Search hits to highlight, in viewport coordinates.
    highlights: Vec<((usize, usize), (usize, usize))>,
    /// Base pointer cursor when not over a resize edge (IBeam unless OSC 22 set one).
    pointer_cursor: CursorStyle,
}

impl std::fmt::Debug for TerminalView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalView")
            .field("grid", &(self.snapshot.cols, self.snapshot.rows))
            .field("font_size", &self.font_size)
            .finish_non_exhaustive()
    }
}

impl TerminalView {
    /// Build a view for `snapshot`, drawn with `palette`.
    #[must_use]
    pub fn new(snapshot: Arc<Snapshot>, palette: Palette) -> Self {
        Self {
            snapshot,
            element_id: None,
            palette,
            font: Font {
                family: "DejaVu Sans Mono".into(),
                ..Font::default()
            },
            bold_family: None,
            italic_family: None,
            bold_italic_family: None,
            symbol_map: Vec::new(),
            font_size: px(DEFAULT_FONT_SIZE),
            ligatures: true,
            transparent_background: false,
            layout: LayoutWatcher::new(),
            cache: ShapedCache::new(),
            row_cache: RowCache::new(),
            stats: Arc::new(std::sync::Mutex::new(PaintStats::default())),
            show_cursor: true,
            highlights: Vec::new(),
            pointer_cursor: CursorStyle::IBeam,
        }
    }

    /// Highlight these spans (e.g. search hits).
    #[must_use]
    pub fn highlights(mut self, spans: Vec<((usize, usize), (usize, usize))>) -> Self {
        self.highlights = spans;
        self
    }

    /// Base cursor style (OSC 22 pointer shape); resize edges override it.
    #[must_use]
    pub fn pointer_cursor(mut self, cursor: CursorStyle) -> Self {
        self.pointer_cursor = cursor;
        self
    }

    /// Blink phase: `false` hides the cursor for this frame.
    #[must_use]
    pub fn show_cursor(mut self, show: bool) -> Self {
        self.show_cursor = show;
        self
    }

    /// Override the font family (M3 replaces this with real font config).
    #[must_use]
    pub fn font_family(mut self, family: impl Into<gpui::SharedString>) -> Self {
        self.font.family = family.into();
        self
    }

    /// Optional per-style family overrides: bold, italic, bold+italic. `None`
    /// or empty falls back to the primary family (bold-italic falls back to the
    /// corresponding bold/italic family first).
    #[must_use]
    pub fn font_style_families(
        mut self,
        bold: Option<String>,
        italic: Option<String>,
        bold_italic: Option<String>,
    ) -> Self {
        let convert = |name: Option<String>| {
            name.filter(|value| !value.trim().is_empty())
                .map(gpui::SharedString::from)
        };
        self.bold_family = convert(bold);
        self.italic_family = convert(italic);
        self.bold_italic_family = convert(bold_italic);
        self
    }

    /// Unicode-range -> font-family overrides (kitty-style symbol maps). The
    /// first matching range wins; unmatched glyphs use the normal style family.
    #[must_use]
    pub fn symbol_map(mut self, entries: Vec<(std::ops::RangeInclusive<u32>, String)>) -> Self {
        self.symbol_map = entries
            .into_iter()
            .filter(|(_, family)| !family.trim().is_empty())
            .map(|(range, family)| (range, gpui::SharedString::from(family)))
            .collect();
        self
    }

    /// Override the font size.
    #[must_use]
    pub fn font_size(mut self, size: Pixels) -> Self {
        self.font_size = size;
        self
    }

    /// Skip painting the full-grid background quad so a translucent window
    /// backdrop (palette background with alpha) shows through.
    #[must_use]
    pub fn transparent_background(mut self, transparent: bool) -> Self {
        self.transparent_background = transparent;
        self
    }

    /// Enable or disable OpenType ligatures/contextual alternates (`calt`).
    #[must_use]
    pub fn ligatures(mut self, enabled: bool) -> Self {
        self.ligatures = enabled;
        self.font.features = if enabled {
            FontFeatures::default()
        } else {
            FontFeatures::disable_ligatures()
        };
        self
    }

    /// Apply extra OpenType feature overrides, respecting the `ligatures` toggle
    /// (`calt=0` is forced when ligatures are disabled).
    #[must_use]
    pub fn font_feature_list(mut self, mut features: Vec<(String, u32)>) -> Self {
        if !self.ligatures {
            features.retain(|(tag, _)| tag != "calt");
            features.push(("calt".to_string(), 0));
        }
        self.font.features = if features.is_empty() {
            FontFeatures::default()
        } else {
            FontFeatures(std::sync::Arc::new(features))
        };
        self
    }

    /// Families to shape for glyphs missing from the primary family, in order.
    #[must_use]
    pub fn font_fallbacks(mut self, fallbacks: Vec<String>) -> Self {
        self.font.fallbacks = if fallbacks.is_empty() {
            None
        } else {
            Some(gpui::FontFallbacks::from_fonts(fallbacks))
        };
        self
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

    /// Share the dirty-row render cache with the entity that owns the emulator.
    #[must_use]
    pub fn with_row_cache(mut self, cache: RowCache) -> Self {
        self.row_cache = cache;
        self
    }

    /// Stable element id (also required for the terminal to appear in the
    /// accessibility tree).
    #[must_use]
    pub fn element_id(mut self, id: impl Into<gpui::SharedString>) -> Self {
        self.element_id = Some(ElementId::Name(id.into()));
        self
    }

    fn symbol_family_for_char(&self, ch: char) -> Option<&gpui::SharedString> {
        let code = u32::from(ch);
        self.symbol_map
            .iter()
            .find(|(range, _)| range.contains(&code))
            .map(|(_, family)| family)
    }

    /// Split a row first by style then by symbol-map family. Runs keep covering
    /// the full row with no gaps, just like `row_runs`.
    fn row_segments(&self, row: usize) -> Vec<RowSegment> {
        let mut segments = Vec::new();
        for run in row_runs(&self.snapshot, row) {
            let end = run.start_col + run.cols;
            let mut start = run.start_col;
            let mut family: Option<Option<gpui::SharedString>> = None;
            for col in run.start_col..end {
                let cell_family = self
                    .snapshot
                    .cell(row, col)
                    .and_then(|cell| self.symbol_family_for_char(cell.ch))
                    .cloned();
                match &family {
                    None => family = Some(cell_family),
                    Some(current) if *current != cell_family => {
                        if let Some(current) = family.take() {
                            segments.push(RowSegment {
                                start_col: start,
                                cols: col - start,
                                style: run.style,
                                symbol_family: current,
                            });
                        }
                        start = col;
                        family = Some(cell_family);
                    }
                    _ => {}
                }
            }
            if let Some(current) = family
                && start < end
            {
                segments.push(RowSegment {
                    start_col: start,
                    cols: end - start,
                    style: run.style,
                    symbol_family: current,
                });
            }
        }
        segments
    }

    /// Prepare one row's runs and shaped lines, using the shared shaped-line cache.
    fn prepare_row(
        &self,
        row: usize,
        cell_w: Pixels,
        window: &mut Window,
        cache: &ShapedCache,
        shape_ns: &mut u64,
    ) -> PreparedRow {
        let runs = self.row_segments(row);
        let mut prepared = Vec::with_capacity(runs.len());
        for (i, run) in runs.iter().enumerate() {
            let mut text = String::with_capacity(run.cols);
            let mut zero_width_chars = 0_usize;
            for col in run.start_col..run.start_col + run.cols {
                if let Some(cell) = self.snapshot.cell(row, col) {
                    text.push(cell.ch);
                    if let Some(zero_width) = &cell.zero_width {
                        zero_width_chars += zero_width.chars().count();
                        text.push_str(zero_width);
                    }
                }
            }
            let ink_len = text.trim_end_matches(' ').len();
            if ink_len == 0 {
                prepared.push(PreparedRun {
                    start_col: run.start_col,
                    cols: run.cols,
                    style: run.style,
                    shaped: None,
                    inked_cells: 0,
                });
                continue;
            }
            text.truncate(ink_len);
            let mut font = self.run_font(&run.style);
            if let Some(family) = &run.symbol_family {
                font.family = family.clone();
            }
            let text_run = TextRun {
                len: text.len(),
                font,
                color: to_hsla(run.style.fg),
                background_color: None,
                underline: run.style.underline.then_some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(to_hsla(run.style.fg)),
                    wavy: false,
                }),
                strikethrough: run.style.strikethrough.then_some(StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(to_hsla(run.style.fg)),
                }),
            };
            let inked_cells = text.chars().count().saturating_sub(zero_width_chars) as u64;
            let key = RowKey::new(
                &text,
                std::slice::from_ref(&text_run),
                self.font_size,
                self.ligatures,
                self.font.features.tag_value_list(),
            );
            let shaped = match cache.lookup(&key) {
                Some(hit) => hit,
                None => {
                    let shape_start = std::time::Instant::now();
                    let line = window.text_system().shape_line(
                        text.clone().into(),
                        self.font_size,
                        std::slice::from_ref(&text_run),
                        None,
                    );
                    *shape_ns += shape_start.elapsed().as_nanos() as u64;
                    let arc = Arc::new(line);
                    cache.store(key, arc.clone());
                    arc
                }
            };
            if std::env::var_os("ASPI_DUMP").is_some() && row < 2 && i < 6 {
                let natural = f32::from(shaped.width());
                let expected = f32::from(cell_w) * run.cols as f32;
                eprintln!(
                    "aspi-k dump row {row} run {i}: x={:.2} cols={} text={:?} \
                     natural_w={:.3} expected_w={:.3} delta={:+.3}",
                    f32::from(cell_w) * run.start_col as f32,
                    run.cols,
                    text,
                    natural,
                    expected,
                    natural - expected,
                );
            }
            prepared.push(PreparedRun {
                start_col: run.start_col,
                cols: run.cols,
                style: run.style,
                shaped: Some(shaped),
                inked_cells,
            });
        }
        PreparedRow { runs: prepared }
    }

    /// Cell size in pixels, measured by **shaping** a probe string.
    ///
    /// Measured rather than asked-for: `advance('M')` and the shaper's own layout
    /// can disagree, and that disagreement is exactly what made text drift across a
    /// row. One shape per `prepaint`, not per cell.
    fn cell_size(&self, window: &Window) -> (Pixels, Pixels) {
        let probe: String = "M".repeat(PROBE_CELLS);
        let run = TextRun {
            len: probe.len(),
            font: self.font.clone(),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(probe.into(), self.font_size, &[run], None);
        let width = px(f32::from(line.width()) / PROBE_CELLS as f32);
        (width, px(f32::from(self.font_size) * LINE_HEIGHT_RATIO))
    }

    /// Number of grid cells that fit in `bounds`.
    fn grid_size(
        &self,
        window: &Window,
        bounds: Bounds<Pixels>,
    ) -> (usize, usize, (Pixels, Pixels)) {
        let (cell_w, line_h) = self.cell_size(window);
        let cols = (f32::from(bounds.size.width) / f32::from(cell_w))
            .floor()
            .max(1.0) as usize;
        let rows = (f32::from(bounds.size.height) / f32::from(line_h))
            .floor()
            .max(1.0) as usize;
        (cols, rows, (cell_w, line_h))
    }

    /// The font for one run, with bold/italic and per-style family applied.
    fn run_font(&self, style: &CellStyle) -> Font {
        let family = match (style.bold, style.italic) {
            (true, true) => self
                .bold_italic_family
                .as_ref()
                .or(self.bold_family.as_ref())
                .or(self.italic_family.as_ref()),
            (true, false) => self.bold_family.as_ref(),
            (false, true) => self.italic_family.as_ref(),
            (false, false) => None,
        }
        .unwrap_or(&self.font.family);
        Font {
            family: family.clone(),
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
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        self.element_id.clone()
    }

    fn a11y_role(&self) -> Option<gpui::accesskit::Role> {
        self.element_id
            .as_ref()
            .map(|_| gpui::accesskit::Role::Terminal)
    }

    fn write_a11y_info(&self, node: &mut gpui::accesskit::Node) {
        node.set_label("Terminal");
        node.set_value(accessible_text(&self.snapshot));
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
        let (cols, rows, (cell_w, line_h)) = self.grid_size(window, bounds);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.layout.publish(
            (cols, rows),
            (f32::from(cell_w), f32::from(line_h)),
            (f32::from(bounds.size.width), f32::from(bounds.size.height)),
            (f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
        );
        hitbox
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let paint_start = std::time::Instant::now();
        let mut runs_drawn: u64 = 0;
        let mut cells: u64 = 0;
        let mut shape_ns: u64 = 0;

        let (cell_w, line_h) = self.cell_size(window);
        if !self.transparent_background {
            window.paint_quad(fill(bounds, to_hsla(self.palette.background)));
        }

        let cols = self.snapshot.cols;
        let rows = self.snapshot.rows;
        let symbol_key: String = self
            .symbol_map
            .iter()
            .map(|(range, family)| format!("{:x}-{:x}:{family}", range.start(), range.end()))
            .collect::<Vec<_>>()
            .join(",");
        let config_key = format!(
            "{}|{:?}|{}|{}|{:?}|{:?}|{:?}|{:?}|{}",
            self.font.family,
            self.font.fallbacks,
            f32::from(self.font_size).to_bits(),
            self.ligatures,
            self.font.features.tag_value_list(),
            self.bold_family,
            self.italic_family,
            self.bold_italic_family,
            symbol_key,
        );
        self.row_cache.ensure(&config_key, cols, rows);
        let mut rows_built: u64 = 0;

        for row in 0..rows {
            let prepared = match self.row_cache.get(row) {
                Some(prepared) => prepared,
                None => {
                    let prepared =
                        Arc::new(self.prepare_row(row, cell_w, window, &self.cache, &mut shape_ns));
                    self.row_cache.put(row, prepared.clone());
                    rows_built += 1;
                    prepared
                }
            };
            if prepared.runs.is_empty() {
                continue;
            }
            let y = bounds.origin.y + line_h * row as f32;

            for run in &prepared.runs {
                if run.style.bg != self.palette.background {
                    window.paint_quad(fill(
                        Bounds {
                            origin: point(bounds.origin.x + cell_w * run.start_col as f32, y),
                            size: size(cell_w * run.cols as f32, line_h),
                        },
                        to_hsla(run.style.bg),
                    ));
                }
                if let Some(shaped) = &run.shaped {
                    runs_drawn += 1;
                    cells += run.inked_cells;
                    let _ = shaped.paint(
                        point(bounds.origin.x + cell_w * run.start_col as f32, y),
                        line_h,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            }
        }

        // OSC 66 scaled text overlays. Base cells were hidden in the grid; draw
        // the text at the requested size/alignment in its reserved block.
        for block in &self.snapshot.sized_text {
            if block.row >= rows || block.col >= cols {
                continue;
            }
            let avail_w = cell_w * block.cols as f32;
            let avail_h = line_h * block.rows as f32;
            let x0 = bounds.origin.x + cell_w * block.col as f32;
            let y0 = bounds.origin.y + line_h * block.row as f32;
            if block.style.bg != self.palette.background {
                window.paint_quad(fill(
                    Bounds {
                        origin: point(x0, y0),
                        size: size(avail_w, avail_h),
                    },
                    to_hsla(block.style.bg),
                ));
            }
            let font = self.run_font(&block.style);
            let scaled_size = px(f32::from(self.font_size) * block.scale);
            let scaled_line_h = px(f32::from(scaled_size) * LINE_HEIGHT_RATIO);
            let text_run = TextRun {
                len: block.text.len(),
                font,
                color: to_hsla(block.style.fg),
                background_color: None,
                underline: block.style.underline.then_some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(to_hsla(block.style.fg)),
                    wavy: false,
                }),
                strikethrough: block.style.strikethrough.then_some(StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(to_hsla(block.style.fg)),
                }),
            };
            let shaped = window.text_system().shape_line(
                block.text.clone().into(),
                scaled_size,
                std::slice::from_ref(&text_run),
                None,
            );
            let natural_w = shaped.width();
            let dx = match block.h_align {
                1 => (avail_w - natural_w).max(px(0.0)),
                2 => ((avail_w - natural_w) / 2.0).max(px(0.0)),
                _ => px(0.0),
            };
            let dy = match block.v_align {
                1 => (avail_h - scaled_line_h).max(px(0.0)),
                2 => ((avail_h - scaled_line_h) / 2.0).max(px(0.0)),
                _ => px(0.0),
            };
            let _ = shaped.paint(
                point(x0 + dx, y0 + dy),
                scaled_line_h,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        // Show a resize cursor over the border so the grab area is discoverable.
        // `set_cursor_style` is paint-only (it panics when called during event
        // dispatch), so it is driven from the pointer's current position each frame.
        let pointer = window.mouse_position();
        let window_size = window.window_bounds().get_bounds().size;
        let cursor = cursor_for(
            edge_at(pointer, window_size, RESIZE_MARGIN),
            self.pointer_cursor,
        );
        window.set_cursor_style(cursor, prepaint);

        // Search hits: a muted yellow band, under the selection and the glyphs.
        for ((row, start_col), (_, end_col)) in &self.highlights {
            let span = (end_col + 1).saturating_sub(*start_col);
            if *row < rows && span > 0 {
                window.paint_quad(fill(
                    Bounds {
                        origin: point(
                            bounds.origin.x + cell_w * *start_col as f32,
                            bounds.origin.y + line_h * *row as f32,
                        ),
                        size: size(cell_w * span as f32, line_h),
                    },
                    to_hsla(Rgb::new(0x5c, 0x53, 0x13)),
                ));
            }
        }

        // Selection: a flat quad per selected span, under the glyphs.
        // OSC 8 hyperlinks: a thin underline under each visible link span.
        let underline_h = px(1.0);
        for link in &self.snapshot.links {
            if link.row >= rows || link.start >= link.end {
                continue;
            }
            let x = bounds.origin.x + cell_w * link.start as f32;
            let y = bounds.origin.y + line_h * (link.row + 1) as f32 - underline_h;
            window.paint_quad(fill(
                Bounds {
                    origin: point(x, y),
                    size: size(cell_w * (link.end - link.start) as f32, underline_h),
                },
                to_hsla(self.palette.foreground),
            ));
        }

        if let Some(((start_row, start_col), (end_row, end_col))) = self.snapshot.selection {
            for row in start_row..=end_row.min(rows.saturating_sub(1)) {
                let (from, to) = if start_row == end_row {
                    (start_col, end_col)
                } else if row == start_row {
                    (start_col, cols.saturating_sub(1))
                } else if row == end_row {
                    (0, end_col)
                } else {
                    (0, cols.saturating_sub(1))
                };
                let span = (to + 1).saturating_sub(from).min(cols.saturating_sub(from));
                if span == 0 {
                    continue;
                }
                window.paint_quad(fill(
                    Bounds {
                        origin: point(
                            bounds.origin.x + cell_w * from as f32,
                            bounds.origin.y + line_h * row as f32,
                        ),
                        size: size(cell_w * span as f32, line_h),
                    },
                    to_hsla(self.palette.selection),
                ));
            }
        }

        // Cursor last, so it sits above the glyphs.
        if let Some(cursor) = self.snapshot.cursor
            && cursor.visible
            && cursor.shape != CursorShape::Hidden
            && self.show_cursor
            && cursor.row < rows
            && cursor.col < cols
        {
            let origin = point(
                bounds.origin.x + cell_w * cursor.col as f32,
                bounds.origin.y + line_h * cursor.row as f32,
            );
            let color = to_hsla(self.palette.cursor);
            let thickness = px(2.0);

            match cursor.shape {
                CursorShape::Block | CursorShape::HollowBlock => {
                    window.paint_quad(fill(
                        Bounds {
                            origin,
                            size: size(cell_w, line_h),
                        },
                        color,
                    ));
                    // Re-draw the glyph in the background colour so the character
                    // under the block cursor stays readable.
                    if let Some(cell) = self.snapshot.cell(cursor.row, cursor.col)
                        && cell.ch != ' '
                    {
                        let mut text = String::new();
                        text.push(cell.ch);
                        let run = TextRun {
                            len: text.len(),
                            font: self.font.clone(),
                            color: to_hsla(self.palette.background),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let line = window.text_system().shape_line(
                            text.into(),
                            self.font_size,
                            &[run],
                            Some(cell_w),
                        );
                        let _ = line.paint(origin, line_h, TextAlign::Left, None, window, cx);
                    }
                }
                CursorShape::Bar => {
                    window.paint_quad(fill(
                        Bounds {
                            origin,
                            size: size(thickness, line_h),
                        },
                        color,
                    ));
                }
                CursorShape::Underline => {
                    window.paint_quad(fill(
                        Bounds {
                            origin: point(origin.x, origin.y + line_h - thickness),
                            size: size(cell_w, thickness),
                        },
                        color,
                    ));
                }
                CursorShape::Hidden => {}
            }
        }

        // Scrollbar: a thin track with a thumb sized by history / visible rows.
        if self.snapshot.history_size > 0 {
            let w = 6.0_f32;
            let left = f32::from(bounds.origin.x) + f32::from(bounds.size.width) - w;
            let top = f32::from(bounds.origin.y);
            let height = f32::from(bounds.size.height);
            let mut track = to_hsla(self.palette.foreground);
            track.a = 0.12;
            window.paint_quad(fill(
                Bounds {
                    origin: point(px(left), px(top)),
                    size: size(px(w), px(height)),
                },
                track,
            ));
            let total = (self.snapshot.rows + self.snapshot.history_size) as f32;
            let thumb_h = (height * self.snapshot.rows as f32 / total).max(16.0);
            let travel = (height - thumb_h).max(0.0);
            let frac = (self.snapshot.history_size - self.snapshot.display_offset) as f32
                / self.snapshot.history_size as f32;
            let mut thumb = to_hsla(self.palette.foreground);
            thumb.a = 0.45;
            window.paint_quad(fill(
                Bounds {
                    origin: point(px(left), px(top + travel * frac)),
                    size: size(px(w), px(thumb_h)),
                },
                thumb,
            ));
        }

        if std::env::var_os("ASPI_STATS").is_some()
            && let Ok(mut stats) = self.stats.lock()
        {
            stats.frames += 1;
            stats.rows_built += rows_built;
            stats.runs += runs_drawn;
            stats.cells += cells;
            stats.shape_ns += shape_ns;
            stats.paint_ns += paint_start.elapsed().as_nanos() as u64;
            stats.cols = cols;
            stats.rows = rows;
            stats.cell_w = f32::from(cell_w);
            stats.cell_h = f32::from(line_h);
            stats.bounds_w = f32::from(bounds.size.width);
            stats.bounds_h = f32::from(bounds.size.height);

            // `ASPI_STATS=n` sets the interval; `ASPI_STATS=1` prints every frame.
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

/// Visible screen text for the accessibility tree, trailing blank rows removed.
fn accessible_text(snapshot: &Snapshot) -> String {
    let mut lines: Vec<String> = (0..snapshot.rows)
        .map(|row| snapshot.row_text(row))
        .collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// Our palette stores `0xRRGGBB`; GPUI wants `Hsla`.
fn to_hsla(color: Rgb) -> Hsla {
    gpui::rgb(color.to_u32()).into()
}

/// Recover the packed colour from an `Hsla`, for cache keys.
fn to_u32(color: Hsla) -> u32 {
    let rgba = gpui::Rgba::from(color);
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    (ch(rgba.r) << 16) | (ch(rgba.g) << 8) | ch(rgba.b)
}

/// Re-export so downstream crates pin one GPUI version (see `Cargo.toml`).
pub use gpui;

#[cfg(test)]
mod tests {
    use super::*;
    use aspi_k_vt::Terminal;

    fn snapshot_with(bytes: &[u8]) -> Snapshot {
        let mut term = Terminal::new(20, 4, 100);
        term.feed(bytes);
        term.snapshot(&Palette::one_dark())
    }

    #[test]
    fn per_style_font_families_select_expected_fonts() {
        let snap =
            snapshot_with(b"plain \x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m \x1b[1;3mboth\x1b[0m");
        let view = TerminalView::new(Arc::new(snap), Palette::one_dark())
            .font_family("Mono")
            .font_style_families(
                Some("Mono Bold".to_string()),
                Some("Mono Italic".to_string()),
                Some("Mono BI".to_string()),
            );
        let style = |bold, italic| CellStyle {
            bold,
            italic,
            ..CellStyle::plain(&Palette::one_dark())
        };
        assert_eq!(view.run_font(&style(false, false)).family.as_ref(), "Mono");
        assert_eq!(
            view.run_font(&style(true, false)).family.as_ref(),
            "Mono Bold"
        );
        assert_eq!(
            view.run_font(&style(false, true)).family.as_ref(),
            "Mono Italic"
        );
        assert_eq!(view.run_font(&style(true, true)).family.as_ref(), "Mono BI");
        assert_eq!(view.run_font(&style(true, false)).weight, FontWeight::BOLD);
        assert_eq!(view.run_font(&style(false, true)).style, FontStyle::Italic);

        let fallback = TerminalView::new(Arc::new(snapshot_with(b"x")), Palette::one_dark())
            .font_family("Mono")
            .font_style_families(Some("Mono Bold".to_string()), None, None);
        assert_eq!(
            fallback.run_font(&style(true, true)).family.as_ref(),
            "Mono Bold"
        );
    }

    #[test]
    fn symbol_map_splits_row_segments_by_codepoint_range() {
        let snap = snapshot_with("A\u{e0a0}\u{e0a1}B\u{e0b0}C".as_bytes());
        let view = TerminalView::new(Arc::new(snap), Palette::one_dark())
            .font_family("Mono")
            .symbol_map(vec![
                (0xE0A0..=0xE0A1, "Icons".to_string()),
                (0xE0B0..=0xE0B0, "Powerline".to_string()),
            ]);
        let spans: Vec<_> = view
            .row_segments(0)
            .into_iter()
            .map(|seg| {
                (
                    seg.start_col,
                    seg.cols,
                    seg.symbol_family.map(|f| f.to_string()),
                )
            })
            .collect();
        assert_eq!(
            spans,
            vec![
                (0, 1, None),
                (1, 2, Some("Icons".to_string())),
                (3, 1, None),
                (4, 1, Some("Powerline".to_string())),
                (5, 15, None),
            ]
        );
        assert_eq!(
            view.symbol_family_for_char('\u{e0a1}').map(|f| f.as_ref()),
            Some("Icons")
        );
        assert!(view.symbol_family_for_char('A').is_none());
    }

    #[test]
    fn a_row_of_plain_text_is_one_run() {
        let snap = snapshot_with(b"hello");
        let runs = row_runs(&snap, 0);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].start_col, 0);
        assert_eq!(runs[0].cols, 20, "a run covers the whole row");
    }

    #[test]
    fn runs_tile_the_row_with_no_gaps_or_overlaps() {
        let snap = snapshot_with(b"\x1b[31mred\x1b[0m plain \x1b[1;34mbold blue\x1b[0m");
        let runs = row_runs(&snap, 0);
        assert!(runs.len() >= 3, "expected several style segments: {runs:?}");

        let mut expect_start = 0;
        for run in &runs {
            assert_eq!(run.start_col, expect_start, "gap or overlap before {run:?}");
            expect_start += run.cols;
        }
        assert_eq!(expect_start, snap.cols, "runs must cover the full row");
    }

    #[test]
    fn every_row_tiles_independently() {
        let snap = snapshot_with(b"a\r\n\x1b[32mb\r\nc");
        for row in 0..snap.rows {
            let runs = row_runs(&snap, row);
            let total: usize = runs.iter().map(|r| r.cols).sum();
            assert_eq!(total, snap.cols, "row {row} does not tile");
        }
    }

    #[test]
    fn run_text_covers_every_cell_of_the_row() {
        let snap = snapshot_with(b"ab\x1b[31mcd\x1b[0mef");
        let runs = row_runs(&snap, 0);
        let rebuilt: String = runs
            .iter()
            .flat_map(|r| (r.start_col..r.start_col + r.cols).map(|c| snap.cell(0, c).unwrap().ch))
            .collect();
        assert_eq!(rebuilt.chars().count(), snap.cols);
        assert!(rebuilt.starts_with("abcdef"));
    }

    #[test]
    fn blank_rows_have_a_single_default_run() {
        let snap = snapshot_with(b"x");
        let runs = row_runs(&snap, 3);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].style.bg, Palette::one_dark().background);
    }

    #[test]
    fn out_of_range_row_is_empty_not_panicking() {
        let snap = snapshot_with(b"x");
        assert!(row_runs(&snap, 99).is_empty());
    }

    fn at(x: f32, y: f32) -> Option<ResizeEdge> {
        edge_at(
            point(px(x), px(y)),
            size(px(900.0), px(560.0)),
            RESIZE_MARGIN,
        )
    }

    #[test]
    fn window_edges_are_detected() {
        assert_eq!(at(3.0, 3.0), Some(ResizeEdge::TopLeft));
        assert_eq!(at(895.0, 3.0), Some(ResizeEdge::TopRight));
        assert_eq!(at(3.0, 555.0), Some(ResizeEdge::BottomLeft));
        assert_eq!(at(895.0, 555.0), Some(ResizeEdge::BottomRight));
        assert_eq!(at(450.0, 2.0), Some(ResizeEdge::Top));
        assert_eq!(at(450.0, 557.0), Some(ResizeEdge::Bottom));
        assert_eq!(at(2.0, 280.0), Some(ResizeEdge::Left));
        assert_eq!(at(897.0, 280.0), Some(ResizeEdge::Right));
    }

    #[test]
    fn the_window_interior_is_not_a_resize_handle() {
        assert_eq!(at(450.0, 280.0), None);
        assert_eq!(at(20.0, 100.0), None);
        assert_eq!(at(880.0, 280.0), None);
    }

    #[test]
    fn accessible_text_and_snapshot_keep_combining_marks() {
        let snap = snapshot_with("e\u{301}x".as_bytes());
        assert_eq!(accessible_text(&snap), "e\u{301}x");
        assert_eq!(
            snap.cell(0, 0).and_then(|cell| cell.zero_width.as_deref()),
            Some("\u{301}")
        );
    }

    #[test]
    fn accessible_text_trims_trailing_blank_rows() {
        let snap = snapshot_with(b"hello\r\nworld");
        assert_eq!(accessible_text(&snap), "hello\nworld");
        let blank = snapshot_with(b"");
        assert_eq!(accessible_text(&blank), "");
    }

    #[test]
    fn row_cache_invalidates_only_damaged_rows() {
        let cache = RowCache::new();
        cache.ensure("cfg", 1, 3);
        let empty = Arc::new(PreparedRow::default());
        cache.put(0, empty.clone());
        cache.put(1, empty.clone());
        cache.put(2, empty);

        cache.invalidate(&Damage {
            full: false,
            rows: vec![aspi_k_vt::DirtyRow {
                row: 1,
                left: 0,
                right: 0,
            }],
        });
        assert!(cache.get(0).is_some());
        assert!(cache.get(1).is_none());
        assert!(cache.get(2).is_some());

        cache.invalidate(&Damage {
            full: true,
            rows: Vec::new(),
        });
        assert!(cache.get(0).is_none());
    }

    #[test]
    fn colour_round_trips_through_hsla() {
        let original = Rgb::new(0x28, 0x2c, 0x34);
        assert_eq!(to_u32(to_hsla(original)), original.to_u32());
    }
}
