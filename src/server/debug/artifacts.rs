//! Session-owned image artifacts and decoded-image validation (KTD9, R13).
//!
//! Images never carry caller-supplied paths. Metadata returned by default
//! contains only bounded fields; raw PNG bytes are read explicitly by
//! identifier through the owning MCP session. Pixel counts are checked with
//! overflow-safe multiplication before any allocation, and the session keeps a
//! bounded byte budget by evicting the oldest images first.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Maximum bytes for one PNG image.
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum bytes held by images in one MCP session.
pub const MAX_SESSION_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum decoded pixels for one image (16 million).
pub const MAX_IMAGE_PIXELS: u64 = 16_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactError {
    InvalidDimensions(String),
    TooLarge {
        bytes: usize,
        limit: usize,
    },
    BudgetExceeded {
        requested: usize,
        available: usize,
    },
    NotFound(String),
    Evicted(String),
    CrossSession(String),
    Corrupt(String),
    Truncated(String),
    WrongSize {
        expected: (u32, u32),
        actual: (u32, u32),
    },
    Blank,
    MissingGlyphs(Vec<String>),
    Unavailable(String),
}

impl ArtifactError {
    pub fn code(&self) -> &'static str {
        match self {
            ArtifactError::InvalidDimensions(_) => "invalid_image_dimensions",
            ArtifactError::TooLarge { .. } => "image_too_large",
            ArtifactError::BudgetExceeded { .. } => "image_budget_exceeded",
            ArtifactError::NotFound(_) => "image_not_found",
            ArtifactError::Evicted(_) => "image_evicted",
            ArtifactError::CrossSession(_) => "cross_session_image",
            ArtifactError::Corrupt(_) => "image_corrupt",
            ArtifactError::Truncated(_) => "image_truncated",
            ArtifactError::WrongSize { .. } => "image_wrong_size",
            ArtifactError::Blank => "image_blank",
            ArtifactError::MissingGlyphs(_) => "missing_glyphs",
            ArtifactError::Unavailable(_) => "image_unavailable",
        }
    }

    pub fn message(&self) -> String {
        match self {
            ArtifactError::InvalidDimensions(message) => message.clone(),
            ArtifactError::TooLarge { bytes, limit } => {
                format!("image is {bytes} bytes, exceeding the {limit} byte limit")
            }
            ArtifactError::BudgetExceeded {
                requested,
                available,
            } => format!(
                "image needs {requested} bytes but only {available} bytes of the session image budget are available"
            ),
            ArtifactError::NotFound(id) => format!("unknown image artifact: {id}"),
            ArtifactError::Evicted(id) => {
                format!("image artifact {id} was evicted from the bounded session store")
            }
            ArtifactError::CrossSession(id) => {
                format!("image artifact {id} belongs to another MCP session")
            }
            ArtifactError::Corrupt(message) => format!("corrupt PNG: {message}"),
            ArtifactError::Truncated(message) => format!("truncated PNG: {message}"),
            ArtifactError::WrongSize { expected, actual } => format!(
                "image size {}x{} does not match expected {}x{}",
                actual.0, actual.1, expected.0, expected.1
            ),
            ArtifactError::Blank => "image is blank (all pixels share one color)".to_string(),
            ArtifactError::MissingGlyphs(chars) => {
                format!("missing glyph coverage for characters: {}", chars.join(" "))
            }
            ArtifactError::Unavailable(message) => message.clone(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "error_type": self.code(),
            "message": self.message(),
            "glyphs": match self {
                ArtifactError::MissingGlyphs(glyphs) => json!(glyphs),
                _ => Value::Null,
            },
        })
    }
}

impl std::fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.message())
    }
}

impl std::error::Error for ArtifactError {}

