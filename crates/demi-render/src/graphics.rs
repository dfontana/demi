//! Inline images through kitty's Unicode placeholders: an image
//! is drawn by ordinary text cells (U+10EEEE plus row/column diacritics, its
//! id in a 256-colour foreground), so it scrolls, clips and is overwritten
//! like any other row. This module is pure: it builds the placeholder rows
//! and the escape bytes; the TUI decides whether the terminal supports them
//! and writes the bytes (transmit before the rows are drawn, delete once no
//! row refers to an image).
//!
//! Memory: images arrive base64-encoded and stay that way. Decoded pixels are
//! transient (a non-PNG is re-encoded as PNG once); prepared images live in a
//! byte-bounded process cache.

use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

pub use crate::model::Image;
use crate::selection::Row;
use crate::theme;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// The terminal confirmed kitty graphics. Cell size in pixels; 0 when the
/// terminal didn't report it (then 8×16 is assumed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Kitty {
    pub cell_width: u16,
    pub cell_height: u16,
}

/// An image never takes more rows than this; wider-than-tall images are
/// limited by the pane width instead.
const MAX_ROWS: usize = 30;
/// Read-result previews are thumbnails, not a second full-size image view.
pub(crate) const READ_PREVIEW_MAX_ROWS: usize = 6;
/// Keep previews from becoming panoramic in exceptionally wide chat panes.
pub(crate) const READ_PREVIEW_MAX_COLS: usize = 48;
const READ_PREVIEW_MAX_PIXEL_WIDTH: u32 = 768;
const READ_PREVIEW_MAX_PIXEL_HEIGHT: u32 = 192;
/// Maximum width or height accepted from an image header.
const MAX_IMAGE_DIMENSION: u32 = 16_384;
const TOO_LARGE_TO_SHOW: &str = "too large to show";
/// Maximum number of image dimensions retained for summaries.
const DIMENSION_CACHE_ENTRY_LIMIT: usize = 1_024;
/// Prepared (PNG) images kept for reuse across re-renders.
const PREPARED_CACHE_BYTE_LIMIT: usize = 64 << 20;
const PREPARED_CACHE_ENTRY_LIMIT: usize = 512;
/// Bytes of decoded pixels a single image may allocate.
const DECODE_ALLOC: u64 = 128 << 20;
/// Number of distinct placement ids representable by the placeholder encoding.
const PLACEMENT_ID_COUNT: u32 = 255 * 256;
/// Maximum number of image/size placement ids retained for reuse.
const PLACEMENT_CACHE_ENTRY_LIMIT: usize = 4_096;
/// Assumed cell metrics when the terminal doesn't report them.
const FALLBACK_CELL_WIDTH: u16 = 8;
const FALLBACK_CELL_HEIGHT: u16 = 16;
const PLACEHOLDER: char = '\u{10EEEE}';
/// Base64 bytes per transmission chunk (the protocol's maximum, a multiple of 4).
const CHUNK: usize = 4096;

