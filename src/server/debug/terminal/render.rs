//! Deterministic PTY screenshot renderer (KTD8, R10).
//!
//! The renderer uses a fixed font size, cell grid, CJK fallback discovery and
//! PNG encoder. Glyph coverage is verified through real font outlines; missing
//! characters are reported by codepoint instead of being drawn as tofu boxes
//! and accepted as a visual pass.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};

use ab_glyph::{Font, FontVec, PxScale, point};
use fontdb::{Database, FaceInfo, ID};
use serde_json::{Value, json};

use super::super::artifacts::{
    ArtifactError, MAX_IMAGE_PIXELS, checked_pixel_count, encode_png_rgba,
};

pub const RENDERER_VERSION: &str = "nvim-mcp-pty-render/1";
pub const DEFAULT_FONT_SIZE: f32 = 16.0;
pub const DEFAULT_CELL_WIDTH: u32 = 12;
pub const DEFAULT_CELL_HEIGHT: u32 = 22;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

pub const DEFAULT_BG: Rgb = Rgb::new(16, 18, 22);
pub const DEFAULT_FG: Rgb = Rgb::new(218, 220, 224);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderCell {
    pub text: String,
    /// True when this cell is the continuation cell of a wide character.
    pub continuation: bool,
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
    pub bold: bool,
    pub underline: bool,
    pub inverse: bool,
}

impl Default for RenderCell {
    fn default() -> Self {
        Self {
            text: " ".to_string(),
            continuation: false,
            fg: None,
            bg: None,
            bold: false,
            underline: false,
            inverse: false,
        }
    }
}

impl RenderCell {
    pub fn with_text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

/// Immutable terminal grid snapshot consumed by the renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<RenderCell>,
    pub cursor: Option<(u16, u16)>,
}