/// Overflow-safe pixel budget check performed before allocating a buffer.
pub fn checked_pixel_count(width: u32, height: u32, limit: u64) -> Result<usize, ArtifactError> {
    if width == 0 || height == 0 {
        return Err(ArtifactError::InvalidDimensions(format!(
            "image dimensions must be positive (got {width}x{height})"
        )));
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| {
            ArtifactError::InvalidDimensions(format!(
                "image dimensions {width}x{height} overflow the pixel count"
            ))
        })?;
    if pixels > limit {
        return Err(ArtifactError::InvalidDimensions(format!(
            "image {width}x{height} has {pixels} pixels, exceeding the {limit} pixel budget"
        )));
    }
    usize::try_from(pixels).map_err(|_| {
        ArtifactError::InvalidDimensions("pixel count does not fit this platform".to_string())
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageArtifact {
    pub id: String,
    pub format: String,
    pub source: String,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub sha256: String,
    pub owner_id: String,
    pub created_at: String,
    /// Non-sensitive rendering metadata (font hash, cell size, glyph counts).
    pub metadata: Value,
    #[serde(skip)]
    pub data: Arc<Vec<u8>>,
    #[serde(skip)]
    pub created_instant: Option<Instant>,
}

impl ImageArtifact {
    pub fn describe(&self) -> Value {
        json!({
            "id": self.id,
            "image_id": self.id,
            "format": self.format,
            "source": self.source,
            "width": self.width,
            "height": self.height,
            "bytes": self.bytes,
            "sha256": self.sha256,
            "owner_id": self.owner_id,
            "created_at": self.created_at,
            "metadata": self.metadata,
            "content_available": true,
        })
    }
}

struct ArtifactInner {
    images: HashMap<String, Arc<ImageArtifact>>,
    order: VecDeque<String>,
    evicted: VecDeque<String>,
    bytes: usize,
}

/// Bounded, session-owned store for PNG image evidence.
pub struct ArtifactStore {
    session_id: String,
    inner: std::sync::Mutex<ArtifactInner>,
    next: AtomicU64,
    max_image_bytes: usize,
    max_session_bytes: usize,
}

impl std::fmt::Debug for ArtifactStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtifactStore")
            .field("session_id", &self.session_id)
            .finish()
    }
}

impl ArtifactStore {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            inner: std::sync::Mutex::new(ArtifactInner {
                images: HashMap::new(),
                order: VecDeque::new(),
                evicted: VecDeque::new(),
                bytes: 0,
            }),
            next: AtomicU64::new(0),
            max_image_bytes: MAX_IMAGE_BYTES,
            max_session_bytes: MAX_SESSION_IMAGE_BYTES,
        }
    }

    pub fn with_limits(mut self, max_image_bytes: usize, max_session_bytes: usize) -> Self {
        self.max_image_bytes = max_image_bytes.max(1);
        self.max_session_bytes = max_session_bytes.max(1);
        self
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn bytes(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .bytes
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .images
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Insert a validated PNG. Oldest images are evicted when the session
    /// budget would be exceeded; a single image over the per-image limit is
    /// refused without evicting anything.
    pub fn insert(
        &self,
        owner_id: &str,
        source: &str,
        data: Vec<u8>,
        width: u32,
        height: u32,
        metadata: Value,
    ) -> Result<Arc<ImageArtifact>, ArtifactError> {
        checked_pixel_count(width, height, MAX_IMAGE_PIXELS)?;
        let bytes = data.len();
        if bytes == 0 {
            return Err(ArtifactError::Corrupt("empty image payload".to_string()));
        }
        if bytes > self.max_image_bytes {
            return Err(ArtifactError::TooLarge {
                bytes,
                limit: self.max_image_bytes,
            });
        }
        if bytes > self.max_session_bytes {
            return Err(ArtifactError::BudgetExceeded {
                requested: bytes,
                available: self.max_session_bytes,
            });
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while inner.bytes + bytes > self.max_session_bytes {
            let Some(old_id) = inner.order.pop_front() else {
                break;
            };
            if let Some(old) = inner.images.remove(&old_id) {
                inner.bytes = inner.bytes.saturating_sub(old.bytes);
                inner.evicted.push_back(old_id);
                while inner.evicted.len() > 128 {
                    inner.evicted.pop_front();
                }
            }
        }
        if inner.bytes + bytes > self.max_session_bytes {
            return Err(ArtifactError::BudgetExceeded {
                requested: bytes,
                available: self.max_session_bytes.saturating_sub(inner.bytes),
            });
        }
        let sequence = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let id = format!("img-{sequence:04}");
        let sha256 = blake3::hash(&data).to_hex().to_string();
        let artifact = Arc::new(ImageArtifact {
            id: id.clone(),
            format: "png".to_string(),
            source: source.to_string(),
            width,
            height,
            bytes,
            sha256,
            owner_id: owner_id.to_string(),
            created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            metadata,
            data: Arc::new(data),
            created_instant: Some(Instant::now()),
        });
        inner.bytes += bytes;
        inner.order.push_back(id.clone());
        inner.images.insert(id, Arc::clone(&artifact));
        Ok(artifact)
    }

    /// Read an artifact by exact session-scoped identifier.
    pub fn get(&self, image_id: &str) -> Result<Arc<ImageArtifact>, ArtifactError> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(artifact) = inner.images.get(image_id) {
            return Ok(Arc::clone(artifact));
        }
        if inner.evicted.iter().any(|id| id == image_id) {
            return Err(ArtifactError::Evicted(image_id.to_string()));
        }
        if !image_id.starts_with("img-") && image_id.contains(':') {
            return Err(ArtifactError::CrossSession(image_id.to_string()));
        }
        Err(ArtifactError::NotFound(image_id.to_string()))
    }

    pub fn remove(&self, image_id: &str) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(artifact) = inner.images.remove(image_id) {
            inner.bytes = inner.bytes.saturating_sub(artifact.bytes);
            inner.order.retain(|id| id != image_id);
            true
        } else {
            false
        }
    }

    /// Remove every artifact owned by an experiment or grant. Destroying an
    /// experiment makes its image references unreadable.
    pub fn remove_owner(&self, owner_id: &str) -> usize {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ids: Vec<String> = inner
            .images
            .iter()
            .filter(|(_, artifact)| artifact.owner_id == owner_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            if let Some(artifact) = inner.images.remove(id) {
                inner.bytes = inner.bytes.saturating_sub(artifact.bytes);
            }
        }
        inner.order.retain(|id| !ids.contains(id));
        ids.len()
    }

    /// Metadata-only listing; never includes raw bytes, paths or content.
    pub fn list(&self) -> Vec<Value> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut list: Vec<Value> = inner
            .images
            .values()
            .map(|artifact| artifact.describe())
            .collect();
        list.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        list
    }

    pub fn bytes_in_use(&self) -> usize {
        self.bytes()
    }

    /// Remove artifacts older than `max_age`. Used by idle expiry and tests.
    pub fn remove_expired(&self, max_age: std::time::Duration) -> Vec<String> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let expired: Vec<String> = inner
            .images
            .iter()
            .filter(|(_, artifact)| {
                artifact
                    .created_instant
                    .is_some_and(|created| created.elapsed() >= max_age)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            if let Some(artifact) = inner.images.remove(id) {
                inner.bytes = inner.bytes.saturating_sub(artifact.bytes);
            }
        }
        inner.order.retain(|id| !expired.contains(id));
        expired
    }

    pub fn clear(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.images.clear();
        inner.order.clear();
        inner.bytes = 0;
    }
}