/// kitty's `rowcolumn-diacritics.txt`: diacritic `n` encodes row/column `n`.
#[rustfmt::skip]
const DIACRITICS: [char; 297] = [
    '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}',
    '\u{0346}', '\u{034A}', '\u{034B}', '\u{034C}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}',
    '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}',
    '\u{036A}', '\u{036B}', '\u{036C}', '\u{036D}', '\u{036E}', '\u{036F}', '\u{0483}', '\u{0484}',
    '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}', '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}',
    '\u{0598}', '\u{0599}', '\u{059C}', '\u{059D}', '\u{059E}', '\u{059F}', '\u{05A0}', '\u{05A1}',
    '\u{05A8}', '\u{05A9}', '\u{05AB}', '\u{05AC}', '\u{05AF}', '\u{05C4}', '\u{0610}', '\u{0611}',
    '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}', '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}',
    '\u{0659}', '\u{065A}', '\u{065B}', '\u{065D}', '\u{065E}', '\u{06D6}', '\u{06D7}', '\u{06D8}',
    '\u{06D9}', '\u{06DA}', '\u{06DB}', '\u{06DC}', '\u{06DF}', '\u{06E0}', '\u{06E1}', '\u{06E2}',
    '\u{06E4}', '\u{06E7}', '\u{06E8}', '\u{06EB}', '\u{06EC}', '\u{0730}', '\u{0732}', '\u{0733}',
    '\u{0735}', '\u{0736}', '\u{073A}', '\u{073D}', '\u{073F}', '\u{0740}', '\u{0741}', '\u{0743}',
    '\u{0745}', '\u{0747}', '\u{0749}', '\u{074A}', '\u{07EB}', '\u{07EC}', '\u{07ED}', '\u{07EE}',
    '\u{07EF}', '\u{07F0}', '\u{07F1}', '\u{07F3}', '\u{0816}', '\u{0817}', '\u{0818}', '\u{0819}',
    '\u{081B}', '\u{081C}', '\u{081D}', '\u{081E}', '\u{081F}', '\u{0820}', '\u{0821}', '\u{0822}',
    '\u{0823}', '\u{0825}', '\u{0826}', '\u{0827}', '\u{0829}', '\u{082A}', '\u{082B}', '\u{082C}',
    '\u{082D}', '\u{0951}', '\u{0953}', '\u{0954}', '\u{0F82}', '\u{0F83}', '\u{0F86}', '\u{0F87}',
    '\u{135D}', '\u{135E}', '\u{135F}', '\u{17DD}', '\u{193A}', '\u{1A17}', '\u{1A75}', '\u{1A76}',
    '\u{1A77}', '\u{1A78}', '\u{1A79}', '\u{1A7A}', '\u{1A7B}', '\u{1A7C}', '\u{1B6B}', '\u{1B6D}',
    '\u{1B6E}', '\u{1B6F}', '\u{1B70}', '\u{1B71}', '\u{1B72}', '\u{1B73}', '\u{1CD0}', '\u{1CD1}',
    '\u{1CD2}', '\u{1CDA}', '\u{1CDB}', '\u{1CE0}', '\u{1DC0}', '\u{1DC1}', '\u{1DC3}', '\u{1DC4}',
    '\u{1DC5}', '\u{1DC6}', '\u{1DC7}', '\u{1DC8}', '\u{1DC9}', '\u{1DCB}', '\u{1DCC}', '\u{1DD1}',
    '\u{1DD2}', '\u{1DD3}', '\u{1DD4}', '\u{1DD5}', '\u{1DD6}', '\u{1DD7}', '\u{1DD8}', '\u{1DD9}',
    '\u{1DDA}', '\u{1DDB}', '\u{1DDC}', '\u{1DDD}', '\u{1DDE}', '\u{1DDF}', '\u{1DE0}', '\u{1DE1}',
    '\u{1DE2}', '\u{1DE3}', '\u{1DE4}', '\u{1DE5}', '\u{1DE6}', '\u{1DFE}', '\u{20D0}', '\u{20D1}',
    '\u{20D4}', '\u{20D5}', '\u{20D6}', '\u{20D7}', '\u{20DB}', '\u{20DC}', '\u{20E1}', '\u{20E7}',
    '\u{20E9}', '\u{20F0}', '\u{2CEF}', '\u{2CF0}', '\u{2CF1}', '\u{2DE0}', '\u{2DE1}', '\u{2DE2}',
    '\u{2DE3}', '\u{2DE4}', '\u{2DE5}', '\u{2DE6}', '\u{2DE7}', '\u{2DE8}', '\u{2DE9}', '\u{2DEA}',
    '\u{2DEB}', '\u{2DEC}', '\u{2DED}', '\u{2DEE}', '\u{2DEF}', '\u{2DF0}', '\u{2DF1}', '\u{2DF2}',
    '\u{2DF3}', '\u{2DF4}', '\u{2DF5}', '\u{2DF6}', '\u{2DF7}', '\u{2DF8}', '\u{2DF9}', '\u{2DFA}',
    '\u{2DFB}', '\u{2DFC}', '\u{2DFD}', '\u{2DFE}', '\u{2DFF}', '\u{A66F}', '\u{A67C}', '\u{A67D}',
    '\u{A6F0}', '\u{A6F1}', '\u{A8E0}', '\u{A8E1}', '\u{A8E2}', '\u{A8E3}', '\u{A8E4}', '\u{A8E5}',
    '\u{A8E6}', '\u{A8E7}', '\u{A8E8}', '\u{A8E9}', '\u{A8EA}', '\u{A8EB}', '\u{A8EC}', '\u{A8ED}',
    '\u{A8EE}', '\u{A8EF}', '\u{A8F0}', '\u{A8F1}', '\u{AAB0}', '\u{AAB2}', '\u{AAB3}', '\u{AAB7}',
    '\u{AAB8}', '\u{AABE}', '\u{AABF}', '\u{AAC1}', '\u{FE20}', '\u{FE21}', '\u{FE22}', '\u{FE23}',
    '\u{FE24}', '\u{FE25}', '\u{FE26}', '\u{10A0F}', '\u{10A38}', '\u{1D185}', '\u{1D186}', '\u{1D187}',
    '\u{1D188}', '\u{1D189}', '\u{1D1AA}', '\u{1D1AB}', '\u{1D1AC}', '\u{1D1AD}', '\u{1D242}', '\u{1D243}',
    '\u{1D244}',
];