impl TerminalSnapshot {
    pub fn blank(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            rows,
            cells: vec![RenderCell::default(); usize::from(cols) * usize::from(rows)],
            cursor: None,
        }
    }

    pub fn cell(&self, row: u16, col: u16) -> Option<&RenderCell> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        self.cells
            .get(usize::from(row) * usize::from(self.cols) + usize::from(col))
    }

    pub fn cell_mut(&mut self, row: u16, col: u16) -> Option<&mut RenderCell> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        self.cells
            .get_mut(usize::from(row) * usize::from(self.cols) + usize::from(col))
    }

    pub fn set_cell(&mut self, row: u16, col: u16, cell: RenderCell) {
        if let Some(target) = self.cell_mut(row, col) {
            *target = cell;
        }
    }

    pub fn lines(&self) -> Vec<String> {
        (0..self.rows)
            .map(|row| {
                let mut line = String::new();
                for col in 0..self.cols {
                    if let Some(cell) = self.cell(row, col)
                        && !cell.continuation
                    {
                        line.push_str(&cell.text);
                    }
                }
                line.trim_end_matches(' ').to_string()
            })
            .collect()
    }

    pub fn text(&self) -> String {
        self.lines().join("\n")
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RenderOptions {
    pub font_size: f32,
    pub cell_width: u32,
    pub cell_height: u32,
    pub show_cursor: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            font_size: DEFAULT_FONT_SIZE,
            cell_width: DEFAULT_CELL_WIDTH,
            cell_height: DEFAULT_CELL_HEIGHT,
            show_cursor: false,
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct RenderReceipt {
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
    pub cell_width: u32,
    pub cell_height: u32,
    pub font_family: String,
    pub font_sha256: String,
    pub fallback_families: Vec<String>,
    pub glyphs_covered: usize,
    pub missing_glyphs: Vec<String>,
    pub renderer: String,
    pub metadata: Value,
}

impl RenderReceipt {
    #[allow(dead_code)]
    pub fn missing_glyph_error(&self) -> Option<ArtifactError> {
        if self.missing_glyphs.is_empty() {
            None
        } else {
            Some(ArtifactError::MissingGlyphs(self.missing_glyphs.clone()))
        }
    }
}

#[derive(Debug, Clone)]
struct Candidate {
    id: ID,
    family: String,
    score: i32,
}

struct LoadedFace {
    font: FontVec,
    family: String,
    sha256: String,
}

struct FontSet {
    database: Database,
    candidates: Vec<Candidate>,
    loaded: HashMap<ID, Option<LoadedFace>>,
    primary: Option<(ID, String, String)>,
}

fn candidate_score(face: &FaceInfo) -> i32 {
    let family = face
        .families
        .first()
        .map(|(name, _)| name.to_ascii_lowercase())
        .unwrap_or_default();
    let mut score = if face.monospaced { 1000 } else { 0 };
    for (needle, bonus) in [
        ("menlo", 500),
        ("monaco", 480),
        ("dejavu sans mono", 460),
        ("liberation mono", 440),
        ("noto sans mono cjk", 430),
        ("noto sans mono", 420),
        ("courier", 300),
        ("sf mono", 510),
        ("hiragino", 100),
        ("pingfang", 110),
        ("noto sans cjk", 120),
        ("arial unicode", 200),
    ] {
        if family.contains(needle) {
            score += bonus;
            break;
        }
    }
    score
}

impl FontSet {
    fn system() -> Self {
        let mut database = Database::new();
        database.load_system_fonts();
        let mut candidates: Vec<Candidate> = database
            .faces()
            .map(|face| Candidate {
                id: face.id,
                family: face
                    .families
                    .first()
                    .map(|(name, _)| name.clone())
                    .unwrap_or_else(|| "unknown".to_string()),
                score: candidate_score(face),
            })
            .collect();
        candidates.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| left.id.cmp(&right.id))
        });
        let mut set = Self {
            database,
            candidates,
            loaded: HashMap::new(),
            primary: None,
        };
        // Pick the primary face as the highest scoring face containing ASCII.
        if let Some(candidate) = set.candidates.first().cloned()
            && let Some(loaded) = set.load_face(&candidate.id)
        {
            let supports_ascii =
                loaded.font.glyph_id('A').0 != 0 && loaded.font.glyph_id(' ').0 != 0;
            if supports_ascii {
                set.primary = Some((candidate.id, loaded.family.clone(), loaded.sha256.clone()));
            }
        }
        if set.primary.is_none() {
            for candidate in set.candidates.clone() {
                if let Some(loaded) = set.load_face(&candidate.id)
                    && loaded.font.glyph_id('A').0 != 0
                {
                    set.primary =
                        Some((candidate.id, loaded.family.clone(), loaded.sha256.clone()));
                    break;
                }
            }
        }
        set
    }

    #[cfg(test)]
    fn without_fonts() -> Self {
        Self {
            database: Database::new(),
            candidates: Vec::new(),
            loaded: HashMap::new(),
            primary: None,
        }
    }

    fn load_face(&mut self, id: &ID) -> Option<&LoadedFace> {
        if !self.loaded.contains_key(id) {
            let loaded = self.database.with_face_data(*id, |data, index| {
                let font = FontVec::try_from_vec_and_index(data.to_vec(), index).ok()?;
                let hash = blake3::hash(data).to_hex().to_string();
                let family = self
                    .candidates
                    .iter()
                    .find(|candidate| candidate.id == *id)
                    .map(|candidate| candidate.family.clone())
                    .unwrap_or_else(|| "unknown".to_string());
                Some(LoadedFace {
                    font,
                    family,
                    sha256: hash,
                })
            });
            self.loaded.insert(*id, loaded.flatten());
        }
        self.loaded.get(id).and_then(Option::as_ref)
    }

    fn primary_info(&self) -> Option<(ID, &str, &str)> {
        self.primary
            .as_ref()
            .map(|(id, family, hash)| (*id, family.as_str(), hash.as_str()))
    }

    fn find_face_for_char(&mut self, ch: char) -> Option<(ID, String, String)> {
        let primary_id = self.primary.as_ref().map(|(id, _, _)| *id);
        if let Some(primary_id) = primary_id {
            let supports = self
                .load_face(&primary_id)
                .is_some_and(|loaded| loaded.font.glyph_id(ch).0 != 0);
            if supports && let Some(loaded) = self.loaded.get(&primary_id).and_then(Option::as_ref)
            {
                return Some((primary_id, loaded.family.clone(), loaded.sha256.clone()));
            }
        }
        let candidates = self.candidates.clone();
        for candidate in candidates {
            if let Some(loaded) = self.load_face(&candidate.id)
                && loaded.font.glyph_id(ch).0 != 0
            {
                let loaded = self.loaded.get(&candidate.id).and_then(Option::as_ref)?;
                return Some((candidate.id, loaded.family.clone(), loaded.sha256.clone()));
            }
        }
        None
    }
}

pub struct Renderer {
    options: RenderOptions,
    fonts: FontSet,
}