/// Decoded PNG summary used by acceptance checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub distinct_colors: usize,
    pub non_background_pixels: usize,
}

/// Validate PNG bytes: signature, complete IEND chunk, valid dimensions,
/// actual decode, expected size and non-blank content.
pub fn decode_and_validate_png(
    bytes: &[u8],
    expected_size: Option<(u32, u32)>,
) -> Result<DecodedImage, ArtifactError> {
    const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    const IEND: [u8; 12] = [
        0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
    ];
    if bytes.len() < 8 || bytes[..8] != PNG_SIGNATURE {
        return Err(ArtifactError::Corrupt("missing PNG signature".to_string()));
    }
    if bytes.len() < 12 || !bytes.ends_with(&IEND) {
        return Err(ArtifactError::Truncated(
            "PNG does not end with a complete IEND chunk".to_string(),
        ));
    }
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder
        .read_info()
        .map_err(|error| ArtifactError::Corrupt(error.to_string()))?;
    let (info_width, info_height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if info_width == 0 || info_height == 0 {
        return Err(ArtifactError::InvalidDimensions(
            "PNG header has zero dimensions".to_string(),
        ));
    }
    checked_pixel_count(info_width, info_height, MAX_IMAGE_PIXELS)?;
    if let Some(expected) = expected_size
        && expected != (info_width, info_height)
    {
        return Err(ArtifactError::WrongSize {
            expected,
            actual: (info_width, info_height),
        });
    }
    let output_size = reader.output_buffer_size();
    if output_size > 128 * 1024 * 1024 {
        return Err(ArtifactError::TooLarge {
            bytes: output_size,
            limit: 128 * 1024 * 1024,
        });
    }
    let mut buffer = vec![0u8; output_size];
    let frame = reader.next_frame(&mut buffer).map_err(|error| {
        let text = error.to_string();
        match error {
            png::DecodingError::IoError(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
                ArtifactError::Truncated(text)
            }
            _ => ArtifactError::Corrupt(text),
        }
    })?;
    if frame.width != info_width || frame.height != info_height {
        return Err(ArtifactError::Corrupt(
            "decoded frame dimensions differ from header".to_string(),
        ));
    }
    let raw = &buffer[..frame.buffer_size()];
    let rgba = match frame.color_type {
        png::ColorType::Rgba => {
            if frame.bit_depth == png::BitDepth::Eight {
                raw.to_vec()
            } else {
                return Err(ArtifactError::Corrupt(
                    "unsupported 16-bit RGBA PNG".to_string(),
                ));
            }
        }
        png::ColorType::Rgb => {
            if frame.bit_depth != png::BitDepth::Eight {
                return Err(ArtifactError::Corrupt("unsupported RGB depth".to_string()));
            }
            let mut out = Vec::with_capacity(raw.len() / 3 * 4);
            for pixel in raw.as_chunks::<3>().0 {
                out.extend_from_slice(pixel);
                out.push(255);
            }
            out
        }
        png::ColorType::Grayscale => {
            if frame.bit_depth != png::BitDepth::Eight {
                return Err(ArtifactError::Corrupt(
                    "unsupported grayscale depth".to_string(),
                ));
            }
            let mut out = Vec::with_capacity(raw.len() * 4);
            for &value in raw {
                out.extend_from_slice(&[value, value, value, 255]);
            }
            out
        }
        _ => {
            return Err(ArtifactError::Corrupt(
                "unsupported PNG color type for visual evidence".to_string(),
            ));
        }
    };
    if rgba.len() != (info_width as usize) * (info_height as usize) * 4 {
        return Err(ArtifactError::Corrupt(
            "decoded RGBA length does not match dimensions".to_string(),
        ));
    }
    let mut colors = std::collections::HashSet::new();
    let mut background = None;
    let mut non_background = 0usize;
    for pixel in rgba.as_chunks::<4>().0 {
        let color = (pixel[0], pixel[1], pixel[2], pixel[3]);
        colors.insert(color);
        match background {
            None => background = Some(color),
            Some(bg) => {
                if color != bg {
                    non_background += 1;
                }
            }
        }
        if colors.len() > 65_536 {
            // Bound memory while still proving the image is not blank.
            colors.clear();
            colors.insert((0, 0, 0, 0));
        }
    }
    if colors.len() <= 1 && non_background == 0 {
        return Err(ArtifactError::Blank);
    }
    Ok(DecodedImage {
        width: info_width,
        height: info_height,
        rgba,
        distinct_colors: colors.len(),
        non_background_pixels: non_background,
    })
}

/// Acceptance validator: rejects blank, corrupt, truncated and wrong-size
/// PNGs. When glyph metadata is supplied, missing glyph coverage is refused
/// rather than accepted as a visual pass.
pub fn validate_image_evidence(
    bytes: &[u8],
    expected_size: Option<(u32, u32)>,
    missing_glyphs: Option<&[String]>,
) -> Result<DecodedImage, ArtifactError> {
    if let Some(missing) = missing_glyphs
        && !missing.is_empty()
    {
        return Err(ArtifactError::MissingGlyphs(missing.to_vec()));
    }
    decode_and_validate_png(bytes, expected_size)
}

/// Small standard base64 encoder for explicit MCP image content responses.
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Encode RGBA pixels as a deterministic PNG (no timestamp chunks).
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, ArtifactError> {
    let pixels = checked_pixel_count(width, height, MAX_IMAGE_PIXELS)?;
    if rgba.len() != pixels * 4 {
        return Err(ArtifactError::Corrupt(
            "RGBA buffer length does not match dimensions".to_string(),
        ));
    }
    let mut bytes = Vec::new();
    {
        let encoder = png::Encoder::new(&mut bytes, width, height);
        let mut encoder = encoder;
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Default);
        let mut writer = encoder
            .write_header()
            .map_err(|error| ArtifactError::Corrupt(error.to_string()))?;
        writer
            .write_image_data(rgba)
            .map_err(|error| ArtifactError::Corrupt(error.to_string()))?;
        writer
            .finish()
            .map_err(|error| ArtifactError::Corrupt(error.to_string()))?;
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ArtifactError::TooLarge {
            bytes: bytes.len(),
            limit: MAX_IMAGE_BYTES,
        });
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_png(
        width: u32,
        height: u32,
        fill: [u8; 4],
        dot: Option<(u32, u32, [u8; 4])>,
    ) -> Vec<u8> {
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&fill);
        }
        if let Some((x, y, color)) = dot {
            let index = ((y * width + x) * 4) as usize;
            rgba[index..index + 4].copy_from_slice(&color);
        }
        encode_png_rgba(width, height, &rgba).unwrap()
    }

    #[test]
    fn t072_validator_rejects_blank_corrupt_truncated_and_wrong_size() {
        assert_eq!(
            decode_and_validate_png(&tiny_png(4, 4, [0, 0, 0, 255], None), None)
                .unwrap_err()
                .code(),
            "image_blank"
        );
        let valid = tiny_png(4, 4, [10, 20, 30, 255], Some((1, 1, [255, 255, 255, 255])));
        assert!(decode_and_validate_png(&valid, Some((4, 4))).is_ok());
        assert_eq!(
            decode_and_validate_png(&valid, Some((5, 4)))
                .unwrap_err()
                .code(),
            "image_wrong_size"
        );
        assert_eq!(
            decode_and_validate_png(b"not a png", None)
                .unwrap_err()
                .code(),
            "image_corrupt"
        );
        let mut random = valid.clone();
        random[20] ^= 0xff;
        assert!(decode_and_validate_png(&random, None).is_err());
        let truncated = &valid[..valid.len() - 8];
        assert_eq!(
            decode_and_validate_png(truncated, None).unwrap_err().code(),
            "image_truncated"
        );
    }

    #[test]
    fn t072b_acceptance_rejects_missing_glyph_metadata() {
        let valid = tiny_png(4, 4, [10, 20, 30, 255], Some((0, 0, [255, 255, 255, 255])));
        let missing = vec!["中".to_string(), "文".to_string()];
        let error = validate_image_evidence(&valid, Some((4, 4)), Some(&missing)).unwrap_err();
        assert_eq!(error.code(), "missing_glyphs");
        assert!(error.to_json()["glyphs"].as_array().unwrap().len() == 2);
    }

    #[test]
    fn t073_pixel_budget_is_checked_before_allocation() {
        assert_eq!(
            checked_pixel_count(0, 10, MAX_IMAGE_PIXELS)
                .unwrap_err()
                .code(),
            "invalid_image_dimensions"
        );
        assert!(checked_pixel_count(5000, 4000, MAX_IMAGE_PIXELS).is_err());
        assert_eq!(
            checked_pixel_count(4000, 4000, MAX_IMAGE_PIXELS).unwrap(),
            16_000_000
        );
        assert!(checked_pixel_count(u32::MAX, u32::MAX, MAX_IMAGE_PIXELS).is_err());
    }

    #[test]
    fn t073b_session_capacity_evicts_old_and_invalidates_reference() {
        let first_bytes = tiny_png(2, 2, [1, 2, 3, 255], Some((0, 0, [9, 9, 9, 255])));
        let second_bytes = tiny_png(2, 2, [4, 5, 6, 255], Some((0, 0, [9, 9, 9, 255])));
        let unit = first_bytes.len().max(second_bytes.len());
        let store = ArtifactStore::new("sess-a").with_limits(unit, unit * 2);
        let first = store
            .insert("exp-1", "pty_render", first_bytes, 2, 2, json!({}))
            .unwrap();
        let second = store
            .insert("exp-1", "pty_render", second_bytes.clone(), 2, 2, json!({}))
            .unwrap();
        assert_eq!(store.bytes(), first.bytes + second.bytes);
        // A third insertion evicts the oldest.
        let _third = store
            .insert("exp-1", "pty_render", second_bytes, 2, 2, json!({}))
            .unwrap();
        assert_eq!(store.get(&first.id).unwrap_err().code(), "image_evicted");
        assert!(store.get(&second.id).is_ok());
        // Too large for one image is refused without inserting.
        let huge = vec![0u8; unit + 1];
        assert_eq!(
            store
                .insert("exp-1", "pty_render", huge, 2, 2, json!({}))
                .unwrap_err()
                .code(),
            "image_too_large"
        );
    }

    #[test]
    fn t074_cross_session_and_destroyed_owner_references_fail() {
        let owner = ArtifactStore::new("sess-a");
        let other = ArtifactStore::new("sess-b");
        let bytes = tiny_png(2, 2, [1, 1, 1, 255], Some((0, 0, [255, 0, 0, 255])));
        let artifact = owner
            .insert("exp-1", "pty_render", bytes, 2, 2, json!({"glyphs": 2}))
            .unwrap();
        assert!(owner.get(&artifact.id).is_ok());
        assert!(other.get(&artifact.id).is_err());
        assert!(other.get("sess-a:img-0001").unwrap_err().code() == "cross_session_image");
        assert_eq!(owner.remove_owner("exp-1"), 1);
        assert!(owner.get(&artifact.id).is_err());
    }

    #[test]
    fn t075_metadata_and_errors_do_not_include_paths_or_body() {
        let store = ArtifactStore::new("sess-a");
        let bytes = tiny_png(2, 2, [1, 1, 1, 255], Some((0, 0, [255, 0, 0, 255])));
        let artifact = store
            .insert(
                "exp-1",
                "pty_render",
                bytes,
                2,
                2,
                json!({"font_sha256": "abc", "glyphs_covered": 2, "sentinel": "REDACTED"}),
            )
            .unwrap();
        let described = artifact.describe();
        let text = described.to_string();
        assert!(!text.contains("/Users/"));
        assert!(!text.contains("PNG"));
        assert!(described.get("data").is_none());
        let listed = store.list();
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].to_string().contains("PNG"));
    }
}