/// An image ready for kitty: PNG, base64-encoded.
#[derive(Debug)]
pub struct Png {
    pub width: u32,
    pub height: u32,
    source_width: u32,
    source_height: u32,
    base64: Arc<str>,
    key: u64,
}

impl Png {
    /// From encoded PNG bytes whose size is known (merman's raster plan).
    pub(crate) fn from_bytes(bytes: &[u8], width: u32, height: u32, key: u64) -> Png {
        Png {
            width,
            height,
            source_width: width,
            source_height: height,
            base64: STANDARD.encode(bytes).into(),
            key,
        }
    }
}

/// One image shown at one size: placeholder rows refer to `id`.
#[derive(Debug)]
pub struct Placement {
    pub id: u32,
    pub cols: u16,
    pub rows: u16,
    pub png: Arc<Png>,
}

/// Where rendering records the placements its rows refer to; `None` when
/// graphics are off.
pub(crate) struct Gfx<'a> {
    pub kitty: Kitty,
    pub placed: &'a mut Vec<Arc<Placement>>,
}

pub(crate) fn key_of(parts: &[&str]) -> u64 {
    let mut h = DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

#[derive(Default)]
struct Cache {
    map: HashMap<u64, Result<Arc<Png>, String>>,
    order: VecDeque<u64>,
    bytes: usize,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));
type Dims = HashMap<u64, Result<(u32, u32), String>>;
static DIMS: LazyLock<Mutex<Dims>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// A prepared image from the cache, or `make`'s result (computed outside the
/// lock, then cached; failures too, so a bad image isn't retried each render).
pub(crate) fn cached(
    key: u64,
    make: impl FnOnce() -> Result<Png, String>,
) -> Result<Arc<Png>, String> {
    if let Some(hit) = CACHE
        .lock()
        .ok()
        .and_then(|cache| cache.map.get(&key).cloned())
    {
        return hit;
    }
    let made = make().map(Arc::new);
    if let Ok(mut cache) = CACHE.lock() {
        let size = made.as_ref().map_or(0, |p| p.base64.len());
        while (cache.bytes + size > PREPARED_CACHE_BYTE_LIMIT
            || cache.order.len() >= PREPARED_CACHE_ENTRY_LIMIT)
            && let Some(old) = cache.order.pop_front()
        {
            if let Some(Ok(p)) = cache.map.remove(&old) {
                cache.bytes -= p.base64.len();
            }
        }
        if cache.map.insert(key, made.clone()).is_none() {
            cache.order.push_back(key);
            cache.bytes += size;
        }
    }
    made
}

fn decode(data: &str) -> Result<Vec<u8>, String> {
    STANDARD
        .decode(data.trim())
        .map_err(|e| format!("bad base64: {e}"))
}