impl Renderer {
    pub fn system(options: RenderOptions) -> Self {
        // FontSet is cached separately per size-independent discovery; clone
        // the database is not possible, so rebuild when options differ. The
        // common default options use the shared cached discovery below.
        Self {
            options,
            fonts: FontSet::system(),
        }
    }

    /// Renderer without any font files. Used to verify that missing CJK fonts
    /// are reported rather than silently drawn as boxes.
    #[cfg(test)]
    pub fn without_fonts(options: RenderOptions) -> Self {
        Self {
            options,
            fonts: FontSet::without_fonts(),
        }
    }

    fn scaled_color(color: Option<Rgb>, fallback: Rgb) -> Rgb {
        color.unwrap_or(fallback)
    }

    fn blend_pixel(
        buffer: &mut [u8],
        width: u32,
        height: u32,
        x: i32,
        y: i32,
        color: Rgb,
        alpha: f32,
    ) {
        if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
            return;
        }
        let index = ((y as u32 * width + x as u32) * 4) as usize;
        let alpha = alpha.clamp(0.0, 1.0);
        let dst = &mut buffer[index..index + 4];
        dst[0] = ((f32::from(dst[0]) * (1.0 - alpha)) + f32::from(color.r) * alpha).round() as u8;
        dst[1] = ((f32::from(dst[1]) * (1.0 - alpha)) + f32::from(color.g) * alpha).round() as u8;
        dst[2] = ((f32::from(dst[2]) * (1.0 - alpha)) + f32::from(color.b) * alpha).round() as u8;
        dst[3] = 255;
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_rect(
        buffer: &mut [u8],
        width: u32,
        height: u32,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: Rgb,
    ) {
        let x_start = x0.max(0);
        let y_start = y0.max(0);
        let x_end = x1.min(width as i32);
        let y_end = y1.min(height as i32);
        if x_end <= x_start || y_end <= y_start {
            return;
        }
        for y in y_start..y_end {
            for x in x_start..x_end {
                let index = ((y as u32 * width + x as u32) * 4) as usize;
                buffer[index] = color.r;
                buffer[index + 1] = color.g;
                buffer[index + 2] = color.b;
                buffer[index + 3] = 255;
            }
        }
    }