fn clean_base64(data: &str) -> bool {
    data.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

fn reader(bytes: &[u8]) -> Result<::image::ImageReader<Cursor<&[u8]>>, String> {
    let mut r = ::image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = ::image::Limits::default();
    limits.max_alloc = Some(DECODE_ALLOC);
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    r.limits(limits);
    Ok(r)
}

/// Shared empty-payload validation and image identity for the independent
/// dimensions and prepared-image caches.
fn image_key(img: &Image) -> Result<u64, String> {
    if img.data.is_empty() {
        return Err(TOO_LARGE_TO_SHOW.into());
    }
    Ok(key_of(&[&img.mime, &img.data]))
}

/// Pixel size, read from the image header.
fn dimensions(img: &Image) -> Result<(u32, u32), String> {
    let key = image_key(img)?;
    if let Some(hit) = DIMS.lock().ok().and_then(|dims| dims.get(&key).cloned()) {
        return hit;
    }
    let dims = decode(&img.data).and_then(|bytes| {
        reader(&bytes)?
            .into_dimensions()
            .map_err(|e| format!("unreadable: {e}"))
    });
    if let Ok(mut map) = DIMS.lock() {
        if map.len() >= DIMENSION_CACHE_ENTRY_LIMIT {
            map.clear();
        }
        map.insert(key, dims.clone());
    }
    dims
}

/// Once the stricter read path disproves header-only dimensions, retain only
/// that bounded source-level failure so a later folded heading stays honest.
fn remember_read_error(image_key: u64, error: &str) {
    let detail = if error == TOO_LARGE_TO_SHOW {
        TOO_LARGE_TO_SHOW
    } else {
        "unreadable"
    };
    if let Ok(mut dims) = DIMS.lock() {
        if dims.len() >= DIMENSION_CACHE_ENTRY_LIMIT {
            dims.clear();
        }
        dims.insert(image_key, Err(detail.to_owned()));
    }
}

/// The image as PNG for kitty. A clean base64 PNG is used as it is; anything
/// else is decoded (bounded) and re-encoded, and the pixels are dropped.
pub fn prepare(img: &Image) -> Result<Arc<Png>, String> {
    let key = image_key(img)?;
    cached(key, || {
        let bytes = decode(&img.data)?;
        let reader = reader(&bytes)?;
        if reader.format() == Some(::image::ImageFormat::Png) && clean_base64(img.data.trim()) {
            let (width, height) = reader.into_dimensions().map_err(|e| e.to_string())?;
            return Ok(Png {
                width,
                height,
                source_width: width,
                source_height: height,
                base64: img.data.trim().into(),
                key,
            });
        }
        let pixels = reader.decode().map_err(|e| format!("unreadable: {e}"))?;
        let (width, height) = (pixels.width(), pixels.height());
        let mut png = Vec::new();
        pixels
            .write_to(&mut Cursor::new(&mut png), ::image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        Ok(Png::from_bytes(&png, width, height, key))
    })
}

fn cache_key(tag: &str, image_key: u64, suffix: &[String]) -> u64 {
    let image_key = image_key.to_string();
    let mut parts = vec![tag, image_key.as_str()];
    parts.extend(suffix.iter().map(String::as_str));
    key_of(&parts)
}

fn decode_checked(
    img: &Image,
) -> Result<(Option<::image::ImageFormat>, ::image::DynamicImage), String> {
    let bytes = decode(&img.data)?;
    let reader = reader(&bytes)?;
    let format = reader.format();
    // Some PNG decoders accept a missing IEND CRC because they stop after the
    // last frame. Reject that cheap, common truncation before rendering.
    if format == Some(::image::ImageFormat::Png)
        && !bytes.ends_with(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82])
    {
        return Err("unreadable: missing PNG end chunk".into());
    }
    let pixels = reader.decode().map_err(|e| format!("unreadable: {e}"))?;
    Ok((format, pixels))
}

/// Strict full-resolution preparation for an expanded All read. This separate
/// cache key prevents a previously header-only PNG fast-path from bypassing
/// the validation required by this route.
pub(crate) fn prepare_read_image(img: &Image) -> Result<Arc<Png>, String> {
    let image_key = image_key(img)?;
    let cache_key = cache_key("read-full-validated-v1", image_key, &[]);
    let prepared = cached(cache_key, || {
        let (format, pixels) = decode_checked(img)?;
        let (width, height) = (pixels.width(), pixels.height());
        if format == Some(::image::ImageFormat::Png) && clean_base64(img.data.trim()) {
            return Ok(Png {
                width,
                height,
                source_width: width,
                source_height: height,
                base64: img.data.trim().into(),
                key: image_key,
            });
        }
        let mut png = Vec::new();
        pixels
            .write_to(&mut Cursor::new(&mut png), ::image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        Ok(Png::from_bytes(&png, width, height, image_key))
    });
    if let Err(error) = &prepared {
        remember_read_error(image_key, error);
    }
    prepared
}

/// Strictly validate and prepare a bounded raster only when pixels are actually
/// requested. The result is cached by source and cell metrics; large originals
/// are not retained as per-read full-resolution PNGs merely to draw thumbnails.
pub(crate) fn prepare_read_preview(img: &Image, kitty: Kitty) -> Result<Arc<Png>, String> {
    let image_key = image_key(img)?;
    let suffix = [kitty.cell_width.to_string(), kitty.cell_height.to_string()];
    let prepare_key = cache_key("read-preview-raster-v1", image_key, &suffix);
    let prepared = cached(prepare_key, || {
        let (format, pixels) = decode_checked(img)?;
        let (source_width, source_height) = (pixels.width(), pixels.height());
        let cell_width = u32::from(if kitty.cell_width == 0 {
            FALLBACK_CELL_WIDTH
        } else {
            kitty.cell_width
        });
        let cell_height = u32::from(if kitty.cell_height == 0 {
            FALLBACK_CELL_HEIGHT
        } else {
            kitty.cell_height
        });
        let max_width =
            (READ_PREVIEW_MAX_COLS as u32 * cell_width).clamp(1, READ_PREVIEW_MAX_PIXEL_WIDTH);
        let max_height =
            (READ_PREVIEW_MAX_ROWS as u32 * cell_height).clamp(1, READ_PREVIEW_MAX_PIXEL_HEIGHT);
        let needs_resize = source_width > max_width || source_height > max_height;
        let small_source = img.data.len() <= (1 << 20);
        if !needs_resize && small_source {
            if format == Some(::image::ImageFormat::Png) && clean_base64(img.data.trim()) {
                return Ok(Png {
                    width: source_width,
                    height: source_height,
                    source_width,
                    source_height,
                    base64: img.data.trim().into(),
                    key: image_key,
                });
            }
            let mut png = Vec::new();
            pixels
                .write_to(&mut Cursor::new(&mut png), ::image::ImageFormat::Png)
                .map_err(|e| e.to_string())?;
            return Ok(Png::from_bytes(
                &png,
                source_width,
                source_height,
                image_key,
            ));
        }
        let raster = pixels.thumbnail(max_width, max_height);
        let (width, height) = (raster.width(), raster.height());
        let mut png = Vec::new();
        raster
            .write_to(&mut Cursor::new(&mut png), ::image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        let raster_key = cache_key(
            "read-preview-thumbnail-v1",
            image_key,
            &[kitty.cell_width.to_string(), kitty.cell_height.to_string()],
        );
        let mut prepared = Png::from_bytes(&png, width, height, raster_key);
        prepared.source_width = source_width;
        prepared.source_height = source_height;
        Ok(prepared)
    });
    if let Err(error) = &prepared {
        remember_read_error(image_key, error);
    }
    prepared
}

/// `image/png 800×600` (or why it can't be shown), for summaries and labels.
pub fn describe(img: &Image) -> String {
    match dimensions(img) {
        Ok((w, h)) => format!("{} {w}×{h}", img.mime),
        Err(e) => format!("{}, {e}", img.mime),
    }
}

/// A summary for the source image. Without an active pixel preview, the
/// ordinary bounded header parser reports file dimensions; a requested but
/// rejected preview replaces those with an honest error.
pub(crate) fn describe_read_preview(
    img: &Image,
    prepared: Option<&Result<Arc<Png>, String>>,
) -> String {
    match prepared {
        Some(Ok(png)) => format!("{} {}×{}", img.mime, png.source_width, png.source_height),
        Some(Err(error)) => format!("{}, {}", img.mime, preview_error(error)),
        None => describe(img),
    }
}

fn preview_error(error: &str) -> &str {
    if error == TOO_LARGE_TO_SHOW {
        TOO_LARGE_TO_SHOW
    } else {
        "unreadable"
    }
}

/// One physical row for a textual image fallback: previews are bounded even
/// in a very narrow pane. The compact header already carries the full summary.
fn preview_fallback(img: &Image, width: usize, detail: &str) -> Vec<Row> {
    if width == 0 {
        Vec::new()
    } else {
        let detail = if detail.starts_with(&img.mime) {
            detail.to_owned()
        } else {
            format!("{}, {detail}", img.mime)
        };
        vec![Row::image(crate::wrap::truncate(
            Line::styled(format!("[image: {detail}]"), theme::MUTED_ITALIC),
            width,
        ))]
    }
}

/// A bounded read-result thumbnail, with an honest text fallback when the
/// terminal cannot draw it or the payload fails strict validation.
pub(crate) fn read_preview_lines(
    img: &Image,
    prepared: Option<&Result<Arc<Png>, String>>,
    width: usize,
    mut gfx: Option<&mut Gfx<'_>>,
    text_fallback_without_graphics: bool,
) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    match (prepared, gfx.as_mut()) {
        (Some(Ok(png)), Some(gfx)) => place_with_limits(
            Arc::clone(png),
            width,
            gfx,
            READ_PREVIEW_MAX_ROWS,
            Some(READ_PREVIEW_MAX_COLS),
        ),
        (Some(Err(error)), _) => preview_fallback(img, width, preview_error(error)),
        (None, None) if text_fallback_without_graphics => {
            preview_fallback(img, width, &describe_read_preview(img, None))
        }
        _ => Vec::new(),
    }
}

/// Strict image output for an expanded All read. It retains the renderer's
/// normal width/row fit limits, unlike the compact thumbnail routes.
pub(crate) fn read_image_lines(
    img: &Image,
    prepared: Option<&Result<Arc<Png>, String>>,
    width: usize,
    mut gfx: Option<&mut Gfx<'_>>,
) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    match (prepared, gfx.as_mut()) {
        (Some(Ok(png)), Some(gfx)) => place_with_max_rows(Arc::clone(png), width, gfx, MAX_ROWS),
        (Some(Err(error)), _) => preview_fallback(img, width, preview_error(error)),
        (None, None) => preview_fallback(img, width, &describe_read_preview(img, None)),
        _ => Vec::new(),
    }
}

/// The text row shown instead of an image.
pub(crate) fn label(img: &Image, width: usize) -> Vec<Line<'static>> {
    crate::wrap::wrap_line(
        Line::from(Span::styled(
            format!("[image: {}]", describe(img)),
            theme::MUTED_ITALIC,
        )),
        width,
    )
}