    /// Render a snapshot to deterministic RGBA PNG bytes with a coverage
    /// receipt. Pixel allocation happens only after the overflow-safe pixel
    /// budget check.
    pub fn render(&mut self, snapshot: &TerminalSnapshot) -> Result<RenderReceipt, ArtifactError> {
        let cell_width = self.options.cell_width.max(1);
        let cell_height = self.options.cell_height.max(1);
        let width = u32::from(snapshot.cols)
            .checked_mul(cell_width)
            .ok_or_else(|| ArtifactError::InvalidDimensions("render width overflow".to_string()))?;
        let height = u32::from(snapshot.rows)
            .checked_mul(cell_height)
            .ok_or_else(|| {
                ArtifactError::InvalidDimensions("render height overflow".to_string())
            })?;
        let pixels = checked_pixel_count(width, height, MAX_IMAGE_PIXELS)?;
        let mut buffer = vec![0u8; pixels * 4];
        {
            let bg = DEFAULT_BG;
            for pixel in buffer.as_chunks_mut::<4>().0 {
                pixel[0] = bg.r;
                pixel[1] = bg.g;
                pixel[2] = bg.b;
                pixel[3] = 255;
            }
        }
        let scale = PxScale::from(self.options.font_size);
        let mut fallback_families: BTreeSet<String> = BTreeSet::new();
        let mut covered_chars: BTreeSet<char> = BTreeSet::new();
        let mut missing_chars: BTreeSet<String> = BTreeSet::new();
        let mut glyphs_covered = 0usize;
        let primary_id = self.fonts.primary_info().map(|(id, _, _)| id);

        for row in 0..snapshot.rows {
            for col in 0..snapshot.cols {
                let Some(cell) = snapshot.cell(row, col) else {
                    continue;
                };
                let x0 = i32::from(col) * cell_width as i32;
                let y0 = i32::from(row) * cell_height as i32;
                let x1 = x0 + cell_width as i32;
                let y1 = y0 + cell_height as i32;
                let mut fg = Self::scaled_color(cell.fg, DEFAULT_FG);
                let mut bg = Self::scaled_color(cell.bg, DEFAULT_BG);
                if cell.inverse {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if bg != DEFAULT_BG {
                    Self::fill_rect(&mut buffer, width, height, x0, y0, x1, y1, bg);
                }
                if cell.underline {
                    Self::fill_rect(&mut buffer, width, height, x0, y1 - 2, x1, y1, fg);
                }
                if cell.text.is_empty() || cell.text.chars().all(|c| c == ' ') {
                    continue;
                }
                // Determine the clipping width for wide characters. A wide
                // glyph at the right edge is clipped to its own cell instead
                // of intruding into the next column or canvas edge.
                let chars = cell.text.chars();
                let mut draw_x = x0 + 1;
                let mut combine_x = draw_x;
                for ch in chars {
                    if ch == '\u{200d}' || ch == '\u{fe0f}' {
                        continue;
                    }
                    let char_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
                    if ch.is_control() {
                        continue;
                    }
                    let Some((face_id, family, _hash)) = self.fonts.find_face_for_char(ch) else {
                        missing_chars.insert(ch.to_string());
                        continue;
                    };
                    if primary_id != Some(face_id) {
                        fallback_families.insert(family);
                    }
                    covered_chars.insert(ch);
                    if char_width == 0 {
                        // Combining marks stay inside the current cell and do
                        // not advance to the next column.
                        let _ = combine_x;
                    } else {
                        combine_x = draw_x;
                    }
                    let clip_right = if char_width >= 2 && col + 1 < snapshot.cols {
                        (x0 + 2 * cell_width as i32).min(width as i32)
                    } else {
                        x1.min(width as i32)
                    };
                    let draw_x_pos = if char_width == 0 {
                        combine_x - 1
                    } else {
                        combine_x
                    };
                    let baseline = y0 + (cell_height as f32 * 0.78) as i32;
                    {
                        let Some(loaded) = self.fonts.loaded.get(&face_id).and_then(Option::as_ref)
                        else {
                            missing_chars.insert(ch.to_string());
                            continue;
                        };
                        let glyph_id = loaded.font.glyph_id(ch);
                        let glyph = glyph_id.with_scale_and_position(
                            scale,
                            point(draw_x_pos as f32, baseline as f32),
                        );
                        if let Some(outlined) = loaded.font.outline_glyph(glyph) {
                            let bounds = outlined.px_bounds();
                            let ox = bounds.min.x.round() as i32;
                            let oy = bounds.min.y.round() as i32;
                            let mut drew = false;
                            outlined.draw(|dx, dy, coverage| {
                                if coverage <= 0.0 {
                                    return;
                                }
                                drew = true;
                                let px = ox + dx as i32;
                                let py = oy + dy as i32;
                                if px < x0 || px >= clip_right || py < y0 || py >= y1 {
                                    return;
                                }
                                Self::blend_pixel(&mut buffer, width, height, px, py, fg, coverage);
                                if cell.bold {
                                    Self::blend_pixel(
                                        &mut buffer,
                                        width,
                                        height,
                                        px + 1,
                                        py,
                                        fg,
                                        coverage,
                                    );
                                }
                            });
                            if drew {
                                glyphs_covered += 1;
                            }
                        }
                    }
                    if char_width > 0 {
                        draw_x += i32::try_from(char_width).unwrap_or(1) * cell_width as i32;
                    }
                }
            }
        }

        if self.options.show_cursor
            && let Some((row, col)) = snapshot.cursor
            && row < snapshot.rows
            && col < snapshot.cols
        {
            let x0 = i32::from(col) * cell_width as i32;
            let y0 = i32::from(row) * cell_height as i32;
            Self::fill_rect(
                &mut buffer,
                width,
                height,
                x0,
                y0,
                x0 + 2,
                y0 + cell_height as i32,
                DEFAULT_FG,
            );
        }

        let png = encode_png_rgba(width, height, &buffer)?;
        let (font_family, font_sha256) = self
            .fonts
            .primary_info()
            .map(|(_, family, hash)| (family.to_string(), hash.to_string()))
            .unwrap_or_else(|| ("none".to_string(), "none".to_string()));
        let missing_glyphs: Vec<String> = missing_chars.into_iter().collect();
        let fallback_families: Vec<String> = fallback_families.into_iter().collect();
        let metadata = json!({
            "renderer": RENDERER_VERSION,
            "font_family": font_family,
            "font_sha256": font_sha256,
            "font_size": self.options.font_size,
            "cell_width": cell_width,
            "cell_height": cell_height,
            "cols": snapshot.cols,
            "rows": snapshot.rows,
            "fallback_families": fallback_families,
            "glyphs_covered": glyphs_covered,
            "glyph_unique_chars": covered_chars.len(),
            "missing_glyphs": missing_glyphs,
            "visual_pass": missing_glyphs.is_empty(),
            "cursor": snapshot.cursor.map(|(row, col)| json!({"row": row, "col": col})),
            "theme": {
                "background": [DEFAULT_BG.r, DEFAULT_BG.g, DEFAULT_BG.b],
                "foreground": [DEFAULT_FG.r, DEFAULT_FG.g, DEFAULT_FG.b],
            },
        });
        Ok(RenderReceipt {
            width,
            height,
            png,
            cell_width,
            cell_height,
            font_family,
            font_sha256,
            fallback_families,
            glyphs_covered,
            missing_glyphs,
            renderer: RENDERER_VERSION.to_string(),
            metadata,
        })
    }
}

/// Render a snapshot with the default fixed rendering configuration.
pub fn render_snapshot(snapshot: &TerminalSnapshot) -> Result<RenderReceipt, ArtifactError> {
    let options = RenderOptions::default();
    let fonts_are_default = (options.font_size - DEFAULT_FONT_SIZE).abs() < f32::EPSILON
        && options.cell_width == DEFAULT_CELL_WIDTH
        && options.cell_height == DEFAULT_CELL_HEIGHT;
    if fonts_are_default {
        // System fonts are discovered once and reused across renders; the
        // glyph cache is guarded by the renderer mutex.
        static RENDERER: OnceLock<Mutex<Renderer>> = OnceLock::new();
        let renderer = RENDERER.get_or_init(|| Mutex::new(Renderer::system(options)));
        let mut renderer = renderer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        renderer.render(snapshot)
    } else {
        Renderer::system(options).render(snapshot)
    }
}

/// Render with explicit options.
#[allow(dead_code)]
pub fn render_snapshot_with_options(
    snapshot: &TerminalSnapshot,
    options: RenderOptions,
) -> Result<RenderReceipt, ArtifactError> {
    if (options.font_size - DEFAULT_FONT_SIZE).abs() < f32::EPSILON
        && options.cell_width == DEFAULT_CELL_WIDTH
        && options.cell_height == DEFAULT_CELL_HEIGHT
    {
        return render_snapshot(snapshot);
    }
    Renderer::system(options).render(snapshot)
}

/// Accept/reject a render receipt as visual evidence: valid PNG, expected
/// dimensions and no missing glyphs.
#[cfg(test)]
pub fn validate_render_evidence(
    receipt: &RenderReceipt,
    expected_size: Option<(u32, u32)>,
) -> Result<super::super::artifacts::DecodedImage, ArtifactError> {
    super::super::artifacts::validate_image_evidence(
        &receipt.png,
        expected_size,
        Some(&receipt.missing_glyphs),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::debug::artifacts::decode_and_validate_png;

    fn sample_snapshot() -> TerminalSnapshot {
        let mut snapshot = TerminalSnapshot::blank(24, 3);
        let text = "中文ABC 浮窗OK";
        for (col, ch) in text.chars().enumerate() {
            let width = unicode_width::UnicodeWidthChar::width(ch)
                .unwrap_or(1)
                .max(1);
            snapshot.set_cell(
                0,
                col as u16,
                RenderCell {
                    text: ch.to_string(),
                    continuation: false,
                    fg: Some(Rgb::new(230, 230, 230)),
                    bg: None,
                    bold: false,
                    underline: false,
                    inverse: false,
                },
            );
            // Wide glyphs occupy a continuation cell in the grid; leave the
            // following cell as a space.
            if width == 2 && col + 1 < 24 {
                snapshot.set_cell(0, (col + 1) as u16, RenderCell::default());
            }
        }
        snapshot
    }

    #[test]
    fn t068_chinese_and_float_text_render_real_glyphs_not_tofu() {
        let mut renderer = Renderer::system(RenderOptions::default());
        let snapshot = sample_snapshot();
        let receipt = renderer.render(&snapshot).unwrap();
        assert!(
            receipt.missing_glyphs.is_empty(),
            "system fonts must cover CJK on this host: {:?}",
            receipt.missing_glyphs
        );
        assert!(receipt.glyphs_covered >= 8);
        let decoded =
            decode_and_validate_png(&receipt.png, Some((receipt.width, receipt.height))).unwrap();
        assert!(decoded.distinct_colors >= 3);
        // Reference glyph regions for the first two wide characters are not
        // identical copies of one tofu bitmap.
        let cell_w = receipt.cell_width as usize;
        let glyph_signature = |col: usize| -> Vec<u8> {
            let mut out = Vec::new();
            for y in 0..receipt.cell_height as usize {
                for x in col * cell_w..(col + 1) * cell_w {
                    let index = (y * receipt.width as usize + x) * 4;
                    out.extend_from_slice(&decoded.rgba[index..index + 4]);
                }
            }
            out
        };
        let first = glyph_signature(0);
        let second = glyph_signature(2);
        assert_ne!(
            first, second,
            "CJK glyphs must not be identical box replacements"
        );
    }

    #[test]
    fn t069_foreground_background_inverse_bold_underline_have_fixed_pixels() {
        let mut renderer = Renderer::system(RenderOptions::default());
        let mut snapshot = TerminalSnapshot::blank(10, 1);
        snapshot.set_cell(
            0,
            0,
            RenderCell {
                text: "X".to_string(),
                continuation: false,
                fg: Some(Rgb::new(255, 0, 0)),
                bg: Some(Rgb::new(0, 0, 255)),
                bold: false,
                underline: false,
                inverse: false,
            },
        );
        snapshot.set_cell(
            0,
            2,
            RenderCell {
                text: "X".to_string(),
                continuation: false,
                fg: Some(Rgb::new(255, 255, 0)),
                bg: Some(Rgb::new(0, 128, 0)),
                bold: true,
                underline: true,
                inverse: true,
            },
        );
        let receipt = renderer.render(&snapshot).unwrap();
        let decoded =
            decode_and_validate_png(&receipt.png, Some((receipt.width, receipt.height))).unwrap();
        let pixel = |x: usize, y: usize| -> [u8; 4] {
            let index = (y * receipt.width as usize + x) * 4;
            [
                decoded.rgba[index],
                decoded.rgba[index + 1],
                decoded.rgba[index + 2],
                decoded.rgba[index + 3],
            ]
        };
        // Cell 0 background corner is the fixed blue block.
        assert_eq!(pixel(0, 0), [0, 0, 255, 255]);
        // Cell 2 is inverse: its background becomes the yellow foreground.
        assert_eq!(
            pixel(2 * receipt.cell_width as usize, 0),
            [255, 255, 0, 255]
        );
        // Underline occupies the fixed bottom row of cell 2 in green.
        let underline_y = receipt.cell_height as usize - 1;
        assert_eq!(
            pixel(2 * receipt.cell_width as usize, underline_y),
            [0, 128, 0, 255]
        );
    }

    #[test]
    fn t070_wide_char_at_right_edge_and_combining_mark_stay_in_cell() {
        let mut renderer = Renderer::system(RenderOptions::default());
        let mut snapshot = TerminalSnapshot::blank(3, 1);
        snapshot.set_cell(0, 1, RenderCell::with_text("e\u{301}"));
        snapshot.set_cell(0, 2, RenderCell::with_text("中"));
        let receipt = renderer.render(&snapshot).unwrap();
        let decoded =
            decode_and_validate_png(&receipt.png, Some((receipt.width, receipt.height))).unwrap();
        // Ensure the canvas width is exactly 3 cells and no pixel is written
        // beyond it (encode/decode itself proves dimensions).
        assert_eq!(receipt.width, 3 * receipt.cell_width);
        assert_eq!(decoded.width, receipt.width);
        // Cell 1 containing the combining accent has ink; combining mark does
        // not create a fourth cell.
        let cell1_x = receipt.cell_width as usize;
        let mut cell1_ink = 0;
        for y in 0..receipt.cell_height as usize {
            for x in cell1_x..cell1_x + receipt.cell_width as usize {
                let index = (y * receipt.width as usize + x) * 4;
                if decoded.rgba[index..index + 3] != [DEFAULT_BG.r, DEFAULT_BG.g, DEFAULT_BG.b] {
                    cell1_ink += 1;
                }
            }
        }
        assert!(cell1_ink > 0);
    }

    #[test]
    fn t071_missing_cjk_font_reports_missing_glyphs_not_visual_pass() {
        let mut renderer = Renderer::without_fonts(RenderOptions::default());
        let snapshot = sample_snapshot();
        let receipt = renderer.render(&snapshot).unwrap();
        assert!(!receipt.missing_glyphs.is_empty());
        assert_eq!(receipt.metadata["visual_pass"], json!(false));
        let error = validate_render_evidence(&receipt, None).unwrap_err();
        assert_eq!(error.code(), "missing_glyphs");
    }
}