/// An image's rows: placeholders when graphics are on and it can be
/// prepared, else a one-line [`label`].
pub(crate) fn lines(img: &Image, width: usize, gfx: Option<&mut Gfx<'_>>) -> Vec<Row> {
    match gfx.map(|g| prepare(img).map(|png| place(png, width, g))) {
        Some(Ok(rows)) => rows,
        _ => label(img, width).into_iter().map(Row::image).collect(),
    }
}

/// Columns × rows for `png` in a pane `width` columns wide: its natural size
/// (one image pixel per screen pixel), shrunk to the width and [`MAX_ROWS`].
/// kitty fits the image into this box keeping its aspect ratio.
fn fit(png: &Png, width: usize, kitty: Kitty) -> (u16, u16) {
    fit_with_limits(png, width, kitty, MAX_ROWS, None)
}

fn fit_with_limits(
    png: &Png,
    width: usize,
    kitty: Kitty,
    max_rows: usize,
    max_width: Option<usize>,
) -> (u16, u16) {
    let or_fallback = |cell: u16, fallback: u16| u64::from(if cell == 0 { fallback } else { cell });
    let cw = or_fallback(kitty.cell_width, FALLBACK_CELL_WIDTH);
    let ch = or_fallback(kitty.cell_height, FALLBACK_CELL_HEIGHT);
    let (w, h) = (u64::from(png.width.max(1)), u64::from(png.height.max(1)));
    let max_cols = width
        .min(DIACRITICS.len())
        .min(max_width.unwrap_or(usize::MAX))
        .max(1) as u64;
    let mut cols = w.div_ceil(cw).clamp(1, max_cols);
    let mut rows = (cols * cw * h).div_ceil(w * ch).max(1);
    let max_rows = max_rows.max(1) as u64;
    if rows > max_rows {
        rows = max_rows;
        cols = (rows * ch * w / (h * cw)).clamp(1, max_cols);
    }
    (cols as u16, rows as u16)
}

static NEXT_ID: AtomicU32 = AtomicU32::new(0);
/// (image, columns, rows) → id.
type Ids = HashMap<(u64, u16, u16), u32>;
static IDS: LazyLock<Mutex<Ids>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Ids fit the placeholder encoding: the low byte (1..=255) is the 256-colour
/// foreground, the high byte the third diacritic. 65,280 ids, then they wrap.
fn encode_id(n: u32) -> u32 {
    let n = n % PLACEMENT_ID_COUNT;
    ((n / 255) << 24) | (n % 255 + 1)
}

/// The same image at the same size keeps its id across re-renders (a
/// streaming message re-renders whole), so it's transmitted once.
fn id_for(key: u64, cols: u16, rows: u16) -> u32 {
    let fresh = || encode_id(NEXT_ID.fetch_add(1, Ordering::Relaxed));
    let Ok(mut ids) = IDS.lock() else {
        return fresh();
    };
    if ids.len() >= PLACEMENT_CACHE_ENTRY_LIMIT {
        ids.clear();
    }
    *ids.entry((key, cols, rows)).or_insert_with(fresh)
}

/// Placeholder rows for `png` at most `width` columns wide, recording the
/// placement they refer to.
pub(crate) fn place(png: Arc<Png>, width: usize, gfx: &mut Gfx<'_>) -> Vec<Row> {
    place_with_max_rows(png, width, gfx, MAX_ROWS)
}

fn place_with_max_rows(
    png: Arc<Png>,
    width: usize,
    gfx: &mut Gfx<'_>,
    max_rows: usize,
) -> Vec<Row> {
    place_with_limits(png, width, gfx, max_rows, None)
}

fn place_with_limits(
    png: Arc<Png>,
    width: usize,
    gfx: &mut Gfx<'_>,
    max_rows: usize,
    max_width: Option<usize>,
) -> Vec<Row> {
    let (cols, rows) = if max_width.is_none() && max_rows == MAX_ROWS {
        fit(&png, width, gfx.kitty)
    } else {
        fit_with_limits(&png, width, gfx.kitty, max_rows, max_width)
    };
    let id = id_for(png.key, cols, rows);
    let lines = placeholder_rows(id, cols, rows)
        .into_iter()
        .map(Row::image)
        .collect();
    gfx.placed.push(Arc::new(Placement {
        id,
        cols,
        rows,
        png,
    }));
    lines
}

/// The rows that display image `id` over `cols`×`rows` cells. Every cell
/// carries its row, column and high-byte diacritics, so any subset of rows
/// (scrolled, clipped, partly covered) still draws the right part.
pub fn placeholder_rows(id: u32, cols: u16, rows: u16) -> Vec<Line<'static>> {
    let style = Style::new().fg(Color::Indexed((id & 0xff) as u8));
    let high = DIACRITICS[(id >> 24) as usize];
    (0..usize::from(rows))
        .map(|r| {
            let mut s = String::with_capacity(usize::from(cols) * 10);
            for &col in &DIACRITICS[..usize::from(cols)] {
                s.push(PLACEHOLDER);
                s.push(DIACRITICS[r]);
                s.push(col);
                s.push(high);
            }
            Line::from(Span::styled(s, style))
        })
        .collect()
}

/// Whether a rendered row draws (part of) an image; such rows keep their
/// style untouched (kitty reserves other attributes).
pub fn is_image_row(line: &Line<'_>) -> bool {
    line.spans
        .iter()
        .any(|s| s.content.starts_with(PLACEHOLDER))
}

/// Transmit the image and create its virtual placement, quietly (`q=2`: the
/// terminal sends no reply that could reach key input).
pub fn transmit(p: &Placement) -> Vec<u8> {
    let data = p.png.base64.as_bytes();
    let chunks: Vec<&[u8]> = data.chunks(CHUNK).collect();
    let mut out = Vec::with_capacity(data.len() + chunks.len() * 32 + 64);
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        if i == 0 {
            out.extend_from_slice(
                format!(
                    "\x1b_Ga=T,U=1,f=100,t=d,i={},c={},r={},q=2,m={more};",
                    p.id, p.cols, p.rows
                )
                .as_bytes(),
            );
        } else {
            out.extend_from_slice(format!("\x1b_Gm={more},q=2;").as_bytes());
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

/// Delete an image and free its data.
pub fn delete(id: u32) -> Vec<u8> {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    fn png(width: u32, height: u32) -> Png {
        Png {
            width,
            height,
            source_width: width,
            source_height: height,
            base64: "QUJD".into(),
            key: 7,
        }
    }

    #[test]
    fn placeholder_cells_are_one_column_and_encode_row_column_and_id() {
        let id = (2 << 24) | 42;
        let rows = placeholder_rows(id, 3, 2);
        assert_eq!(rows.len(), 2);
        for (r, line) in rows.iter().enumerate() {
            assert_eq!(line.width(), 3);
            assert_eq!(line.spans[0].style.fg, Some(Color::Indexed(42)));
            let s = line.spans[0].content.as_ref();
            assert_eq!(s.width(), 3);
            let cells: Vec<Vec<char>> = s
                .split(PLACEHOLDER)
                .skip(1)
                .map(|c| c.chars().collect())
                .collect();
            assert_eq!(cells.len(), 3);
            for (c, marks) in cells.iter().enumerate() {
                assert_eq!(marks, &[DIACRITICS[r], DIACRITICS[c], DIACRITICS[2]]);
            }
            assert!(is_image_row(line));
        }
        // kitty's documented example: row 1, column 0 of image 42 with high byte 2.
        assert!(
            rows[1].spans[0]
                .content
                .starts_with("\u{10EEEE}\u{030D}\u{0305}\u{030E}")
        );
    }

    #[test]
    fn fit_keeps_natural_size_then_shrinks_to_width_and_row_cap() {
        let k = Kitty {
            cell_width: 10,
            cell_height: 20,
        };
        assert_eq!(fit(&png(100, 40), 80, k), (10, 2));
        // Wider than the pane: the pane width, rows by aspect ratio.
        assert_eq!(fit(&png(2000, 400), 50, k), (50, 5));
        // Tall: capped rows, columns shrunk to keep the aspect ratio.
        assert_eq!(fit(&png(400, 4000), 80, k), (6, MAX_ROWS as u16));
        // Unknown cell size assumes 8×16.
        assert_eq!(fit(&png(80, 32), 80, Kitty::default()), (10, 2));
        assert_eq!(fit(&png(1, 1), 0, k), (1, 1));
    }

    #[test]
    fn transmission_is_quiet_chunked_and_creates_a_virtual_placement() {
        let data = "A".repeat(CHUNK + 8);
        let p = Placement {
            id: 5,
            cols: 4,
            rows: 2,
            png: Arc::new(Png {
                width: 1,
                height: 1,
                source_width: 1,
                source_height: 1,
                base64: data.clone().into(),
                key: 1,
            }),
        };
        let mut want = format!(
            "\x1b_Ga=T,U=1,f=100,t=d,i=5,c=4,r=2,q=2,m=1;{}\x1b\\",
            &data[..CHUNK]
        );
        want.push_str(&format!("\x1b_Gm=0,q=2;{}\x1b\\", &data[CHUNK..]));
        assert_eq!(String::from_utf8(transmit(&p)).unwrap(), want);
        assert_eq!(delete(5), b"\x1b_Ga=d,d=I,i=5,q=2\x1b\\");
    }

    fn encoded(format: ::image::ImageFormat, w: u32, h: u32) -> String {
        let img = ::image::RgbImage::from_pixel(w, h, ::image::Rgb([200, 10, 10]));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), format).unwrap();
        STANDARD.encode(out)
    }

    #[test]
    fn png_passes_through_and_other_formats_become_png() {
        let png = Image {
            mime: "image/png".into(),
            data: encoded(::image::ImageFormat::Png, 12, 7),
        };
        let p = prepare(&png).unwrap();
        assert_eq!((p.width, p.height), (12, 7));
        assert_eq!(&*p.base64, png.data);
        assert_eq!(describe(&png), "image/png 12×7");

        let jpeg = Image {
            mime: "image/jpeg".into(),
            data: encoded(::image::ImageFormat::Jpeg, 9, 5),
        };
        let p = prepare(&jpeg).unwrap();
        assert_eq!((p.width, p.height), (9, 5));
        let bytes = STANDARD.decode(&*p.base64).unwrap();
        assert!(bytes.starts_with(b"\x89PNG"));
    }

    #[test]
    fn unusable_images_explain_themselves() {
        let empty = Image {
            mime: "image/png".into(),
            data: String::new(),
        };
        assert_eq!(describe(&empty), "image/png, too large to show");
        assert_eq!(prepare(&empty).unwrap_err(), "too large to show");
        let junk = Image {
            mime: "image/webp".into(),
            data: "bm90IGFuIGltYWdl".into(),
        };
        assert!(describe(&junk).starts_with("image/webp, unreadable"));
        assert!(prepare(&junk).is_err());
        let text = label(&junk, 80);
        assert!(
            text[0]
                .to_string()
                .starts_with("[image: image/webp, unreadable")
        );
    }
}
