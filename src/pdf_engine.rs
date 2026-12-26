use anyhow::{anyhow, bail, Context, Result};
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageReader, RgbImage};
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream, StringFormat};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub type CancelFlag = Arc<AtomicBool>;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Default)]
pub struct PdfMetadata {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    pub creator: String,
    pub producer: String,
}

#[derive(Debug, Clone)]
pub struct PdfInfo {
    pub page_count: usize,
    pub version: String,
    pub file_size_bytes: u64,
    pub is_encrypted: bool,
    pub metadata: PdfMetadata,
    pub page_sizes_pt: Vec<(f32, f32)>,
    pub bookmarks: Vec<Bookmark>,
}

/// Hierarchical bookmark (outline) entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub title: String,
    pub page: u32,
    pub children: Vec<Bookmark>,
}

impl Bookmark {
    pub fn new(title: String, page: u32) -> Self {
        Self {
            title,
            page,
            children: Vec::new(),
        }
    }
}

/// Flatten a tree of Bookmarks into a flat list of (title, page) tuples.
pub fn flatten_bookmarks(bookmarks: &[Bookmark]) -> Vec<(String, u32)> {
    let mut result = Vec::new();
    fn walk(bm: &Bookmark, out: &mut Vec<(String, u32)>) {
        out.push((bm.title.clone(), bm.page));
        for child in &bm.children {
            walk(child, out);
        }
    }
    for bm in bookmarks {
        walk(bm, &mut result);
    }
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionLevel {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageSizePreset {
    FitToImage,
    A4,
    Letter,
}

#[derive(Debug, Clone)]
pub struct PageTransform {
    /// 1-based original page number
    pub original_page: u32,
    /// Additional clockwise rotation in degrees (0, 90, 180, 270)
    pub rotation_delta: i32,
}

#[derive(Debug, Clone)]
pub struct WatermarkOptions {
    pub text: String,
    pub font_size: f32,
    pub angle_deg: f32,
    pub opacity: f32,
    pub add_page_numbers: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    Reverse,
    OddFirst,
    EvenFirst,
}

#[derive(Debug, Clone)]
pub struct PdfCompareReport {
    pub pages_a: usize,
    pub pages_b: usize,
    pub size_a: u64,
    pub size_b: u64,
    pub version_a: String,
    pub version_b: String,
    pub differences: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
struct PageGeometry {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    raw_w: f32,
    raw_h: f32,
    rotate: i32,
}

impl PageGeometry {
    fn visual_size(self) -> (f32, f32) {
        if self.rotate == 90 || self.rotate == 270 {
            (self.raw_h, self.raw_w)
        } else {
            (self.raw_w, self.raw_h)
        }
    }
}

/// Check an optional cancellation token and return an explicit cancellation error.
pub fn check_cancel(cancel: Option<&AtomicBool>) -> Result<()> {
    if let Some(flag) = cancel {
        if flag.load(Ordering::Relaxed) {
            bail!("Operation cancelled by user.");
        }
    }
    Ok(())
}

/// Format byte size into human-readable string.
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

/// Parse a page range string like "1-3, 5, 7-9" into unique 1-based page numbers.
pub fn parse_page_ranges(expr: &str, max_pages: u32) -> Result<Vec<u32>> {
    if max_pages == 0 {
        bail!("PDF has no pages");
    }
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Ok((1..=max_pages).collect());
    }

    let mut pages = Vec::new();
    let mut seen = HashSet::new();

    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = token.split_once('-') {
            let start: u32 = start_s
                .trim()
                .parse()
                .with_context(|| format!("Invalid start page in '{}'", token))?;
            let end: u32 = end_s
                .trim()
                .parse()
                .with_context(|| format!("Invalid end page in '{}'", token))?;
            if start == 0 || end == 0 || start > end || end > max_pages {
                bail!(
                    "Page range '{}' is out of bounds (1..={})",
                    token,
                    max_pages
                );
            }
            for p in start..=end {
                if seen.insert(p) {
                    pages.push(p);
                }
            }
        } else {
            let p: u32 = token
                .parse()
                .with_context(|| format!("Invalid page number '{}'", token))?;
            if p == 0 || p > max_pages {
                bail!("Page {} is out of bounds (1..={})", p, max_pages);
            }
            if seen.insert(p) {
                pages.push(p);
            }
        }
    }

    if pages.is_empty() {
        bail!("No valid pages specified");
    }
    Ok(pages)
}

/// Validate page range expression for Remove Pages (rejects blank and all-pages removal).
pub fn validate_remove_ranges(expr: &str, max_pages: u32) -> Result<Vec<u32>> {
    if expr.trim().is_empty() {
        bail!("Specify page numbers or ranges to remove (e.g. 1, 3-5).");
    }
    let pages = parse_page_ranges(expr, max_pages)?;
    if pages.len() >= max_pages as usize {
        bail!("Cannot remove all pages from the PDF.");
    }
    Ok(pages)
}

/// Validate page range expression for Extract Pages (rejects blank expression).
pub fn validate_extract_ranges(expr: &str, max_pages: u32) -> Result<Vec<u32>> {
    if expr.trim().is_empty() {
        bail!("Specify page numbers or ranges to extract (e.g. 1-3, 5).");
    }
    parse_page_ranges(expr, max_pages)
}

// ---------------------------------------------------------------------------
// Cross-cutting helpers: atomic save, encryption guard, text encoding,
// page-tree inheritance, resource merging, CTM isolation
// ---------------------------------------------------------------------------

struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) -> Option<PathBuf> {
        self.path.take()
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.path {
            let _ = fs::remove_file(p);
        }
    }
}

fn create_temp_path_for(target: &Path) -> Result<PathBuf> {
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create output directory {}", parent.display()))?;

    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stem = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output.pdf");
    Ok(parent.join(format!(".{}.{}.{}.{}.tmp", stem, pid, seq, nanos)))
}

fn save_with_writer<F>(output: &Path, cancel: Option<&AtomicBool>, writer: F) -> Result<()>
where
    F: FnOnce(&mut BufWriter<File>) -> Result<()>,
{
    check_cancel(cancel)?;
    let tmp_path = create_temp_path_for(output)?;
    let mut guard = TempFileGuard::new(tmp_path.clone());

    {
        let file = File::create(&tmp_path)
            .with_context(|| format!("Failed to create temporary file {}", tmp_path.display()))?;
        let mut buf = BufWriter::new(file);
        writer(&mut buf)?;
        use std::io::Write;
        buf.flush()?;
        let inner = buf
            .into_inner()
            .map_err(|e| anyhow!("Failed to flush output buffer: {}", e))?;
        let _ = inner.sync_all();
    }

    check_cancel(cancel)?;
    fs::rename(&tmp_path, output)
        .with_context(|| format!("Failed to save output to {}", output.display()))?;
    guard.disarm();
    Ok(())
}

fn save_doc_atomic(doc: &mut Document, output: &Path, cancel: Option<&AtomicBool>) -> Result<()> {
    save_with_writer(output, cancel, |w| {
        doc.save_to(w)
            .with_context(|| format!("Failed to serialize PDF to {}", output.display()))?;
        Ok(())
    })
}

fn save_doc_modern_atomic(
    doc: &mut Document,
    output: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    save_with_writer(output, cancel, |w| {
        doc.save_modern(w).with_context(|| {
            format!(
                "Failed to serialize web-optimized PDF to {}",
                output.display()
            )
        })?;
        Ok(())
    })
}

fn write_bytes_atomic(output: &Path, bytes: &[u8], cancel: Option<&AtomicBool>) -> Result<()> {
    save_with_writer(output, cancel, |w| {
        use std::io::Write;
        w.write_all(bytes)?;
        Ok(())
    })
}

fn unique_file_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let candidate = dir.join(format!("{}.{}", stem, ext));
    if !candidate.exists() {
        return candidate;
    }
    let mut idx = 1usize;
    loop {
        let next = dir.join(format!("{}_{}.{}", stem, idx, ext));
        if !next.exists() {
            return next;
        }
        idx += 1;
    }
}

/// Load a PDF for editing/export.
/// Note: lopdf automatically decrypts owner-only encrypted PDFs (empty user password) on load.
/// If the document remains encrypted (requires user password), tries silent `""` and otherwise
/// returns a clear user-facing error.
fn load_editable_pdf(path: &Path) -> Result<Document> {
    let mut doc =
        Document::load(path).with_context(|| format!("Failed to load {}", path.display()))?;
    ensure_doc_decrypted(&mut doc)?;
    Ok(doc)
}

fn ensure_doc_decrypted(doc: &mut Document) -> Result<()> {
    if doc.is_encrypted() && (doc.decrypt("").is_err() || doc.is_encrypted()) {
        bail!("PDF is password-protected. Unlock it first using Unlock PDF.");
    }
    doc.encryption_state = None;
    Ok(())
}

fn pdf_doc_encoding_char(b: u8) -> char {
    match b {
        0x80 => '\u{2022}', // bullet
        0x81 => '\u{2020}', // dagger
        0x82 => '\u{2021}', // double dagger
        0x83 => '\u{2026}', // ellipsis
        0x84 => '\u{2014}', // em dash
        0x85 => '\u{2013}', // en dash
        0x86 => '\u{0192}', // florin
        0x87 => '\u{2044}', // fraction slash
        0x88 => '\u{2039}', // single left angle quote
        0x89 => '\u{203A}', // single right angle quote
        0x8A => '\u{2212}', // minus sign
        0x8B => '\u{2030}', // per mille
        0x8C => '\u{201E}', // double low-9 quote
        0x8D => '\u{201C}', // left double quote
        0x8E => '\u{201D}', // right double quote
        0x8F => '\u{2018}', // left single quote
        0x90 => '\u{2019}', // right single quote
        0x91 => '\u{201A}', // single low-9 quote
        0x92 => '\u{2122}', // trademark
        0x93 => '\u{FB01}', // fi ligature
        0x94 => '\u{FB02}', // fl ligature
        0x95 => '\u{0141}', // L slash
        0x96 => '\u{0152}', // OE
        0x97 => '\u{0160}', // S caron
        0x98 => '\u{0178}', // Y diaeresis
        0x99 => '\u{017D}', // Z caron
        0x9A => '\u{0131}', // dotless i
        0x9B => '\u{0142}', // l slash
        0x9C => '\u{0153}', // oe
        0x9D => '\u{0161}', // s caron
        0x9E => '\u{017E}', // z caron
        0x9F => '\u{FFFD}',
        0xA0 => '\u{20AC}', // Euro
        _ => b as char,
    }
}

fn decode_pdf_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let mut units = Vec::with_capacity((bytes.len() - 2) / 2);
        for chunk in bytes[2..].chunks_exact(2) {
            units.push(u16::from_be_bytes([chunk[0], chunk[1]]));
        }
        return String::from_utf16_lossy(&units)
            .trim_end_matches('\0')
            .to_string();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let mut units = Vec::with_capacity((bytes.len() - 2) / 2);
        for chunk in bytes[2..].chunks_exact(2) {
            units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        return String::from_utf16_lossy(&units)
            .trim_end_matches('\0')
            .to_string();
    }
    if bytes.is_ascii() {
        return String::from_utf8_lossy(bytes).to_string();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    bytes.iter().map(|&b| pdf_doc_encoding_char(b)).collect()
}

fn encode_pdf_text(s: &str) -> Object {
    if s.is_ascii() {
        Object::string_literal(s)
    } else {
        let mut out = Vec::with_capacity(2 + s.len() * 2);
        out.push(0xFE);
        out.push(0xFF);
        for unit in s.encode_utf16() {
            out.extend_from_slice(&unit.to_be_bytes());
        }
        Object::String(out, StringFormat::Literal)
    }
}

/// Encode Unicode text into single-byte WinAnsi (cp1252) codes for Type1 standard fonts.
fn encode_winansi_text(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let b = match ch {
            '\u{0020}'..='\u{007E}' => ch as u8,
            '\u{00A0}'..='\u{00FF}' => ch as u8,
            '\u{20AC}' => 0x80,
            '\u{201A}' => 0x82,
            '\u{0192}' => 0x83,
            '\u{201E}' => 0x84,
            '\u{2026}' => 0x85,
            '\u{2020}' => 0x86,
            '\u{2021}' => 0x87,
            '\u{02C6}' => 0x88,
            '\u{2030}' => 0x89,
            '\u{0160}' => 0x8A,
            '\u{2039}' => 0x8B,
            '\u{0152}' => 0x8C,
            '\u{017D}' => 0x8E,
            '\u{2018}' => 0x91,
            '\u{2019}' => 0x92,
            '\u{201C}' => 0x93,
            '\u{201D}' => 0x94,
            '\u{2022}' => 0x95,
            '\u{2013}' => 0x96,
            '\u{2014}' => 0x97,
            '\u{02DC}' => 0x98,
            '\u{2122}' => 0x99,
            '\u{0161}' => 0x9A,
            '\u{203A}' => 0x9B,
            '\u{0153}' => 0x9C,
            '\u{017E}' => 0x9E,
            '\u{0178}' => 0x9F,
            '\r' | '\n' | '\t' => b' ',
            _ => b'?',
        };
        out.push(b);
    }
    out
}

fn estimate_helvetica_bold_width(bytes: &[u8], font_size: f32) -> f32 {
    let total_units: f32 = bytes
        .iter()
        .map(|&b| match b {
            b'i' | b'l' | b'I' | b'.' | b',' | b':' | b';' | b'!' | b'|' | b'\'' => 0.28,
            b'f' | b'j' | b'r' | b't' | b' ' | b'-' | b'/' | b'(' | b')' => 0.34,
            b'm' | b'w' | b'M' | b'W' | b'@' => 0.84,
            b'A'..=b'Z' => 0.68,
            b'0'..=b'9' => 0.56,
            _ => 0.54,
        })
        .sum();
    total_units * font_size
}

fn deref_obj<'a>(doc: &'a Document, mut obj: &'a Object) -> Option<&'a Object> {
    let mut depth = 0usize;
    while let Object::Reference(id) = obj {
        depth += 1;
        if depth > 64 {
            return None;
        }
        obj = doc.objects.get(id)?;
    }
    Some(obj)
}

fn obj_as_f32(doc: &Document, obj: &Object) -> Option<f32> {
    let resolved = deref_obj(doc, obj)?;
    resolved.as_float().ok()
}

fn obj_as_i32(doc: &Document, obj: &Object) -> Option<i32> {
    let resolved = deref_obj(doc, obj)?;
    resolved.as_i64().ok().map(|v| v as i32)
}

fn parse_box_array(doc: &Document, obj: &Object) -> Option<[f32; 4]> {
    let arr = deref_obj(doc, obj)?.as_array().ok()?;
    if arr.len() != 4 {
        return None;
    }
    let a = obj_as_f32(doc, &arr[0])?;
    let b = obj_as_f32(doc, &arr[1])?;
    let c = obj_as_f32(doc, &arr[2])?;
    let d = obj_as_f32(doc, &arr[3])?;
    let x0 = a.min(c);
    let y0 = b.min(d);
    let x1 = a.max(c);
    let y1 = b.max(d);
    if (x1 - x0) <= 0.0 || (y1 - y0) <= 0.0 {
        return None;
    }
    Some([x0, y0, x1, y1])
}

fn normalize_rotation(deg: i32) -> i32 {
    let r = deg.rem_euclid(360);
    match r {
        90 | 180 | 270 => r,
        _ => 0,
    }
}

fn find_inherited_attr<'a>(
    doc: &'a Document,
    start_id: ObjectId,
    key: &[u8],
) -> Option<&'a Object> {
    let mut cur_id = start_id;
    let mut seen = HashSet::new();
    for _ in 0..128 {
        if !seen.insert(cur_id) {
            break;
        }
        let dict = doc.get_dictionary(cur_id).ok()?;
        if let Ok(val) = dict.get(key) {
            return Some(val);
        }
        cur_id = dict.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

fn get_page_geometry(doc: &Document, page_id: ObjectId) -> Option<PageGeometry> {
    let media_box = find_inherited_attr(doc, page_id, b"MediaBox")
        .and_then(|o| parse_box_array(doc, o))
        .unwrap_or([0.0, 0.0, 595.28, 841.89]);

    let crop_box = find_inherited_attr(doc, page_id, b"CropBox")
        .and_then(|o| parse_box_array(doc, o))
        .map(|cb| {
            // Intersect CropBox with MediaBox per PDF spec (ISO 32000-1 §14.11.2)
            let ix0 = cb[0].max(media_box[0]);
            let iy0 = cb[1].max(media_box[1]);
            let ix1 = cb[2].min(media_box[2]);
            let iy1 = cb[3].min(media_box[3]);
            if ix1 > ix0 && iy1 > iy0 {
                [ix0, iy0, ix1, iy1]
            } else {
                cb
            }
        })
        .unwrap_or(media_box);

    let rotate = find_inherited_attr(doc, page_id, b"Rotate")
        .and_then(|o| obj_as_i32(doc, o))
        .map(normalize_rotation)
        .unwrap_or(0);

    Some(PageGeometry {
        x0: crop_box[0],
        y0: crop_box[1],
        x1: crop_box[2],
        y1: crop_box[3],
        raw_w: (crop_box[2] - crop_box[0]).abs().max(1.0),
        raw_h: (crop_box[3] - crop_box[1]).abs().max(1.0),
        rotate,
    })
}

fn get_page_size(doc: &Document, page_id: ObjectId) -> Option<(f32, f32)> {
    get_page_geometry(doc, page_id).map(|g| g.visual_size())
}

/// Matrix transforming raw PDF page coordinates [x0..x1, y0..y1] (with /Rotate)
/// into normalized visual coordinates [0..vis_w, 0..vis_h].
fn pdf_to_visual_ctm(g: PageGeometry) -> [f32; 6] {
    match g.rotate {
        90 => [0.0, -1.0, 1.0, 0.0, -g.y0, g.x0 + g.raw_w],
        180 => [-1.0, 0.0, 0.0, -1.0, g.x0 + g.raw_w, g.y0 + g.raw_h],
        270 => [0.0, 1.0, -1.0, 0.0, g.y0 + g.raw_h, -g.x0],
        _ => [1.0, 0.0, 0.0, 1.0, -g.x0, -g.y0],
    }
}

/// Matrix transforming normalized visual coordinates [0..vis_w, 0..vis_h]
/// into raw PDF page coordinates [x0..x1, y0..y1] so upright overlays render upright
/// after the viewer applies /Rotate.
fn visual_to_pdf_ctm(g: PageGeometry) -> [f32; 6] {
    match g.rotate {
        90 => [0.0, 1.0, -1.0, 0.0, g.x1, g.y0],
        180 => [-1.0, 0.0, 0.0, -1.0, g.x1, g.y1],
        270 => [0.0, -1.0, 1.0, 0.0, g.x0, g.y1],
        _ => [1.0, 0.0, 0.0, 1.0, g.x0, g.y0],
    }
}

fn mul_ctm(m1: [f32; 6], m2: [f32; 6]) -> [f32; 6] {
    // Applies m1 first, then m2 (i.e. m_total = m1 * m2 in row-vector convention)
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

fn ctm_to_ops(m: [f32; 6]) -> Operation {
    Operation::new(
        "cm",
        vec![
            m[0].into(),
            m[1].into(),
            m[2].into(),
            m[3].into(),
            m[4].into(),
            m[5].into(),
        ],
    )
}

fn resolve_resources_chain(doc: &Document, page_id: ObjectId) -> Dictionary {
    let mut chain: Vec<Dictionary> = Vec::new();
    let mut cur_id = page_id;
    let mut seen = HashSet::new();

    for _ in 0..128 {
        if !seen.insert(cur_id) {
            break;
        }
        let Ok(dict) = doc.get_dictionary(cur_id) else {
            break;
        };
        if let Ok(res_obj) = dict.get(b"Resources") {
            if let Some(Object::Dictionary(res_dict)) = deref_obj(doc, res_obj) {
                chain.push(res_dict.clone());
            }
        }
        let Ok(parent_id) = dict.get(b"Parent").and_then(Object::as_reference) else {
            break;
        };
        cur_id = parent_id;
    }

    let mut merged = Dictionary::new();
    // Apply from furthest ancestor down to page so nearer entries win without losing sibling entries
    for res_dict in chain.into_iter().rev() {
        for (key, val) in res_dict.iter() {
            let is_subdict_category = matches!(
                key.as_slice(),
                b"Font"
                    | b"XObject"
                    | b"ExtGState"
                    | b"ColorSpace"
                    | b"Pattern"
                    | b"Shading"
                    | b"Properties"
            );
            if is_subdict_category {
                if let Some(Object::Dictionary(src_sub)) = deref_obj(doc, val) {
                    let mut dst_sub = merged
                        .get(key)
                        .ok()
                        .and_then(|o| o.as_dict().ok())
                        .cloned()
                        .unwrap_or_default();
                    for (sub_k, sub_v) in src_sub.iter() {
                        dst_sub.set(sub_k.clone(), sub_v.clone());
                    }
                    merged.set(key.clone(), Object::Dictionary(dst_sub));
                    continue;
                }
            }
            merged.set(key.clone(), val.clone());
        }
    }
    merged
}

/// Materialize inherited `/MediaBox`, `/CropBox`, `/Rotate`, `/Resources` directly onto `page_id`
/// before reparenting the page in `transform_pages` or `merge_pdfs`.
fn materialize_page_inherited_attrs(doc: &mut Document, page_id: ObjectId) -> Result<()> {
    let mb = find_inherited_attr(doc, page_id, b"MediaBox").and_then(|o| parse_box_array(doc, o));
    let cb = find_inherited_attr(doc, page_id, b"CropBox").and_then(|o| parse_box_array(doc, o));
    let rot = find_inherited_attr(doc, page_id, b"Rotate")
        .and_then(|o| obj_as_i32(doc, o))
        .map(normalize_rotation);

    let has_direct_res = doc
        .get_dictionary(page_id)
        .map(|d| d.has(b"Resources"))
        .unwrap_or(false);
    let inherited_res = if has_direct_res {
        None
    } else {
        let r = resolve_resources_chain(doc, page_id);
        if r.is_empty() {
            None
        } else {
            Some(r)
        }
    };

    if let Ok(Object::Dictionary(page_dict)) = doc.get_object_mut(page_id) {
        if !page_dict.has(b"MediaBox") {
            if let Some([x0, y0, x1, y1]) = mb {
                page_dict.set("MediaBox", vec![x0.into(), y0.into(), x1.into(), y1.into()]);
            }
        }
        if !page_dict.has(b"CropBox") {
            if let Some([x0, y0, x1, y1]) = cb {
                page_dict.set("CropBox", vec![x0.into(), y0.into(), x1.into(), y1.into()]);
            }
        }
        if !page_dict.has(b"Rotate") {
            if let Some(r) = rot {
                if r != 0 {
                    page_dict.set("Rotate", r);
                }
            }
        }
        if let Some(res) = inherited_res {
            page_dict.set("Resources", Object::Dictionary(res));
        }
    }
    Ok(())
}

/// Ensure the page has its own `/Resources` indirect dictionary (preserving inherited resources
/// if `/Resources` was absent on the page) and safely merge entries into `category`
/// (e.g. `b"Font"`, `b"XObject"`, `b"ExtGState"`), preserving any indirect or inline existing keys.
fn merge_into_page_resources(
    doc: &mut Document,
    page_id: ObjectId,
    category: &[u8],
    entries: Vec<(Vec<u8>, Object)>,
) -> Result<()> {
    let res_id = get_or_create_page_resources(doc, page_id)?;

    // Resolve existing sub-dictionary (may be inline or an indirect Object::Reference)
    let existing_sub = {
        let res_dict = doc.get_dictionary(res_id)?;
        match res_dict.get(category) {
            Ok(obj) => deref_obj(doc, obj)
                .and_then(|o| o.as_dict().ok())
                .cloned()
                .unwrap_or_default(),
            Err(_) => Dictionary::new(),
        }
    };

    let mut updated_sub = existing_sub;
    for (k, v) in entries {
        updated_sub.set(k, v);
    }

    if let Ok(Object::Dictionary(res_dict)) = doc.get_object_mut(res_id) {
        res_dict.set(category.to_vec(), Object::Dictionary(updated_sub));
    }
    Ok(())
}

fn get_or_create_page_resources(doc: &mut Document, page_id: ObjectId) -> Result<ObjectId> {
    let page_res_obj = doc.get_dictionary(page_id)?.get(b"Resources").ok().cloned();

    match page_res_obj {
        Some(Object::Reference(id)) => Ok(id),
        Some(Object::Dictionary(inline_dict)) => {
            let res_id = doc.add_object(Object::Dictionary(inline_dict));
            if let Ok(Object::Dictionary(page_dict)) = doc.get_object_mut(page_id) {
                page_dict.set("Resources", res_id);
            }
            Ok(res_id)
        }
        _ => {
            // Preserve inherited /Resources from ancestor /Pages nodes instead of shadowing with empty
            let inherited = resolve_resources_chain(doc, page_id);
            let res_id = doc.add_object(Object::Dictionary(inherited));
            if let Ok(Object::Dictionary(page_dict)) = doc.get_object_mut(page_id) {
                page_dict.set("Resources", res_id);
            }
            Ok(res_id)
        }
    }
}

/// Append operations onto a page while isolating any pre-existing page content inside `q ... Q`
/// so unbalanced or non-identity CTMs inside the original page never corrupt appended overlays.
fn append_isolated_page_content(
    doc: &mut Document,
    page_id: ObjectId,
    ops: Vec<Operation>,
) -> Result<()> {
    if ops.is_empty() {
        return Ok(());
    }
    let existing_ids = doc.get_page_contents(page_id);
    let new_bytes = Content { operations: ops }.encode()?;

    if existing_ids.is_empty() {
        let stream_id = doc.add_object(Stream::new(dictionary! {}, new_bytes));
        if let Ok(Object::Dictionary(page_dict)) = doc.get_object_mut(page_id) {
            page_dict.set("Contents", stream_id);
        }
        return Ok(());
    }

    let q_id = doc.add_object(Stream::new(dictionary! {}, b"q\n".to_vec()));
    let mut after_bytes = b"\nQ\n".to_vec();
    after_bytes.extend_from_slice(&new_bytes);
    let after_id = doc.add_object(Stream::new(dictionary! {}, after_bytes));

    let mut list = Vec::with_capacity(existing_ids.len() + 2);
    list.push(Object::Reference(q_id));
    for id in existing_ids {
        list.push(Object::Reference(id));
    }
    list.push(Object::Reference(after_id));

    if let Ok(Object::Dictionary(page_dict)) = doc.get_object_mut(page_id) {
        page_dict.set("Contents", list);
    }
    Ok(())
}

/// Wrap existing page content with a leading graphics-state + CTM prefix (`q ... cm\n`)
/// and trailing `\nQ\n`.
fn wrap_page_content_with_prefix(
    doc: &mut Document,
    page_id: ObjectId,
    prefix_ops: Vec<Operation>,
) -> Result<()> {
    let existing_ids = doc.get_page_contents(page_id);
    let mut full_prefix = b"q\n".to_vec();
    full_prefix.extend_from_slice(
        &Content {
            operations: prefix_ops,
        }
        .encode()?,
    );
    let prefix_id = doc.add_object(Stream::new(dictionary! {}, full_prefix));
    let suffix_id = doc.add_object(Stream::new(dictionary! {}, b"\nQ\n".to_vec()));

    let mut list = Vec::with_capacity(existing_ids.len() + 2);
    list.push(Object::Reference(prefix_id));
    for id in existing_ids {
        list.push(Object::Reference(id));
    }
    list.push(Object::Reference(suffix_id));

    if let Ok(Object::Dictionary(page_dict)) = doc.get_object_mut(page_id) {
        page_dict.set("Contents", list);
    }
    Ok(())
}

fn read_info_string(doc: &Document, info_dict: &Dictionary, key: &[u8]) -> String {
    let Ok(obj) = info_dict.get(key) else {
        return String::new();
    };
    let resolved = deref_obj(doc, obj).unwrap_or(obj);
    match resolved {
        Object::String(bytes, _) => decode_pdf_text(bytes),
        _ => String::new(),
    }
}

fn collect_named_dests_from_dict(
    doc: &Document,
    dests_dict: &Dictionary,
    out: &mut HashMap<Vec<u8>, ObjectId>,
) {
    for (name, val) in dests_dict.iter() {
        if let Some(pid) = resolve_dest_page_id(doc, val, out) {
            out.insert(name.clone(), pid);
        }
    }
}

fn collect_named_dests_tree(
    doc: &Document,
    node: &Dictionary,
    out: &mut HashMap<Vec<u8>, ObjectId>,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    if let Ok(kids_obj) = node.get(b"Kids") {
        if let Some(Object::Array(kids)) = deref_obj(doc, kids_obj) {
            for kid in kids {
                if let Some(Object::Dictionary(kid_dict)) = deref_obj(doc, kid) {
                    collect_named_dests_tree(doc, kid_dict, out, depth + 1);
                }
            }
        }
    }
    if let Ok(names_obj) = node.get(b"Names") {
        if let Some(Object::Array(arr)) = deref_obj(doc, names_obj) {
            for pair in arr.chunks_exact(2) {
                let key = match deref_obj(doc, &pair[0]) {
                    Some(Object::String(b, _)) => b.clone(),
                    Some(Object::Name(n)) => n.clone(),
                    _ => continue,
                };
                if let Some(pid) = resolve_dest_page_id(doc, &pair[1], out) {
                    out.insert(key, pid);
                }
            }
        }
    }
}

fn resolve_dest_page_id(
    doc: &Document,
    dest_obj: &Object,
    named_dests: &HashMap<Vec<u8>, ObjectId>,
) -> Option<ObjectId> {
    let resolved = deref_obj(doc, dest_obj)?;
    match resolved {
        Object::Array(arr) => arr.first().and_then(|first| match first {
            Object::Reference(id) => Some(*id),
            _ => None,
        }),
        Object::Dictionary(dict) => {
            if let Ok(d) = dict.get(b"D") {
                resolve_dest_page_id(doc, d, named_dests)
            } else {
                None
            }
        }
        Object::Name(key) | Object::String(key, _) => named_dests.get(key).copied(),
        _ => None,
    }
}

fn resolve_dest_page_num(
    doc: &Document,
    dest_obj: &Object,
    page_id_to_num: &HashMap<ObjectId, u32>,
    ordered_pages: &[ObjectId],
    named_dests: &HashMap<Vec<u8>, ObjectId>,
) -> Option<u32> {
    let resolved = deref_obj(doc, dest_obj)?;
    match resolved {
        Object::Array(arr) => match arr.first()? {
            Object::Reference(id) => page_id_to_num.get(id).copied(),
            Object::Integer(idx) => {
                let idx = *idx;
                if idx >= 0 && (idx as usize) < ordered_pages.len() {
                    Some(idx as u32 + 1)
                } else {
                    None
                }
            }
            _ => None,
        },
        Object::Dictionary(dict) => {
            let d = dict.get(b"D").ok()?;
            resolve_dest_page_num(doc, d, page_id_to_num, ordered_pages, named_dests)
        }
        Object::Name(key) | Object::String(key, _) => {
            let pid = named_dests.get(key)?;
            page_id_to_num.get(pid).copied()
        }
        _ => None,
    }
}

fn extract_bookmarks_from_doc(doc: &Document) -> Vec<Bookmark> {
    let pages = doc.get_pages();
    if pages.is_empty() {
        return Vec::new();
    }
    let ordered_pages: Vec<ObjectId> = pages.values().copied().collect();
    let page_id_to_num: HashMap<ObjectId, u32> = pages.into_iter().map(|(n, id)| (id, n)).collect();

    let Ok(catalog) = doc.catalog() else {
        return Vec::new();
    };
    let Ok(outlines_obj) = catalog.get(b"Outlines") else {
        return Vec::new();
    };
    let Some(Object::Dictionary(outlines_dict)) = deref_obj(doc, outlines_obj) else {
        return Vec::new();
    };

    let mut named_dests = HashMap::new();
    if let Ok(dests_obj) = catalog.get(b"Dests") {
        if let Some(Object::Dictionary(d)) = deref_obj(doc, dests_obj) {
            collect_named_dests_from_dict(doc, d, &mut named_dests);
        }
    }
    if let Ok(names_obj) = catalog.get(b"Names") {
        if let Some(Object::Dictionary(names_dict)) = deref_obj(doc, names_obj) {
            if let Ok(dests_tree_obj) = names_dict.get(b"Dests") {
                if let Some(Object::Dictionary(tree_dict)) = deref_obj(doc, dests_tree_obj) {
                    collect_named_dests_tree(doc, tree_dict, &mut named_dests, 0);
                }
            }
        }
    }

    let mut result = Vec::new();
    let mut visited = HashSet::new();

    fn walk(
        doc: &Document,
        first_ref: Option<ObjectId>,
        page_id_to_num: &HashMap<ObjectId, u32>,
        ordered_pages: &[ObjectId],
        named_dests: &HashMap<Vec<u8>, ObjectId>,
        visited: &mut HashSet<ObjectId>,
        out: &mut Vec<Bookmark>,
        depth: usize,
    ) {
        if depth > 64 {
            return;
        }
        let mut cur = first_ref;
        while let Some(id) = cur {
            if !visited.insert(id) {
                break;
            }
            let Ok(dict) = doc.get_dictionary(id) else {
                break;
            };
            let title = dict
                .get(b"Title")
                .ok()
                .and_then(|o| deref_obj(doc, o))
                .and_then(|o| match o {
                    Object::String(b, _) => Some(decode_pdf_text(b)),
                    _ => None,
                })
                .unwrap_or_default();

            let page_num = if let Ok(dest) = dict.get(b"Dest") {
                resolve_dest_page_num(doc, dest, page_id_to_num, ordered_pages, named_dests)
            } else if let Ok(action_obj) = dict.get(b"A") {
                deref_obj(doc, action_obj)
                    .and_then(|o| o.as_dict().ok())
                    .and_then(|act| {
                        let s = act
                            .get(b"S")
                            .ok()
                            .and_then(|o| deref_obj(doc, o))
                            .and_then(|o| o.as_name().ok());
                        if s == Some(b"GoTo") {
                            act.get(b"D").ok().and_then(|d| {
                                resolve_dest_page_num(
                                    doc,
                                    d,
                                    page_id_to_num,
                                    ordered_pages,
                                    named_dests,
                                )
                            })
                        } else {
                            None
                        }
                    })
            } else {
                None
            };

            let child = dict.get(b"First").ok().and_then(|o| o.as_reference().ok());
            if !title.trim().is_empty() {
                if let Some(p) = page_num {
                    let mut bm = Bookmark::new(title, p);
                    if child.is_some() {
                        walk(
                            doc,
                            child,
                            page_id_to_num,
                            ordered_pages,
                            named_dests,
                            visited,
                            &mut bm.children,
                            depth + 1,
                        );
                    }
                    out.push(bm);
                } else if child.is_some() {
                    // Header bookmark without destination: preserve nested child bookmarks.
                    walk(
                        doc,
                        child,
                        page_id_to_num,
                        ordered_pages,
                        named_dests,
                        visited,
                        out,
                        depth + 1,
                    );
                }
            } else if child.is_some() {
                walk(
                    doc,
                    child,
                    page_id_to_num,
                    ordered_pages,
                    named_dests,
                    visited,
                    out,
                    depth + 1,
                );
            }

            cur = dict.get(b"Next").ok().and_then(|o| o.as_reference().ok());
        }
    }

    let first_id = outlines_dict
        .get(b"First")
        .ok()
        .and_then(|o| o.as_reference().ok());
    walk(
        doc,
        first_id,
        &page_id_to_num,
        &ordered_pages,
        &named_dests,
        &mut visited,
        &mut result,
        0,
    );
    result
}

// ---------------------------------------------------------------------------
// Public PDF inspection & manipulation functions
// ---------------------------------------------------------------------------

pub fn inspect_pdf(path: &Path) -> Result<PdfInfo> {
    let file_size_bytes = fs::metadata(path)
        .with_context(|| format!("Cannot read file metadata for {}", path.display()))?
        .len();
    let doc =
        Document::load(path).with_context(|| format!("Failed to load PDF {}", path.display()))?;

    let is_encrypted = doc.is_encrypted() || doc.was_encrypted();

    let mut metadata = PdfMetadata::default();
    if let Ok(info_obj) = doc.trailer.get(b"Info") {
        if let Some(Object::Dictionary(dict)) = deref_obj(&doc, info_obj) {
            metadata.title = read_info_string(&doc, dict, b"Title");
            metadata.author = read_info_string(&doc, dict, b"Author");
            metadata.subject = read_info_string(&doc, dict, b"Subject");
            metadata.keywords = read_info_string(&doc, dict, b"Keywords");
            metadata.creator = read_info_string(&doc, dict, b"Creator");
            metadata.producer = read_info_string(&doc, dict, b"Producer");
        }
    }

    let pages = doc.get_pages();
    let page_sizes_pt: Vec<(f32, f32)> = pages
        .values()
        .map(|&pid| get_page_size(&doc, pid).unwrap_or((595.28, 841.89)))
        .collect();
    let bookmarks = extract_bookmarks_from_doc(&doc);

    Ok(PdfInfo {
        page_count: pages.len(),
        version: doc.version.clone(),
        file_size_bytes,
        is_encrypted,
        metadata,
        page_sizes_pt,
        bookmarks,
    })
}

/// Merge multiple PDFs in order into a single output PDF.
#[allow(dead_code)]
pub fn merge_pdfs(inputs: &[PathBuf], output: &Path) -> Result<usize> {
    merge_pdfs_cancellable(inputs, output, None)
}

pub fn merge_pdfs_cancellable(
    inputs: &[PathBuf],
    output: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    if inputs.is_empty() {
        bail!("Select at least one PDF file to merge.");
    }
    check_cancel(cancel)?;

    let mut docs = Vec::with_capacity(inputs.len());
    for p in inputs {
        check_cancel(cancel)?;
        let mut d = load_editable_pdf(p)?;
        // Materialize inherited page attributes per input doc before reparenting
        let page_ids: Vec<ObjectId> = d.get_pages().into_values().collect();
        if page_ids.is_empty() {
            bail!("PDF '{}' has no pages to merge.", p.display());
        }
        for pid in page_ids {
            materialize_page_inherited_attrs(&mut d, pid)?;
        }
        docs.push(d);
    }

    let mut next_id = 1u32;
    let mut ordered_page_ids: Vec<ObjectId> = Vec::new();
    let mut merged = Document::with_version("1.5");
    let mut catalog_template: Option<Dictionary> = None;

    for mut doc in docs {
        check_cancel(cancel)?;
        doc.renumber_objects_with(next_id);
        let max_seen = doc
            .objects
            .keys()
            .map(|id| id.0)
            .max()
            .unwrap_or(0)
            .max(doc.max_id);
        next_id = max_seen + 1;

        if catalog_template.is_none() {
            if let Ok(cat) = doc.catalog() {
                catalog_template = Some(cat.clone());
            }
        }

        // Preserve strict page order via get_pages() (BTreeMap keyed by 1-based page number)
        for (_, page_id) in doc.get_pages() {
            ordered_page_ids.push(page_id);
        }

        for (id, obj) in doc.objects {
            // Skip container/nav objects that will be rebuilt cleanly for merged doc
            let typ = obj.type_name().unwrap_or(b"");
            if matches!(
                typ,
                b"Catalog"
                    | b"Pages"
                    | b"Outlines"
                    | b"Outline"
                    | b"ObjStm"
                    | b"XRef"
                    | b"Linearized"
            ) {
                continue;
            }
            merged.objects.insert(id, obj);
        }
    }

    let total_pages = ordered_page_ids.len();
    if total_pages == 0 {
        bail!("No pages found across input PDFs.");
    }

    merged.max_id = merged.objects.keys().map(|id| id.0).max().unwrap_or(0);
    let pages_id = merged.new_object_id();

    let mut kids: Vec<Object> = Vec::with_capacity(total_pages);
    for page_id in &ordered_page_ids {
        if let Ok(Object::Dictionary(dict)) = merged.get_object_mut(*page_id) {
            dict.set("Parent", pages_id);
        }
        kids.push(Object::Reference(*page_id));
    }

    merged.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Count" => total_pages as u32,
            "Kids" => kids,
        }),
    );

    let mut catalog = catalog_template.unwrap_or_else(|| dictionary! { "Type" => "Catalog" });
    catalog.set("Type", "Catalog");
    catalog.set("Pages", pages_id);
    catalog.remove(b"Outlines");
    catalog.remove(b"AcroForm");
    catalog.remove(b"StructTreeRoot");
    catalog.remove(b"PageLabels");
    let catalog_id = merged.add_object(Object::Dictionary(catalog));

    merged.trailer.set("Root", catalog_id);
    merged.prune_objects();
    merged.renumber_objects();
    merged.adjust_zero_pages();
    merged.compress();
    save_doc_atomic(&mut merged, output, cancel)?;

    Ok(total_pages)
}

/// Extract selected pages into a single PDF, or burst every page into individual PDFs.
#[allow(dead_code)]
pub fn split_pdf(
    input: &Path,
    range_expr: &str,
    burst_all: bool,
    output_path_or_dir: &Path,
) -> Result<usize> {
    split_pdf_cancellable(input, range_expr, burst_all, output_path_or_dir, None)
}

pub fn split_pdf_cancellable(
    input: &Path,
    range_expr: &str,
    burst_all: bool,
    output_path_or_dir: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let mut base_doc = load_editable_pdf(input)?;
    let pages = base_doc.get_pages();
    let total_pages = pages.len() as u32;
    if total_pages == 0 {
        bail!("PDF has no pages");
    }

    if burst_all {
        fs::create_dir_all(output_path_or_dir)?;
        let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("page");

        // Materialize inherited attrs once before bursting so every single-page doc is self-contained
        for &pid in pages.values() {
            materialize_page_inherited_attrs(&mut base_doc, pid)?;
        }

        for p in 1..=total_pages {
            check_cancel(cancel)?;
            let mut doc = base_doc.clone();
            let to_delete: Vec<u32> = (1..=total_pages).filter(|&x| x != p).collect();
            doc.delete_pages(&to_delete);
            doc.prune_objects();
            doc.renumber_objects();
            doc.compress();
            let out_stem = format!("{}_page_{:03}", stem, p);
            let out_file = unique_file_path(output_path_or_dir, &out_stem, "pdf");
            save_doc_atomic(&mut doc, &out_file, cancel)?;
        }
        Ok(total_pages as usize)
    } else {
        let keep = parse_page_ranges(range_expr, total_pages)?;
        let keep_set: HashSet<u32> = keep.iter().copied().collect();
        let to_delete: Vec<u32> = (1..=total_pages)
            .filter(|p| !keep_set.contains(p))
            .collect();
        base_doc.delete_pages(&to_delete);
        base_doc.prune_objects();
        base_doc.renumber_objects();
        base_doc.compress();
        save_doc_atomic(&mut base_doc, output_path_or_dir, cancel)?;
        Ok(keep.len())
    }
}

/// Collect all ObjectIds referenced as `/SMask` or `/Mask` on any Image XObject stream.
fn collect_mask_object_ids(doc: &Document) -> HashSet<ObjectId> {
    let mut mask_ids = HashSet::new();
    for obj in doc.objects.values() {
        let Ok(stream) = obj.as_stream() else {
            continue;
        };
        if stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| o.as_name().ok())
            != Some(b"Image")
        {
            continue;
        }
        if let Ok(Object::Reference(id)) = stream.dict.get(b"SMask") {
            mask_ids.insert(*id);
        }
        if let Ok(Object::Reference(id)) = stream.dict.get(b"Mask") {
            mask_ids.insert(*id);
        }
    }
    mask_ids
}

fn color_space_channels(doc: &Document, cs_obj: &Object) -> Option<usize> {
    let resolved = deref_obj(doc, cs_obj)?;
    match resolved {
        Object::Name(name) => match name.as_slice() {
            b"DeviceGray" | b"G" | b"CalGray" => Some(1),
            b"DeviceRGB" | b"RGB" | b"CalRGB" => Some(3),
            b"DeviceCMYK" | b"CMYK" => Some(4),
            _ => None,
        },
        Object::Array(arr) => {
            let first = arr
                .first()
                .and_then(|o| deref_obj(doc, o))
                .and_then(|o| o.as_name().ok())?;
            match first {
                b"DeviceGray" | b"CalGray" => Some(1),
                b"DeviceRGB" | b"CalRGB" => Some(3),
                b"DeviceCMYK" => Some(4),
                b"ICCBased" => {
                    let profile = arr
                        .get(1)
                        .and_then(|o| deref_obj(doc, o))
                        .and_then(|o| o.as_stream().ok())?;
                    let n = profile
                        .dict
                        .get(b"N")
                        .ok()
                        .and_then(|o| obj_as_i32(doc, o))?;
                    match n {
                        1 => Some(1),
                        3 => Some(3),
                        4 => Some(4),
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn is_lossless_reencodable_image(filters: &[&[u8]]) -> bool {
    if filters.is_empty() {
        return true;
    }
    filters.iter().all(|f| {
        matches!(
            *f,
            b"FlateDecode" | b"Fl" | b"LZWDecode" | b"LZW" | b"RunLengthDecode" | b"RL"
        )
    })
}

fn encode_jpeg_bytes(raw: &[u8], w: u32, h: u32, channels: usize, quality: u8) -> Result<Vec<u8>> {
    let color_type = match channels {
        1 => image::ExtendedColorType::L8,
        3 => image::ExtendedColorType::Rgb8,
        _ => bail!("Unsupported channel count {}", channels),
    };
    let mut jpeg_buf = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg_buf, quality);
    encoder.encode(raw, w, h, color_type)?;
    Ok(jpeg_buf)
}

/// Compress PDF by pruning unused objects, renumbering, compressing streams, and
/// optionally re-encoding large lossless images in Medium/High modes.
#[allow(dead_code)]
pub fn compress_pdf(input: &Path, output: &Path, level: CompressionLevel) -> Result<(u64, u64)> {
    compress_pdf_cancellable(input, output, level, None)
}

pub fn compress_pdf_cancellable(
    input: &Path,
    output: &Path,
    level: CompressionLevel,
    cancel: Option<&AtomicBool>,
) -> Result<(u64, u64)> {
    check_cancel(cancel)?;
    let before = fs::metadata(input)?.len();
    let mut doc = load_editable_pdf(input)?;

    doc.prune_objects();
    doc.delete_zero_length_streams();

    if level == CompressionLevel::High {
        doc.trailer.remove(b"Info");
        if let Ok(catalog_id) = doc.trailer.get(b"Root").and_then(|o| o.as_reference()) {
            if let Ok(Object::Dictionary(cat)) = doc.get_object_mut(catalog_id) {
                cat.remove(b"Metadata");
                cat.remove(b"PieceInfo");
            }
        }
        let page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
        for pid in page_ids {
            if let Ok(Object::Dictionary(pdict)) = doc.get_object_mut(pid) {
                pdict.remove(b"Metadata");
                pdict.remove(b"PieceInfo");
                pdict.remove(b"Thumb");
            }
        }
    }

    if matches!(level, CompressionLevel::Medium | CompressionLevel::High) {
        let mask_ids = collect_mask_object_ids(&doc);
        let quality: u8 = if level == CompressionLevel::High {
            62
        } else {
            82
        };
        let image_ids: Vec<ObjectId> = doc
            .objects
            .iter()
            .filter_map(|(&id, obj)| {
                let s = obj.as_stream().ok()?;
                if s.dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) == Some(b"Image") {
                    Some(id)
                } else {
                    None
                }
            })
            .collect();

        for id in image_ids {
            check_cancel(cancel)?;
            if mask_ids.contains(&id) {
                continue;
            }
            // Extract metadata without holding mutable borrow
            let Some(stream) = doc.objects.get(&id).and_then(|o| o.as_stream().ok()) else {
                continue;
            };
            if stream.dict.has(b"ImageMask")
                && stream
                    .dict
                    .get(b"ImageMask")
                    .ok()
                    .and_then(|o| o.as_bool().ok())
                    == Some(true)
            {
                continue;
            }
            // Never JPEG-reencode images with custom /Decode arrays
            if stream.dict.has(b"Decode") {
                continue;
            }
            let bpc = stream
                .dict
                .get(b"BitsPerComponent")
                .ok()
                .and_then(|o| obj_as_i32(&doc, o))
                .unwrap_or(0);
            if bpc != 8 {
                continue;
            }
            let Some(w) = stream
                .dict
                .get(b"Width")
                .ok()
                .and_then(|o| obj_as_i32(&doc, o))
                .filter(|&v| v > 0)
            else {
                continue;
            };
            let Some(h) = stream
                .dict
                .get(b"Height")
                .ok()
                .and_then(|o| obj_as_i32(&doc, o))
                .filter(|&v| v > 0)
            else {
                continue;
            };
            let w = w as u32;
            let h = h as u32;
            if (w as u64) * (h as u64) < 64 * 64 {
                continue;
            }
            let Some(channels) = stream
                .dict
                .get(b"ColorSpace")
                .ok()
                .and_then(|cs| color_space_channels(&doc, cs))
                .filter(|&c| c == 1 || c == 3)
            else {
                continue;
            };

            let has_mask = stream.dict.has(b"SMask") || stream.dict.has(b"Mask");
            let filters = stream.filters().unwrap_or_default();
            let orig_len = stream.content.len();

            if is_lossless_reencodable_image(&filters) {
                let Ok(plain) = stream.get_plain_content() else {
                    continue;
                };
                let expected = (w as usize) * (h as usize) * channels;
                if plain.len() != expected {
                    continue;
                }

                // Only downscale if High AND image does NOT carry an external /SMask or /Mask
                // (downscaling without resizing an un-decodable CCITTFaxDecode mask would desync)
                let (out_w, out_h, out_raw) =
                    if level == CompressionLevel::High && !has_mask && w.max(h) > 1600 {
                        let scale = 1600.0_f32 / (w.max(h) as f32);
                        let nw = ((w as f32) * scale).round().max(1.0) as u32;
                        let nh = ((h as f32) * scale).round().max(1.0) as u32;
                        let resized = if channels == 3 {
                            RgbImage::from_raw(w, h, plain).map(|img| {
                                DynamicImage::ImageRgb8(img)
                                    .resize_exact(nw, nh, image::imageops::FilterType::Triangle)
                                    .to_rgb8()
                                    .into_raw()
                            })
                        } else {
                            image::GrayImage::from_raw(w, h, plain).map(|img| {
                                DynamicImage::ImageLuma8(img)
                                    .resize_exact(nw, nh, image::imageops::FilterType::Triangle)
                                    .to_luma8()
                                    .into_raw()
                            })
                        };
                        match resized {
                            Some(buf) => (nw, nh, buf),
                            None => continue,
                        }
                    } else {
                        (w, h, plain)
                    };

                let Ok(jpeg_buf) = encode_jpeg_bytes(&out_raw, out_w, out_h, channels, quality)
                else {
                    continue;
                };
                if jpeg_buf.len() < orig_len {
                    if let Some(Object::Stream(s_mut)) = doc.objects.get_mut(&id) {
                        s_mut.dict.set("Width", out_w as i64);
                        s_mut.dict.set("Height", out_h as i64);
                        s_mut.dict.set("Filter", "DCTDecode");
                        s_mut.dict.remove(b"DecodeParms");
                        s_mut.set_content(jpeg_buf);
                    }
                }
            } else if level == CompressionLevel::High
                && filters.as_slice() == [b"DCTDecode".as_slice()]
                && !has_mask
                && w.max(h) > 1600
            {
                let Ok(dyn_img) =
                    image::load_from_memory_with_format(&stream.content, image::ImageFormat::Jpeg)
                else {
                    continue;
                };
                let scale = 1600.0_f32 / (w.max(h) as f32);
                let nw = ((w as f32) * scale).round().max(1.0) as u32;
                let nh = ((h as f32) * scale).round().max(1.0) as u32;
                let resized = dyn_img.resize_exact(nw, nh, image::imageops::FilterType::Triangle);
                let raw = if channels == 1 {
                    resized.to_luma8().into_raw()
                } else {
                    resized.to_rgb8().into_raw()
                };
                if let Ok(jpeg_buf) = encode_jpeg_bytes(&raw, nw, nh, channels, quality) {
                    if jpeg_buf.len() < orig_len {
                        if let Some(Object::Stream(s_mut)) = doc.objects.get_mut(&id) {
                            s_mut.dict.set("Width", nw as i64);
                            s_mut.dict.set("Height", nh as i64);
                            s_mut.dict.set("Filter", "DCTDecode");
                            s_mut.dict.remove(b"DecodeParms");
                            s_mut.set_content(jpeg_buf);
                        }
                    }
                }
            }
        }
    }

    doc.prune_objects();
    doc.delete_zero_length_streams();
    doc.renumber_objects();
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;

    let after = fs::metadata(output)?.len();
    Ok((before, after))
}

fn apply_transform_pages(doc: &mut Document, transforms: &[PageTransform]) -> Result<usize> {
    if transforms.is_empty() {
        bail!("Cannot export an empty document (at least 1 page required).");
    }

    let orig_pages = doc.get_pages();
    // Validate and materialize inherited attributes before modifying parent/reordering
    let mut unique_pages = HashSet::new();
    for t in transforms {
        let &pid = orig_pages
            .get(&t.original_page)
            .ok_or_else(|| anyhow!("Page {} not found", t.original_page))?;
        if unique_pages.insert(pid) {
            materialize_page_inherited_attrs(doc, pid)?;
        }
    }

    let mut used_ids: HashSet<ObjectId> = HashSet::new();
    let mut new_kids: Vec<Object> = Vec::with_capacity(transforms.len());

    for t in transforms {
        let base_pid = orig_pages[&t.original_page];
        let target_pid = if used_ids.insert(base_pid) {
            base_pid
        } else {
            // Clone page dictionary when duplicated so rotations never overwrite each other
            let cloned_dict = doc.get_dictionary(base_pid)?.clone();
            doc.add_object(Object::Dictionary(cloned_dict))
        };

        if t.rotation_delta % 360 != 0 {
            let current_rot = doc
                .get_dictionary(target_pid)?
                .get(b"Rotate")
                .ok()
                .and_then(|o| obj_as_i32(doc, o))
                .unwrap_or(0);
            let updated = ((current_rot + t.rotation_delta) % 360 + 360) % 360;
            if let Ok(Object::Dictionary(dict)) = doc.get_object_mut(target_pid) {
                dict.set("Rotate", updated);
            }
        }
        new_kids.push(Object::Reference(target_pid));
    }

    let catalog_id = doc.trailer.get(b"Root")?.as_reference()?;
    let pages_id = doc
        .get_object(catalog_id)?
        .as_dict()?
        .get(b"Pages")?
        .as_reference()?;

    for kid in &new_kids {
        if let Ok(pid) = kid.as_reference() {
            if let Ok(Object::Dictionary(pdict)) = doc.get_object_mut(pid) {
                pdict.set("Parent", pages_id);
            }
        }
    }

    if let Ok(Object::Dictionary(pages_dict)) = doc.get_object_mut(pages_id) {
        pages_dict.set("Kids", new_kids.clone());
        pages_dict.set("Count", new_kids.len() as u32);
    }

    doc.prune_objects();
    doc.renumber_objects();
    doc.compress();
    Ok(new_kids.len())
}

/// Rotate, reorder, and/or delete pages according to `transforms`.
#[allow(dead_code)]
pub fn transform_pages(input: &Path, output: &Path, transforms: &[PageTransform]) -> Result<usize> {
    transform_pages_cancellable(input, output, transforms, None)
}

pub fn transform_pages_cancellable(
    input: &Path,
    output: &Path,
    transforms: &[PageTransform],
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    if transforms.is_empty() {
        bail!("Cannot export an empty document (at least 1 page required).");
    }
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    let count = apply_transform_pages(&mut doc, transforms)?;
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(count)
}

fn load_image_with_exif_orientation(path: &Path) -> Result<DynamicImage> {
    let reader = ImageReader::open(path)
        .with_context(|| format!("Failed to open image {}", path.display()))?
        .with_guessed_format()
        .with_context(|| format!("Failed to detect format for {}", path.display()))?;
    let mut decoder = reader
        .into_decoder()
        .with_context(|| format!("Failed to decode image {}", path.display()))?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut dyn_img = DynamicImage::from_decoder(decoder)
        .with_context(|| format!("Failed to read pixels from {}", path.display()))?;
    dyn_img.apply_orientation(orientation);
    Ok(dyn_img)
}

/// Embed an image into `doc` as an Image XObject, preserving transparency cleanly via `/SMask`
/// (with white background replacement on fully transparent pixels so edges stay crisp).
fn add_image_xobject_to_doc(
    doc: &mut Document,
    dyn_img: &DynamicImage,
) -> Result<(ObjectId, u32, u32)> {
    let (w_px, h_px) = dyn_img.dimensions();
    if w_px == 0 || h_px == 0 {
        bail!("Image has invalid 0x0 dimensions.");
    }

    let has_alpha_channel = dyn_img.color().has_alpha();
    if has_alpha_channel {
        let rgba = dyn_img.to_rgba8();
        let raw = rgba.as_raw();
        let mut any_transparent = false;
        let mut rgb_bytes = Vec::with_capacity((w_px as usize) * (h_px as usize) * 3);
        let mut alpha_bytes = Vec::with_capacity((w_px as usize) * (h_px as usize));

        for px in raw.chunks_exact(4) {
            let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
            if a < 255 {
                any_transparent = true;
            }
            if a == 0 {
                // Keep transparent RGB white to avoid dark haloing on JPEG/interpolation
                rgb_bytes.extend_from_slice(&[255, 255, 255]);
            } else {
                rgb_bytes.extend_from_slice(&[r, g, b]);
            }
            alpha_bytes.push(a);
        }

        let mut jpeg_buf = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg_buf, 92);
        encoder.encode(&rgb_bytes, w_px, h_px, image::ExtendedColorType::Rgb8)?;

        let mut img_dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w_px as i64,
            "Height" => h_px as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        };

        if any_transparent {
            let mut smask_stream = Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => w_px as i64,
                    "Height" => h_px as i64,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                alpha_bytes,
            );
            let _ = smask_stream.compress();
            let smask_id = doc.add_object(smask_stream);
            img_dict.set("SMask", smask_id);
        }

        let img_id = doc.add_object(Stream::new(img_dict, jpeg_buf));
        return Ok((img_id, w_px, h_px));
    }

    let rgb = dyn_img.to_rgb8();
    let mut jpeg_buf = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg_buf, 90);
    encoder.encode(rgb.as_raw(), w_px, h_px, image::ExtendedColorType::Rgb8)?;

    let img_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w_px as i64,
            "Height" => h_px as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        },
        jpeg_buf,
    );
    let img_id = doc.add_object(img_stream);
    Ok((img_id, w_px, h_px))
}

/// Convert a list of images (PNG/JPG/WebP/BMP) into a multi-page PDF.
#[allow(dead_code)]
pub fn images_to_pdf(
    images: &[PathBuf],
    output: &Path,
    preset: PageSizePreset,
    margin_pt: f32,
) -> Result<usize> {
    images_to_pdf_cancellable(images, output, preset, margin_pt, None)
}

pub fn images_to_pdf_cancellable(
    images: &[PathBuf],
    output: &Path,
    preset: PageSizePreset,
    margin_pt: f32,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    if images.is_empty() {
        bail!("Select at least one image file.");
    }
    check_cancel(cancel)?;

    let margin_pt = margin_pt.max(0.0);
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut page_ids = Vec::with_capacity(images.len());

    for (idx, img_path) in images.iter().enumerate() {
        check_cancel(cancel)?;
        let dyn_img = load_image_with_exif_orientation(img_path)?;
        let (img_id, w_px, h_px) = add_image_xobject_to_doc(&mut doc, &dyn_img)?;

        let (page_w, page_h) = match preset {
            PageSizePreset::FitToImage => {
                (w_px as f32 + margin_pt * 2.0, h_px as f32 + margin_pt * 2.0)
            }
            PageSizePreset::A4 => (595.28, 841.89),
            PageSizePreset::Letter => (612.0, 792.0),
        };

        let avail_w = (page_w - margin_pt * 2.0).max(10.0);
        let avail_h = (page_h - margin_pt * 2.0).max(10.0);
        let scale = (avail_w / w_px as f32).min(avail_h / h_px as f32);
        let draw_w = w_px as f32 * scale;
        let draw_h = h_px as f32 * scale;
        let x = (page_w - draw_w) / 2.0;
        let y = (page_h - draw_h) / 2.0;

        let img_name = format!("Im{}", idx);
        let content = Content {
            operations: vec![
                Operation::new("q", vec![]),
                Operation::new(
                    "cm",
                    vec![
                        draw_w.into(),
                        0.0.into(),
                        0.0.into(),
                        draw_h.into(),
                        x.into(),
                        y.into(),
                    ],
                ),
                Operation::new("Do", vec![Object::Name(img_name.as_bytes().to_vec())]),
                Operation::new("Q", vec![]),
            ],
        };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode()?));

        let resources = dictionary! {
            "XObject" => dictionary! {
                img_name.as_str() => img_id,
            }
        };

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.0.into(), 0.0.into(), page_w.into(), page_h.into()],
            "Resources" => resources,
            "Contents" => content_id,
        });
        page_ids.push(Object::Reference(page_id));
    }

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Count" => page_ids.len() as u32,
            "Kids" => page_ids.clone(),
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;

    Ok(page_ids.len())
}

// ---------------------------------------------------------------------------
// Image extraction helpers (walk pages in order, skip /SMask & /Mask, Indexed/CMYK/bit-unpack)
// ---------------------------------------------------------------------------

fn unpack_samples(data: &[u8], w: u32, h: u32, components: usize, bpc: u8) -> Option<Vec<u8>> {
    let w = w as usize;
    let h = h as usize;
    let total_samples = w.checked_mul(h)?.checked_mul(components)?;

    if bpc == 8 {
        return if data.len() >= total_samples {
            Some(data[..total_samples].to_vec())
        } else {
            None
        };
    }

    let bits_per_row = w.checked_mul(components)?.checked_mul(bpc as usize)?;
    let bytes_per_row = (bits_per_row + 7) / 8;
    if data.len() < bytes_per_row.checked_mul(h)? {
        return None;
    }

    let mut out = Vec::with_capacity(total_samples);
    let mask = ((1u16 << bpc) - 1) as u8;
    for row in 0..h {
        let row_bytes = &data[row * bytes_per_row..(row + 1) * bytes_per_row];
        let mut bit_pos = 0usize;
        for _ in 0..(w * components) {
            let byte_idx = bit_pos / 8;
            let bit_in_byte = bit_pos % 8;
            let shift = 8 - (bpc as usize) - bit_in_byte;
            let sample = (row_bytes[byte_idx] >> shift) & mask;
            out.push(sample);
            bit_pos += bpc as usize;
        }
    }
    Some(out)
}

fn scale_sample_to_u8(val: u8, bpc: u8) -> u8 {
    match bpc {
        1 => {
            if val != 0 {
                255
            } else {
                0
            }
        }
        2 => val * 85,
        4 => val * 17,
        8 => val,
        _ => val,
    }
}

fn cmyk_to_rgb(c: u8, m: u8, y: u8, k: u8) -> [u8; 3] {
    let c = c as f32 / 255.0;
    let m = m as f32 / 255.0;
    let y = y as f32 / 255.0;
    let k = k as f32 / 255.0;
    let r = ((1.0 - c) * (1.0 - k) * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = ((1.0 - m) * (1.0 - k) * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = ((1.0 - y) * (1.0 - k) * 255.0).round().clamp(0.0, 255.0) as u8;
    [r, g, b]
}

fn decode_image_stream_to_dynamic(doc: &Document, stream: &Stream) -> Option<DynamicImage> {
    let w = stream
        .dict
        .get(b"Width")
        .ok()
        .and_then(|o| obj_as_i32(doc, o))
        .filter(|&v| v > 0)? as u32;
    let h = stream
        .dict
        .get(b"Height")
        .ok()
        .and_then(|o| obj_as_i32(doc, o))
        .filter(|&v| v > 0)? as u32;

    let filters = stream.filters().unwrap_or_default();
    if filters.as_slice() == [b"DCTDecode".as_slice()] {
        return image::load_from_memory_with_format(&stream.content, image::ImageFormat::Jpeg).ok();
    }

    let plain = stream.get_plain_content().ok()?;
    let is_image_mask = stream
        .dict
        .get(b"ImageMask")
        .ok()
        .and_then(|o| o.as_bool().ok())
        == Some(true);
    let bpc = stream
        .dict
        .get(b"BitsPerComponent")
        .ok()
        .and_then(|o| obj_as_i32(doc, o))
        .unwrap_or(if is_image_mask { 1 } else { 8 }) as u8;
    if !matches!(bpc, 1 | 2 | 4 | 8) {
        return None;
    }

    if is_image_mask {
        let samples = unpack_samples(&plain, w, h, 1, bpc)?;
        let gray: Vec<u8> = samples
            .into_iter()
            .map(|s| scale_sample_to_u8(s, bpc))
            .collect();
        return image::GrayImage::from_raw(w, h, gray).map(DynamicImage::ImageLuma8);
    }

    let cs_obj = stream
        .dict
        .get(b"ColorSpace")
        .ok()
        .and_then(|o| deref_obj(doc, o));
    match cs_obj {
        Some(Object::Array(arr)) => {
            let cs_name = arr
                .first()
                .and_then(|o| deref_obj(doc, o))
                .and_then(|o| o.as_name().ok())?;
            if cs_name == b"Indexed" && arr.len() >= 4 {
                let base_channels = color_space_channels(doc, &arr[1]).unwrap_or(3);
                let lookup_bytes = match deref_obj(doc, &arr[3])? {
                    Object::String(b, _) => b.clone(),
                    Object::Stream(s) => s.get_plain_content().ok()?,
                    _ => return None,
                };
                let indices = unpack_samples(&plain, w, h, 1, bpc)?;
                let mut rgb = Vec::with_capacity(indices.len() * 3);
                for idx in indices {
                    let base_off = (idx as usize) * base_channels;
                    match base_channels {
                        1 => {
                            let g = *lookup_bytes.get(base_off).unwrap_or(&0);
                            rgb.extend_from_slice(&[g, g, g]);
                        }
                        3 => {
                            let r = *lookup_bytes.get(base_off).unwrap_or(&0);
                            let g = *lookup_bytes.get(base_off + 1).unwrap_or(&0);
                            let b = *lookup_bytes.get(base_off + 2).unwrap_or(&0);
                            rgb.extend_from_slice(&[r, g, b]);
                        }
                        4 => {
                            let c = *lookup_bytes.get(base_off).unwrap_or(&0);
                            let m = *lookup_bytes.get(base_off + 1).unwrap_or(&0);
                            let y = *lookup_bytes.get(base_off + 2).unwrap_or(&0);
                            let k = *lookup_bytes.get(base_off + 3).unwrap_or(&0);
                            rgb.extend_from_slice(&cmyk_to_rgb(c, m, y, k));
                        }
                        _ => return None,
                    }
                }
                return RgbImage::from_raw(w, h, rgb).map(DynamicImage::ImageRgb8);
            }
            let Some(cs) = cs_obj else {
                return None;
            };
            let channels = color_space_channels(doc, cs)?;
            samples_to_dynamic_image(&plain, w, h, channels, bpc)
        }
        Some(cs) => {
            let channels = color_space_channels(doc, cs)?;
            samples_to_dynamic_image(&plain, w, h, channels, bpc)
        }
        None => {
            // Fallback heuristic when ColorSpace is omitted
            if plain.len() == (w as usize) * (h as usize) * 3 {
                samples_to_dynamic_image(&plain, w, h, 3, 8)
            } else if plain.len() == (w as usize) * (h as usize) {
                samples_to_dynamic_image(&plain, w, h, 1, 8)
            } else {
                None
            }
        }
    }
}

fn samples_to_dynamic_image(
    plain: &[u8],
    w: u32,
    h: u32,
    channels: usize,
    bpc: u8,
) -> Option<DynamicImage> {
    let raw = unpack_samples(plain, w, h, channels, bpc)?;
    let scaled: Vec<u8> = if bpc == 8 {
        raw
    } else {
        raw.into_iter()
            .map(|s| scale_sample_to_u8(s, bpc))
            .collect()
    };
    match channels {
        1 => image::GrayImage::from_raw(w, h, scaled).map(DynamicImage::ImageLuma8),
        3 => RgbImage::from_raw(w, h, scaled).map(DynamicImage::ImageRgb8),
        4 => {
            let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
            for cmyk in scaled.chunks_exact(4) {
                rgb.extend_from_slice(&cmyk_to_rgb(cmyk[0], cmyk[1], cmyk[2], cmyk[3]));
            }
            RgbImage::from_raw(w, h, rgb).map(DynamicImage::ImageRgb8)
        }
        _ => None,
    }
}

fn try_decode_smask_alpha(
    doc: &Document,
    smask_obj: &Object,
    target_w: u32,
    target_h: u32,
) -> Option<Vec<u8>> {
    let stream = deref_obj(doc, smask_obj)?.as_stream().ok()?;
    let dyn_mask = decode_image_stream_to_dynamic(doc, stream)?;
    let gray = if dyn_mask.width() != target_w || dyn_mask.height() != target_h {
        dyn_mask
            .resize_exact(target_w, target_h, image::imageops::FilterType::Triangle)
            .to_luma8()
    } else {
        dyn_mask.to_luma8()
    };
    Some(gray.into_raw())
}

fn collect_xobject_images_from_resources(
    doc: &Document,
    res_dict: &Dictionary,
    visited_forms: &mut HashSet<ObjectId>,
    visited_imgs: &mut HashSet<ObjectId>,
    out: &mut Vec<ObjectId>,
) {
    let Ok(xobj_entry) = res_dict.get(b"XObject") else {
        return;
    };
    let Some(Object::Dictionary(xobj_dict)) = deref_obj(doc, xobj_entry) else {
        return;
    };
    for (_, val) in xobj_dict.iter() {
        let Ok(id) = val.as_reference() else {
            continue;
        };
        let Ok(stream) = doc.get_object(id).and_then(Object::as_stream) else {
            continue;
        };
        match stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| o.as_name().ok())
        {
            Some(b"Image") => {
                if visited_imgs.insert(id) {
                    out.push(id);
                }
            }
            Some(b"Form") => {
                if visited_forms.insert(id) {
                    if let Ok(sub_res) = stream.dict.get(b"Resources") {
                        if let Some(Object::Dictionary(d)) = deref_obj(doc, sub_res) {
                            collect_xobject_images_from_resources(
                                doc,
                                d,
                                visited_forms,
                                visited_imgs,
                                out,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Extract embedded raster images from a PDF into `output_dir`.
#[allow(dead_code)]
pub fn extract_images_from_pdf(input: &Path, output_dir: &Path) -> Result<usize> {
    extract_images_from_pdf_cancellable(input, output_dir, None)
}

pub fn extract_images_from_pdf_cancellable(
    input: &Path,
    output_dir: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let doc = load_editable_pdf(input)?;
    fs::create_dir_all(output_dir)?;

    let mask_ids = collect_mask_object_ids(&doc);
    let mut visited_forms = HashSet::new();
    let mut visited_imgs = HashSet::new();
    let mut ordered_img_ids = Vec::new();

    for (_, page_id) in doc.get_pages() {
        check_cancel(cancel)?;
        let res = resolve_resources_chain(&doc, page_id);
        collect_xobject_images_from_resources(
            &doc,
            &res,
            &mut visited_forms,
            &mut visited_imgs,
            &mut ordered_img_ids,
        );
    }

    // Fallback: if a document has image objects not wired cleanly via page XObject dicts,
    // include any remaining non-mask Image streams in deterministic ObjectId order.
    for (&id, obj) in &doc.objects {
        if let Ok(stream) = obj.as_stream() {
            if stream
                .dict
                .get(b"Subtype")
                .ok()
                .and_then(|o| o.as_name().ok())
                == Some(b"Image")
                && visited_imgs.insert(id)
            {
                ordered_img_ids.push(id);
            }
        }
    }

    let mut count = 0usize;
    for id in ordered_img_ids {
        check_cancel(cancel)?;
        if mask_ids.contains(&id) {
            continue;
        }
        let Ok(stream) = doc.get_object(id).and_then(Object::as_stream) else {
            continue;
        };
        let filters = stream.filters().unwrap_or_default();
        let smask_obj = stream.dict.get(b"SMask").ok();

        if filters.as_slice() == [b"DCTDecode".as_slice()] {
            if let Some(sm_obj) = smask_obj {
                if let Some(base_img) = decode_image_stream_to_dynamic(&doc, stream) {
                    if let Some(alpha) =
                        try_decode_smask_alpha(&doc, sm_obj, base_img.width(), base_img.height())
                    {
                        let mut rgba = base_img.to_rgba8();
                        for (px, a) in rgba.pixels_mut().zip(alpha.into_iter()) {
                            px.0[3] = a;
                        }
                        count += 1;
                        let out = unique_file_path(
                            output_dir,
                            &format!("image_{:03}_obj{}", count, id.0),
                            "png",
                        );
                        rgba.save(&out)?;
                        continue;
                    }
                }
            }
            count += 1;
            let out = unique_file_path(
                output_dir,
                &format!("image_{:03}_obj{}", count, id.0),
                "jpg",
            );
            write_bytes_atomic(&out, &stream.content, cancel)?;
            continue;
        }

        if let Some(base_img) = decode_image_stream_to_dynamic(&doc, stream) {
            if let Some(sm_obj) = smask_obj {
                if let Some(alpha) =
                    try_decode_smask_alpha(&doc, sm_obj, base_img.width(), base_img.height())
                {
                    let mut rgba = base_img.to_rgba8();
                    for (px, a) in rgba.pixels_mut().zip(alpha.into_iter()) {
                        px.0[3] = a;
                    }
                    count += 1;
                    let out = unique_file_path(
                        output_dir,
                        &format!("image_{:03}_obj{}", count, id.0),
                        "png",
                    );
                    rgba.save(&out)?;
                    continue;
                }
            }
            // Graceful fallback (e.g. when /SMask is CCITTFaxDecode): export base image cleanly
            count += 1;
            let out = unique_file_path(
                output_dir,
                &format!("image_{:03}_obj{}", count, id.0),
                "png",
            );
            base_img.save(&out)?;
        }
    }

    Ok(count)
}

/// Overlay a text watermark and/or page numbers across all pages.
#[allow(dead_code)]
pub fn add_watermark_and_numbers(
    input: &Path,
    output: &Path,
    opts: &WatermarkOptions,
) -> Result<usize> {
    add_watermark_and_numbers_cancellable(input, output, opts, None)
}

pub fn add_watermark_and_numbers_cancellable(
    input: &Path,
    output: &Path,
    opts: &WatermarkOptions,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    let wm_trimmed = opts.text.trim();
    if wm_trimmed.is_empty() && !opts.add_page_numbers {
        bail!("Enter watermark text or enable page numbers.");
    }
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
        "Encoding" => "WinAnsiEncoding",
    });

    let gs_id = doc.add_object(dictionary! {
        "Type" => "ExtGState",
        "ca" => opts.opacity.clamp(0.05, 1.0),
        "CA" => opts.opacity.clamp(0.05, 1.0),
    });

    let pages = doc.get_pages();
    let total = pages.len();
    let rad = opts.angle_deg.to_radians();
    let cos = rad.cos();
    let sin = rad.sin();
    let font_size = opts.font_size.max(10.0);
    let wm_bytes = encode_winansi_text(wm_trimmed);
    let wm_text_w = estimate_helvetica_bold_width(&wm_bytes, font_size);

    for (page_num, page_id) in pages {
        check_cancel(cancel)?;
        let geom = get_page_geometry(&doc, page_id).unwrap_or(PageGeometry {
            x0: 0.0,
            y0: 0.0,
            x1: 595.28,
            y1: 841.89,
            raw_w: 595.28,
            raw_h: 841.89,
            rotate: 0,
        });
        let (vis_w, vis_h) = geom.visual_size();
        let vis_ctm = visual_to_pdf_ctm(geom);
        let mut ops: Vec<Operation> = Vec::new();

        if !wm_bytes.is_empty() {
            // Center the rotated text baseline around visual page center
            let half_w = wm_text_w * 0.5;
            let half_h = font_size * 0.35;
            let tx = vis_w * 0.5 - (half_w * cos - half_h * sin);
            let ty = vis_h * 0.5 - (half_w * sin + half_h * cos);

            ops.push(Operation::new("q", vec![]));
            ops.push(ctm_to_ops(vis_ctm));
            ops.push(Operation::new("gs", vec![Object::Name(b"GSWm".to_vec())]));
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new(
                "rg",
                vec![0.5.into(), 0.5.into(), 0.5.into()],
            ));
            ops.push(Operation::new(
                "Tf",
                vec![Object::Name(b"FWm".to_vec()), font_size.into()],
            ));
            ops.push(Operation::new(
                "Tm",
                vec![
                    cos.into(),
                    sin.into(),
                    (-sin).into(),
                    cos.into(),
                    tx.into(),
                    ty.into(),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::String(wm_bytes.clone(), StringFormat::Literal)],
            ));
            ops.push(Operation::new("ET", vec![]));
            ops.push(Operation::new("Q", vec![]));
        }

        if opts.add_page_numbers {
            let label = format!("Page {} / {}", page_num, total);
            let label_bytes = encode_winansi_text(&label);
            let label_w = estimate_helvetica_bold_width(&label_bytes, 10.0);
            let nx = ((vis_w - label_w) * 0.5).max(12.0);
            ops.push(Operation::new("q", vec![]));
            ops.push(ctm_to_ops(vis_ctm));
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new(
                "rg",
                vec![0.25.into(), 0.25.into(), 0.25.into()],
            ));
            ops.push(Operation::new(
                "Tf",
                vec![Object::Name(b"FWm".to_vec()), 10.0.into()],
            ));
            ops.push(Operation::new("Td", vec![nx.into(), 22.0.into()]));
            ops.push(Operation::new(
                "Tj",
                vec![Object::String(label_bytes, StringFormat::Literal)],
            ));
            ops.push(Operation::new("ET", vec![]));
            ops.push(Operation::new("Q", vec![]));
        }

        if !ops.is_empty() {
            append_isolated_page_content(&mut doc, page_id, ops)?;
            merge_into_page_resources(
                &mut doc,
                page_id,
                b"Font",
                vec![(b"FWm".to_vec(), Object::Reference(font_id))],
            )?;
            merge_into_page_resources(
                &mut doc,
                page_id,
                b"ExtGState",
                vec![(b"GSWm".to_vec(), Object::Reference(gs_id))],
            )?;
        }
    }

    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(total)
}

/// Update PDF document metadata (/Info dictionary).
#[allow(dead_code)]
pub fn edit_metadata(input: &Path, output: &Path, meta: &PdfMetadata) -> Result<()> {
    edit_metadata_cancellable(input, output, meta, None)
}

pub fn edit_metadata_cancellable(
    input: &Path,
    output: &Path,
    meta: &PdfMetadata,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;

    let info_dict = dictionary! {
        "Title" => encode_pdf_text(meta.title.as_str()),
        "Author" => encode_pdf_text(meta.author.as_str()),
        "Subject" => encode_pdf_text(meta.subject.as_str()),
        "Keywords" => encode_pdf_text(meta.keywords.as_str()),
        "Creator" => encode_pdf_text(meta.creator.as_str()),
        "Producer" => encode_pdf_text(meta.producer.as_str()),
    };

    let info_id = doc.add_object(info_dict);
    doc.trailer.set("Info", info_id);
    doc.prune_objects();
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(())
}

fn generate_unique_file_id(input: &Path) -> [u8; 16] {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed) as u128;
    let pid = std::process::id() as u128;
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in input.to_string_lossy().as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let lo = (nanos as u64) ^ hash ^ ((seq as u64).wrapping_mul(0x9e3779b97f4a7c15));
    let hi = ((nanos >> 64) as u64) ^ (pid as u64).rotate_left(17) ^ hash.rotate_right(13);
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&lo.to_be_bytes());
    out[8..].copy_from_slice(&hi.to_be_bytes());
    out
}

/// Encrypt a PDF with a password (128-bit RC4/V2).
#[allow(dead_code)]
pub fn protect_pdf(
    input: &Path,
    output: &Path,
    user_password: &str,
    owner_password: &str,
) -> Result<()> {
    protect_pdf_cancellable(input, output, user_password, owner_password, None)
}

pub fn protect_pdf_cancellable(
    input: &Path,
    output: &Path,
    user_password: &str,
    owner_password: &str,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    if user_password.is_empty() && owner_password.is_empty() {
        bail!("Provide at least a user or owner password.");
    }
    check_cancel(cancel)?;
    let mut doc =
        Document::load(input).with_context(|| format!("Failed to load {}", input.display()))?;
    if doc.is_encrypted() || doc.was_encrypted() {
        bail!("PDF is already encrypted. Unlock it first before re-encrypting.");
    }

    let owner = if owner_password.is_empty() {
        user_password
    } else {
        owner_password
    };

    // PDF encryption requires a trailer /ID array of two byte strings
    if doc.trailer.get(b"ID").is_err() {
        let id = generate_unique_file_id(input);
        let id_obj = Object::String(id.to_vec(), StringFormat::Hexadecimal);
        doc.trailer.set("ID", vec![id_obj.clone(), id_obj]);
    }
    if doc.version.as_str() < "1.4" {
        doc.version = "1.4".to_string();
    }

    // Remove unreferenced ObjStm/XRef/Linearized objects and compress plain streams
    // WITHOUT calling decompress() (avoiding ~50x file bloat!)
    doc.prune_objects();
    doc.compress();

    let state =
        lopdf::encryption::EncryptionState::try_from(lopdf::encryption::EncryptionVersion::V2 {
            document: &doc,
            owner_password: owner,
            user_password,
            key_length: 128,
            permissions: lopdf::Permissions::all(),
        })?;
    doc.encrypt(&state)?;
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(())
}

/// Unlock (decrypt) a password-protected PDF.
#[allow(dead_code)]
pub fn unlock_pdf(input: &Path, output: &Path, password: &str) -> Result<()> {
    unlock_pdf_cancellable(input, output, password, None)
}

pub fn unlock_pdf_cancellable(
    input: &Path,
    output: &Path,
    password: &str,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    check_cancel(cancel)?;
    let mut doc = Document::load_with_password(input, password).map_err(|e| {
        anyhow!(
            "Failed to unlock {} — incorrect password or unsupported encryption ({}).",
            input.display(),
            e
        )
    })?;
    if doc.is_encrypted() {
        doc.decrypt(password)
            .context("Incorrect password or unsupported encryption.")?;
    }
    doc.encryption_state = None;
    doc.trailer.remove(b"Encrypt");
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(())
}

/// Bulk rotate selected pages (or all pages if `range_expr` is empty).
#[allow(dead_code)]
pub fn rotate_pages_bulk(
    input: &Path,
    output: &Path,
    range_expr: &str,
    angle_deg: i32,
) -> Result<usize> {
    rotate_pages_bulk_cancellable(input, output, range_expr, angle_deg, None)
}

pub fn rotate_pages_bulk_cancellable(
    input: &Path,
    output: &Path,
    range_expr: &str,
    angle_deg: i32,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    let total = doc.get_pages().len() as u32;
    let selected: HashSet<u32> = parse_page_ranges(range_expr, total)?.into_iter().collect();
    let transforms: Vec<PageTransform> = (1..=total)
        .map(|p| PageTransform {
            original_page: p,
            rotation_delta: if selected.contains(&p) { angle_deg } else { 0 },
        })
        .collect();
    apply_transform_pages(&mut doc, &transforms)?;
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(selected.len())
}

/// Remove specific page ranges from a PDF.
#[allow(dead_code)]
pub fn remove_pages(input: &Path, output: &Path, range_expr: &str) -> Result<usize> {
    remove_pages_cancellable(input, output, range_expr, None)
}

pub fn remove_pages_cancellable(
    input: &Path,
    output: &Path,
    range_expr: &str,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    let total = doc.get_pages().len() as u32;
    let to_remove = validate_remove_ranges(range_expr, total)?;
    doc.delete_pages(&to_remove);
    doc.prune_objects();
    doc.renumber_objects();
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(to_remove.len())
}

/// Sort pages by Reverse, Odd-first, or Even-first.
#[allow(dead_code)]
pub fn sort_pages_mode(input: &Path, output: &Path, mode: SortMode) -> Result<usize> {
    sort_pages_mode_cancellable(input, output, mode, None)
}

pub fn sort_pages_mode_cancellable(
    input: &Path,
    output: &Path,
    mode: SortMode,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    let total = doc.get_pages().len() as u32;
    if total == 0 {
        bail!("PDF has no pages");
    }
    let order: Vec<u32> = match mode {
        SortMode::Reverse => (1..=total).rev().collect(),
        SortMode::OddFirst => (1..=total)
            .filter(|p| p % 2 == 1)
            .chain((1..=total).filter(|p| p % 2 == 0))
            .collect(),
        SortMode::EvenFirst => (1..=total)
            .filter(|p| p % 2 == 0)
            .chain((1..=total).filter(|p| p % 2 == 1))
            .collect(),
    };
    let transforms: Vec<PageTransform> = order
        .into_iter()
        .map(|p| PageTransform {
            original_page: p,
            rotation_delta: 0,
        })
        .collect();
    let count = apply_transform_pages(&mut doc, &transforms)?;
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(count)
}

/// Crop margins (in visual points) from all pages.
#[allow(dead_code)]
pub fn crop_pdf(
    input: &Path,
    output: &Path,
    top_pt: f32,
    right_pt: f32,
    bottom_pt: f32,
    left_pt: f32,
) -> Result<usize> {
    crop_pdf_cancellable(input, output, top_pt, right_pt, bottom_pt, left_pt, None)
}

pub fn crop_pdf_cancellable(
    input: &Path,
    output: &Path,
    top_pt: f32,
    right_pt: f32,
    bottom_pt: f32,
    left_pt: f32,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let top = top_pt.max(0.0);
    let right = right_pt.max(0.0);
    let bottom = bottom_pt.max(0.0);
    let left = left_pt.max(0.0);

    let mut doc = load_editable_pdf(input)?;
    let pages = doc.get_pages();
    let count = pages.len();

    for (page_num, page_id) in pages {
        check_cancel(cancel)?;
        let geom = get_page_geometry(&doc, page_id).unwrap_or(PageGeometry {
            x0: 0.0,
            y0: 0.0,
            x1: 595.28,
            y1: 841.89,
            raw_w: 595.28,
            raw_h: 841.89,
            rotate: 0,
        });

        // Map visual top/right/bottom/left margins into raw PDF coordinates according to /Rotate
        let (c_left, c_right, c_bottom, c_top) = match geom.rotate {
            90 => (top, bottom, left, right),
            180 => (right, left, top, bottom),
            270 => (bottom, top, right, left),
            _ => (left, right, bottom, top),
        };

        let nx0 = geom.x0 + c_left;
        let nx1 = geom.x1 - c_right;
        let ny0 = geom.y0 + c_bottom;
        let ny1 = geom.y1 - c_top;
        if (nx1 - nx0) <= 20.0 || (ny1 - ny0) <= 20.0 {
            bail!(
                "Crop margins are too large for page {} (resulting size must exceed 20x20 pt).",
                page_num
            );
        }

        if let Ok(Object::Dictionary(dict)) = doc.get_object_mut(page_id) {
            dict.set(
                "CropBox",
                vec![nx0.into(), ny0.into(), nx1.into(), ny1.into()],
            );
            dict.set(
                "MediaBox",
                vec![nx0.into(), ny0.into(), nx1.into(), ny1.into()],
            );
            if geom.rotate != 0 && !dict.has(b"Rotate") {
                dict.set("Rotate", geom.rotate);
            }
        }
    }
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(count)
}

/// Resize all pages to a standard page size (A4, Letter) or scale content to fit.
#[allow(dead_code)]
pub fn resize_pdf_pages(input: &Path, output: &Path, preset: PageSizePreset) -> Result<usize> {
    resize_pdf_pages_cancellable(input, output, preset, None)
}

pub fn resize_pdf_pages_cancellable(
    input: &Path,
    output: &Path,
    preset: PageSizePreset,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let (target_w, target_h) = match preset {
        PageSizePreset::A4 => (595.28_f32, 841.89_f32),
        PageSizePreset::Letter | PageSizePreset::FitToImage => (612.0_f32, 792.0_f32),
    };
    let mut doc = load_editable_pdf(input)?;
    let pages = doc.get_pages();
    let count = pages.len();

    for (_, page_id) in pages {
        check_cancel(cancel)?;
        let geom = get_page_geometry(&doc, page_id).unwrap_or(PageGeometry {
            x0: 0.0,
            y0: 0.0,
            x1: target_w,
            y1: target_h,
            raw_w: target_w,
            raw_h: target_h,
            rotate: 0,
        });
        let (vis_w, vis_h) = geom.visual_size();
        let scale = (target_w / vis_w).min(target_h / vis_h);
        let dx = (target_w - vis_w * scale) * 0.5;
        let dy = (target_h - vis_h * scale) * 0.5;

        // First normalize origin + /Rotate into [0..vis_w, 0..vis_h], then scale and center
        let ctm = mul_ctm(pdf_to_visual_ctm(geom), [scale, 0.0, 0.0, scale, dx, dy]);

        wrap_page_content_with_prefix(&mut doc, page_id, vec![ctm_to_ops(ctm)])?;
        if let Ok(Object::Dictionary(dict)) = doc.get_object_mut(page_id) {
            dict.set(
                "MediaBox",
                vec![0.0.into(), 0.0.into(), target_w.into(), target_h.into()],
            );
            dict.remove(b"CropBox");
            dict.set("Rotate", 0);
        }
    }
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(count)
}

/// Arrange 2 or 4 pages per sheet (N-up).
#[allow(dead_code)]
pub fn pages_per_sheet(input: &Path, output: &Path, n_up: u8) -> Result<usize> {
    pages_per_sheet_cancellable(input, output, n_up, None)
}

pub fn pages_per_sheet_cancellable(
    input: &Path,
    output: &Path,
    n_up: u8,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let n_up = if n_up >= 4 { 4 } else { 2 };
    let src = load_editable_pdf(input)?;
    let src_pages = src.get_pages();
    if src_pages.is_empty() {
        bail!("PDF has no pages.");
    }

    let mut out = src.clone();
    let mut xobj_ids = Vec::with_capacity(src_pages.len());
    let mut page_sizes = Vec::with_capacity(src_pages.len());

    for (_, page_id) in &src_pages {
        check_cancel(cancel)?;
        let geom = get_page_geometry(&src, *page_id).unwrap_or(PageGeometry {
            x0: 0.0,
            y0: 0.0,
            x1: 595.28,
            y1: 841.89,
            raw_w: 595.28,
            raw_h: 841.89,
            rotate: 0,
        });
        let (vis_w, vis_h) = geom.visual_size();
        page_sizes.push((vis_w, vis_h));

        let content_bytes = src.get_page_content(*page_id);
        let res = resolve_resources_chain(&src, *page_id);
        let mat = pdf_to_visual_ctm(geom);
        let form = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![geom.x0.into(), geom.y0.into(), geom.x1.into(), geom.y1.into()],
                "Matrix" => vec![
                    mat[0].into(),
                    mat[1].into(),
                    mat[2].into(),
                    mat[3].into(),
                    mat[4].into(),
                    mat[5].into(),
                ],
                "Resources" => Object::Dictionary(res),
            },
            content_bytes,
        );
        xobj_ids.push(out.add_object(form));
    }

    let (sheet_w, sheet_h, cols, rows) = if n_up == 2 {
        (841.89_f32, 595.28_f32, 2usize, 1usize)
    } else {
        (595.28_f32, 841.89_f32, 2usize, 2usize)
    };
    let cell_w = sheet_w / cols as f32;
    let cell_h = sheet_h / rows as f32;

    let pages_id = out
        .get_object(out.trailer.get(b"Root")?.as_reference()?)?
        .as_dict()?
        .get(b"Pages")?
        .as_reference()?;

    let mut new_kids = Vec::new();
    for (sheet_idx, items) in xobj_ids.chunks(n_up as usize).enumerate() {
        check_cancel(cancel)?;
        let mut ops = Vec::new();
        let mut xobj_dict = Dictionary::new();

        for (slot, &xid) in items.iter().enumerate() {
            let global_idx = sheet_idx * (n_up as usize) + slot;
            let (pw, ph) = page_sizes[global_idx];
            let col = slot % cols;
            let row = rows - 1 - (slot / cols);
            let scale = ((cell_w - 16.0) / pw).min((cell_h - 16.0) / ph);
            let draw_w = pw * scale;
            let draw_h = ph * scale;
            let x = col as f32 * cell_w + (cell_w - draw_w) * 0.5;
            let y = row as f32 * cell_h + (cell_h - draw_h) * 0.5;

            let name = format!("P{}", slot);
            xobj_dict.set(name.as_str(), xid);
            ops.push(Operation::new("q", vec![]));
            ops.push(Operation::new(
                "cm",
                vec![
                    scale.into(),
                    0.0.into(),
                    0.0.into(),
                    scale.into(),
                    x.into(),
                    y.into(),
                ],
            ));
            ops.push(Operation::new("Do", vec![Object::Name(name.into_bytes())]));
            ops.push(Operation::new("Q", vec![]));
        }

        let content_id = out.add_object(Stream::new(
            dictionary! {},
            Content { operations: ops }.encode()?,
        ));
        let page_id = out.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.0.into(), 0.0.into(), sheet_w.into(), sheet_h.into()],
            "Resources" => dictionary! { "XObject" => xobj_dict },
            "Contents" => content_id,
        });
        new_kids.push(Object::Reference(page_id));
    }

    let sheet_count = new_kids.len();
    if let Ok(Object::Dictionary(pdict)) = out.get_object_mut(pages_id) {
        pdict.set("Kids", new_kids);
        pdict.set("Count", sheet_count as u32);
    }
    out.prune_objects();
    out.renumber_objects();
    out.compress();
    save_doc_atomic(&mut out, output, cancel)?;
    Ok(sheet_count)
}

/// Overlay page 1 of `overlay_pdf` onto every page of `base_pdf`.
#[allow(dead_code)]
pub fn overlay_pdf(base_input: &Path, overlay_input: &Path, output: &Path) -> Result<usize> {
    overlay_pdf_cancellable(base_input, overlay_input, output, None)
}

pub fn overlay_pdf_cancellable(
    base_input: &Path,
    overlay_input: &Path,
    output: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let mut base = load_editable_pdf(base_input)?;
    let mut ov = load_editable_pdf(overlay_input)?;

    let base_max = base
        .objects
        .keys()
        .map(|id| id.0)
        .max()
        .unwrap_or(0)
        .max(base.max_id);
    ov.renumber_objects_with(base_max + 1);
    let ov_max = ov
        .objects
        .keys()
        .map(|id| id.0)
        .max()
        .unwrap_or(0)
        .max(ov.max_id);
    // Prevent ObjectId collision when adding new objects to base
    base.max_id = base_max.max(ov_max);

    let ov_pages = ov.get_pages();
    let (_, ov_page_id) = ov_pages
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("Overlay PDF has no pages"))?;

    let ov_geom = get_page_geometry(&ov, ov_page_id).unwrap_or(PageGeometry {
        x0: 0.0,
        y0: 0.0,
        x1: 595.28,
        y1: 841.89,
        raw_w: 595.28,
        raw_h: 841.89,
        rotate: 0,
    });
    let (ov_vis_w, ov_vis_h) = ov_geom.visual_size();
    let ov_bytes = ov.get_page_content(ov_page_id);
    let ov_res = resolve_resources_chain(&ov, ov_page_id);
    let ov_mat = pdf_to_visual_ctm(ov_geom);

    for (id, obj) in ov.objects {
        base.objects.entry(id).or_insert(obj);
    }

    let form_id = base.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![ov_geom.x0.into(), ov_geom.y0.into(), ov_geom.x1.into(), ov_geom.y1.into()],
            "Matrix" => vec![
                ov_mat[0].into(),
                ov_mat[1].into(),
                ov_mat[2].into(),
                ov_mat[3].into(),
                ov_mat[4].into(),
                ov_mat[5].into(),
            ],
            "Resources" => Object::Dictionary(ov_res),
        },
        ov_bytes,
    ));

    let base_pages = base.get_pages();
    let total = base_pages.len();
    for (_, page_id) in base_pages {
        check_cancel(cancel)?;
        let geom = get_page_geometry(&base, page_id).unwrap_or(PageGeometry {
            x0: 0.0,
            y0: 0.0,
            x1: ov_vis_w,
            y1: ov_vis_h,
            raw_w: ov_vis_w,
            raw_h: ov_vis_h,
            rotate: 0,
        });
        let (pw, ph) = geom.visual_size();
        let sx = pw / ov_vis_w.max(1.0);
        let sy = ph / ov_vis_h.max(1.0);
        let ctm = mul_ctm([sx, 0.0, 0.0, sy, 0.0, 0.0], visual_to_pdf_ctm(geom));
        let ops = vec![
            Operation::new("q", vec![]),
            ctm_to_ops(ctm),
            Operation::new("Do", vec![Object::Name(b"OvForm".to_vec())]),
            Operation::new("Q", vec![]),
        ];
        append_isolated_page_content(&mut base, page_id, ops)?;
        merge_into_page_resources(
            &mut base,
            page_id,
            b"XObject",
            vec![(b"OvForm".to_vec(), Object::Reference(form_id))],
        )?;
    }

    base.prune_objects();
    base.compress();
    save_doc_atomic(&mut base, output, cancel)?;
    Ok(total)
}

/// Stamp a signature image onto a specific 1-based page.
#[allow(dead_code)]
pub fn sign_pdf(
    input: &Path,
    sig_image: &Path,
    output: &Path,
    target_page: u32,
    x_pct: f32,
    y_pct: f32,
    width_pt: f32,
) -> Result<()> {
    sign_pdf_cancellable(
        input,
        sig_image,
        output,
        target_page,
        x_pct,
        y_pct,
        width_pt,
        None,
    )
}

pub fn sign_pdf_cancellable(
    input: &Path,
    sig_image: &Path,
    output: &Path,
    target_page: u32,
    x_pct: f32,
    y_pct: f32,
    width_pt: f32,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    let pages = doc.get_pages();
    let page_id = *pages.get(&target_page).ok_or_else(|| {
        anyhow!(
            "Page {} not found (PDF has {} pages)",
            target_page,
            pages.len()
        )
    })?;

    let dyn_img = load_image_with_exif_orientation(sig_image)?;
    let (img_id, w_px, h_px) = add_image_xobject_to_doc(&mut doc, &dyn_img)?;

    let geom = get_page_geometry(&doc, page_id).unwrap_or(PageGeometry {
        x0: 0.0,
        y0: 0.0,
        x1: 595.28,
        y1: 841.89,
        raw_w: 595.28,
        raw_h: 841.89,
        rotate: 0,
    });
    let (pw, ph) = geom.visual_size();
    let aspect = h_px as f32 / w_px.max(1) as f32;
    let draw_w = width_pt.max(20.0).min(pw).min(ph / aspect);
    let draw_h = draw_w * aspect;

    // Keep previous signatures intact when signing the same page again.
    let resources = get_or_create_page_resources(&mut doc, page_id)?;
    let images = doc.get_dictionary(resources)?
        .get(b"XObject")
        .ok()
        .and_then(|obj| deref_obj(&doc, obj))
        .and_then(|obj| obj.as_dict().ok());
    let mut name = b"SigImg".to_vec();
    let mut suffix = 1;
    while images.is_some_and(|dict| dict.has(&name)) {
        name = format!("SigImg{suffix}").into_bytes();
        suffix += 1;
    }
    let x = (pw - draw_w).max(0.0) * x_pct.clamp(0.0, 1.0);
    let y = (ph - draw_h).max(0.0) * y_pct.clamp(0.0, 1.0);

    let ctm = mul_ctm([draw_w, 0.0, 0.0, draw_h, x, y], visual_to_pdf_ctm(geom));
    let ops = vec![
        Operation::new("q", vec![]),
        ctm_to_ops(ctm),
        Operation::new("Do", vec![Object::Name(name.clone())]),
        Operation::new("Q", vec![]),
    ];
    append_isolated_page_content(&mut doc, page_id, ops)?;
    merge_into_page_resources(
        &mut doc,
        page_id,
        b"XObject",
        vec![(name, Object::Reference(img_id))],
    )?;

    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(())
}

fn resolve_annotation_appearance_stream(
    doc: &Document,
    annot: &Dictionary,
) -> Option<(Option<ObjectId>, Stream)> {
    let ap_obj = annot.get(b"AP").ok()?;
    let ap_dict = deref_obj(doc, ap_obj)?.as_dict().ok()?;
    let n_obj = ap_dict.get(b"N").ok()?;

    match n_obj {
        Object::Reference(id) => match doc.objects.get(id) {
            Some(Object::Stream(s)) => Some((Some(*id), s.clone())),
            Some(Object::Dictionary(state_dict)) => {
                let state_key = annot
                    .get(b"AS")
                    .ok()
                    .and_then(|o| deref_obj(doc, o))
                    .and_then(|o| o.as_name().ok())
                    .or_else(|| {
                        annot
                            .get(b"V")
                            .ok()
                            .and_then(|o| deref_obj(doc, o))
                            .and_then(|o| o.as_name().ok())
                    })?;
                let entry = state_dict.get(state_key).ok()?;
                if let Object::Reference(sid) = entry {
                    let s = doc.get_object(*sid).ok()?.as_stream().ok()?;
                    Some((Some(*sid), s.clone()))
                } else if let Object::Stream(s) = entry {
                    Some((None, s.clone()))
                } else {
                    None
                }
            }
            _ => None,
        },
        Object::Stream(s) => Some((None, s.clone())),
        Object::Dictionary(state_dict) => {
            let state_key = annot
                .get(b"AS")
                .ok()
                .and_then(|o| deref_obj(doc, o))
                .and_then(|o| o.as_name().ok())
                .or_else(|| {
                    annot
                        .get(b"V")
                        .ok()
                        .and_then(|o| deref_obj(doc, o))
                        .and_then(|o| o.as_name().ok())
                })?;
            let entry = state_dict.get(state_key).ok()?;
            if let Object::Reference(sid) = entry {
                let s = doc.get_object(*sid).ok()?.as_stream().ok()?;
                Some((Some(*sid), s.clone()))
            } else if let Object::Stream(s) = entry {
                Some((None, s.clone()))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Flatten interactive form fields and annotations, baking visible `/AP /N` appearance
/// streams into page content before stripping `/Annots` and `/AcroForm`.
#[allow(dead_code)]
pub fn flatten_pdf(input: &Path, output: &Path) -> Result<usize> {
    flatten_pdf_cancellable(input, output, None)
}

pub fn flatten_pdf_cancellable(
    input: &Path,
    output: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    let pages = doc.get_pages();
    let count = pages.len();

    for (_, page_id) in pages {
        check_cancel(cancel)?;
        let annots_cloned: Vec<Dictionary> = doc
            .get_page_annotations(page_id)
            .unwrap_or_default()
            .into_iter()
            .cloned()
            .collect();

        let mut ops = Vec::new();
        let mut xobj_entries = Vec::new();

        for (idx, annot) in annots_cloned.iter().enumerate() {
            // Skip Hidden (bit 2 = 2) or NoView (bit 6 = 32) annotations
            let flags = annot
                .get(b"F")
                .ok()
                .and_then(|o| obj_as_i32(&doc, o))
                .unwrap_or(0);
            if (flags & 2) != 0 || (flags & 32) != 0 {
                continue;
            }
            let Some(rect) = annot
                .get(b"Rect")
                .ok()
                .and_then(|o| parse_box_array(&doc, o))
            else {
                continue;
            };
            let rect_w = rect[2] - rect[0];
            let rect_h = rect[3] - rect[1];
            if rect_w <= 0.0 || rect_h <= 0.0 {
                continue;
            }

            let Some((existing_id, mut ap_stream)) =
                resolve_annotation_appearance_stream(&doc, annot)
            else {
                continue;
            };

            let bbox = ap_stream
                .dict
                .get(b"BBox")
                .ok()
                .and_then(|o| parse_box_array(&doc, o))
                .unwrap_or([0.0, 0.0, rect_w, rect_h]);

            let ap_mat = ap_stream
                .dict
                .get(b"Matrix")
                .ok()
                .and_then(|o| deref_obj(&doc, o))
                .and_then(|o| o.as_array().ok())
                .and_then(|arr| {
                    if arr.len() == 6 {
                        Some([
                            obj_as_f32(&doc, &arr[0])?,
                            obj_as_f32(&doc, &arr[1])?,
                            obj_as_f32(&doc, &arr[2])?,
                            obj_as_f32(&doc, &arr[3])?,
                            obj_as_f32(&doc, &arr[4])?,
                            obj_as_f32(&doc, &arr[5])?,
                        ])
                    } else {
                        None
                    }
                })
                .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

            // Transform BBox corners by ap_mat to get transformed bounding box
            let corners = [
                (bbox[0], bbox[1]),
                (bbox[2], bbox[1]),
                (bbox[0], bbox[3]),
                (bbox[2], bbox[3]),
            ];
            let mut tx_min = f32::INFINITY;
            let mut ty_min = f32::INFINITY;
            let mut tx_max = f32::NEG_INFINITY;
            let mut ty_max = f32::NEG_INFINITY;
            for (cx, cy) in corners {
                let px = ap_mat[0] * cx + ap_mat[2] * cy + ap_mat[4];
                let py = ap_mat[1] * cx + ap_mat[3] * cy + ap_mat[5];
                tx_min = tx_min.min(px);
                ty_min = ty_min.min(py);
                tx_max = tx_max.max(px);
                ty_max = ty_max.max(py);
            }
            let bw = (tx_max - tx_min).max(0.001);
            let bh = (ty_max - ty_min).max(0.001);
            let sx = rect_w / bw;
            let sy = rect_h / bh;
            let tx = rect[0] - tx_min * sx;
            let ty = rect[1] - ty_min * sy;

            let form_id = if let Some(id) = existing_id {
                // Ensure Subtype/Type are set properly for Form XObject
                if let Some(Object::Stream(s)) = doc.objects.get_mut(&id) {
                    if !s.dict.has(b"Subtype") {
                        s.dict.set("Subtype", "Form");
                    }
                    if !s.dict.has(b"Type") {
                        s.dict.set("Type", "XObject");
                    }
                }
                id
            } else {
                ap_stream.dict.set("Type", "XObject");
                ap_stream.dict.set("Subtype", "Form");
                doc.add_object(ap_stream)
            };

            let name = format!("FlatAnnot_{}_{}", page_id.0, idx);
            ops.push(Operation::new("q", vec![]));
            ops.push(Operation::new(
                "cm",
                vec![
                    sx.into(),
                    0.0.into(),
                    0.0.into(),
                    sy.into(),
                    tx.into(),
                    ty.into(),
                ],
            ));
            ops.push(Operation::new(
                "Do",
                vec![Object::Name(name.as_bytes().to_vec())],
            ));
            ops.push(Operation::new("Q", vec![]));
            xobj_entries.push((name.into_bytes(), Object::Reference(form_id)));
        }

        if !ops.is_empty() {
            append_isolated_page_content(&mut doc, page_id, ops)?;
            merge_into_page_resources(&mut doc, page_id, b"XObject", xobj_entries)?;
        }

        if let Ok(Object::Dictionary(pdict)) = doc.get_object_mut(page_id) {
            pdict.remove(b"Annots");
        }
    }

    if let Ok(catalog_id) = doc.trailer.get(b"Root").and_then(|o| o.as_reference()) {
        if let Ok(Object::Dictionary(cat)) = doc.get_object_mut(catalog_id) {
            cat.remove(b"AcroForm");
        }
    }

    doc.prune_objects();
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(count)
}

/// Remove all PDF metadata (/Info, XMP /Metadata, and /PieceInfo) for privacy.
#[allow(dead_code)]
pub fn remove_metadata(input: &Path, output: &Path) -> Result<()> {
    remove_metadata_cancellable(input, output, None)
}

pub fn remove_metadata_cancellable(
    input: &Path,
    output: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    doc.trailer.remove(b"Info");
    if let Ok(catalog_id) = doc.trailer.get(b"Root").and_then(|o| o.as_reference()) {
        if let Ok(Object::Dictionary(cat)) = doc.get_object_mut(catalog_id) {
            cat.remove(b"Metadata");
            cat.remove(b"PieceInfo");
        }
    }
    let page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
    for pid in page_ids {
        if let Ok(Object::Dictionary(pdict)) = doc.get_object_mut(pid) {
            pdict.remove(b"Metadata");
            pdict.remove(b"PieceInfo");
        }
    }
    doc.prune_objects();
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(())
}

/// Repair a PDF by re-parsing (with xref reconstruction fallback), validating `/Pages` tree,
/// pruning broken/orphan objects, and re-serializing cleanly.
#[allow(dead_code)]
pub fn repair_pdf(input: &Path, output: &Path) -> Result<usize> {
    repair_pdf_cancellable(input, output, None)
}

pub fn repair_pdf_cancellable(
    input: &Path,
    output: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let mut doc = match Document::load(input) {
        Ok(d) => d,
        Err(_) => Document::load_with_options(
            input,
            lopdf::LoadOptions {
                force_reconstruct: true,
                ..Default::default()
            },
        )
        .with_context(|| format!("Failed to repair/load {}", input.display()))?,
    };
    ensure_doc_decrypted(&mut doc)?;

    // Ensure Root Catalog & Pages tree are coherent
    let mut page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
    if page_ids.is_empty() {
        page_ids = doc
            .objects
            .iter()
            .filter_map(|(&id, obj)| {
                if obj.type_name().unwrap_or(b"") == b"Page" {
                    Some(id)
                } else {
                    None
                }
            })
            .collect();
    }
    if page_ids.is_empty() {
        bail!("Repair failed: no valid pages found in PDF.");
    }

    // Materialize inherited attrs and verify Pages root if tree was damaged
    for &pid in &page_ids {
        let _ = materialize_page_inherited_attrs(&mut doc, pid);
    }

    let existing_cat_id = doc
        .trailer
        .get(b"Root")
        .and_then(|o| o.as_reference())
        .ok()
        .filter(|&cid| matches!(doc.objects.get(&cid), Some(Object::Dictionary(_))));

    let pages_root_id = doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"Pages").ok())
        .and_then(|o| o.as_reference().ok())
        .filter(|pid| pid.0 > 0);

    let kids: Vec<Object> = page_ids.iter().map(|&id| Object::Reference(id)).collect();
    if let Some(pid) = pages_root_id {
        for &pid_page in &page_ids {
            if let Ok(Object::Dictionary(pdict)) = doc.get_object_mut(pid_page) {
                pdict.set("Parent", pid);
            }
        }
        if let Ok(Object::Dictionary(pages_dict)) = doc.get_object_mut(pid) {
            pages_dict.set("Type", "Pages");
            pages_dict.set("Kids", kids);
            pages_dict.set("Count", page_ids.len() as u32);
        } else {
            doc.objects.insert(
                pid,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => kids,
                    "Count" => page_ids.len() as u32,
                }),
            );
            if doc.max_id < pid.0 {
                doc.max_id = pid.0;
            }
        }
    } else {
        let pages_id = doc.new_object_id();
        for &pid_page in &page_ids {
            if let Ok(Object::Dictionary(pdict)) = doc.get_object_mut(pid_page) {
                pdict.set("Parent", pages_id);
            }
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_ids.len() as u32,
            }),
        );
        if let Some(cat_id) = existing_cat_id {
            if let Ok(Object::Dictionary(cat)) = doc.get_object_mut(cat_id) {
                cat.set("Pages", pages_id);
            }
        } else {
            let cat_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            doc.trailer.set("Root", cat_id);
        }
    }

    doc.delete_zero_length_streams();
    doc.prune_objects();
    doc.renumber_objects();
    doc.adjust_zero_pages();
    let pages = doc.get_pages().len();
    if pages == 0 {
        bail!("Repair failed: resulting PDF has 0 pages.");
    }
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(pages)
}

/// Web-optimize a PDF using PDF 1.5+ object streams & compressed cross-reference streams.
#[allow(dead_code)]
pub fn web_optimize_pdf(input: &Path, output: &Path) -> Result<(u64, u64)> {
    web_optimize_pdf_cancellable(input, output, None)
}

pub fn web_optimize_pdf_cancellable(
    input: &Path,
    output: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<(u64, u64)> {
    check_cancel(cancel)?;
    let before = fs::metadata(input)?.len();
    let mut doc = load_editable_pdf(input)?;
    doc.prune_objects();
    doc.delete_zero_length_streams();
    doc.renumber_objects();
    doc.compress();
    save_doc_modern_atomic(&mut doc, output, cancel)?;
    let after = fs::metadata(output)?.len();
    Ok((before, after))
}

/// Replace PDF bookmarks (/Outlines) with a flat list of (Title, 1-based Page) entries.
#[allow(dead_code)]
pub fn edit_bookmarks(input: &Path, output: &Path, bookmarks: &[(String, u32)]) -> Result<usize> {
    edit_bookmarks_cancellable(input, output, bookmarks, None)
}

pub fn edit_bookmarks_cancellable(
    input: &Path,
    output: &Path,
    bookmarks: &[(String, u32)],
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    let pages = doc.get_pages();
    let total_pages = pages.len();

    let mut valid_items = Vec::new();
    for (title, page_num) in bookmarks {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            continue;
        }
        let &page_id = pages.get(page_num).ok_or_else(|| {
            anyhow!(
                "Bookmark '{}' references page {} (PDF has {} pages).",
                trimmed,
                page_num,
                total_pages
            )
        })?;
        valid_items.push((trimmed.to_string(), page_id));
    }

    let _ = doc.delete_outlines();
    let catalog_id = doc.trailer.get(b"Root")?.as_reference()?;
    if valid_items.is_empty() {
        if let Ok(Object::Dictionary(cat)) = doc.get_object_mut(catalog_id) {
            cat.remove(b"Outlines");
        }
        doc.prune_objects();
        doc.compress();
        save_doc_atomic(&mut doc, output, cancel)?;
        return Ok(0);
    }

    let outlines_id = doc.new_object_id();
    let item_ids: Vec<ObjectId> = (0..valid_items.len())
        .map(|_| doc.new_object_id())
        .collect();

    for (i, (title, page_id)) in valid_items.iter().enumerate() {
        let mut dict = dictionary! {
            "Title" => encode_pdf_text(title.as_str()),
            "Parent" => outlines_id,
            "Dest" => vec![Object::Reference(*page_id), Object::Name(b"Fit".to_vec())],
        };
        if i > 0 {
            dict.set("Prev", item_ids[i - 1]);
        }
        if i + 1 < item_ids.len() {
            dict.set("Next", item_ids[i + 1]);
        }
        doc.objects.insert(item_ids[i], Object::Dictionary(dict));
    }

    if let (Some(&first_id), Some(&last_id)) = (item_ids.first(), item_ids.last()) {
        doc.objects.insert(
            outlines_id,
            Object::Dictionary(dictionary! {
                "Type" => "Outlines",
                "First" => first_id,
                "Last" => last_id,
                "Count" => item_ids.len() as i64,
            }),
        );
    }

    if let Ok(Object::Dictionary(cat)) = doc.get_object_mut(catalog_id) {
        cat.set("Outlines", outlines_id);
    }
    doc.prune_objects();
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(valid_items.len())
}

/// Compare two PDFs and summarize differences.
pub fn compare_pdfs(path_a: &Path, path_b: &Path) -> Result<PdfCompareReport> {
    let info_a = inspect_pdf(path_a)?;
    let info_b = inspect_pdf(path_b)?;
    let doc_a = Document::load(path_a)?;
    let doc_b = Document::load(path_b)?;

    let mut differences = Vec::new();
    if info_a.version != info_b.version {
        differences.push(format!(
            "PDF version differs: {} vs {}",
            info_a.version, info_b.version
        ));
    }
    if info_a.is_encrypted != info_b.is_encrypted {
        differences.push(format!(
            "Encryption status differs: {} vs {}",
            if info_a.is_encrypted {
                "Encrypted"
            } else {
                "Unencrypted"
            },
            if info_b.is_encrypted {
                "Encrypted"
            } else {
                "Unencrypted"
            }
        ));
    }
    if info_a.page_count != info_b.page_count {
        differences.push(format!(
            "Page count differs: {} vs {}",
            info_a.page_count, info_b.page_count
        ));
    }
    if info_a.metadata.title != info_b.metadata.title {
        differences.push(format!(
            "Title differs: '{}' vs '{}'",
            info_a.metadata.title, info_b.metadata.title
        ));
    }
    if info_a.metadata.author != info_b.metadata.author {
        differences.push(format!(
            "Author differs: '{}' vs '{}'",
            info_a.metadata.author, info_b.metadata.author
        ));
    }
    if info_a.metadata.subject != info_b.metadata.subject {
        differences.push(format!(
            "Subject differs: '{}' vs '{}'",
            info_a.metadata.subject, info_b.metadata.subject
        ));
    }
    if info_a.metadata.keywords != info_b.metadata.keywords {
        differences.push(format!(
            "Keywords differ: '{}' vs '{}'",
            info_a.metadata.keywords, info_b.metadata.keywords
        ));
    }

    let pages_a = doc_a.get_pages();
    let pages_b = doc_b.get_pages();
    let ordered_a: Vec<(u32, ObjectId)> = pages_a.into_iter().collect();
    let ordered_b: Vec<(u32, ObjectId)> = pages_b.into_iter().collect();
    let common = ordered_a.len().min(ordered_b.len());

    for idx in 0..common {
        let (p_num, pid_a) = ordered_a[idx];
        let (_, pid_b) = ordered_b[idx];
        let ga = get_page_geometry(&doc_a, pid_a);
        let gb = get_page_geometry(&doc_b, pid_b);
        if let (Some(a), Some(b)) = (ga, gb) {
            let (wa, ha) = a.visual_size();
            let (wb, hb) = b.visual_size();
            if (wa - wb).abs() > 0.5 || (ha - hb).abs() > 0.5 || a.rotate != b.rotate {
                differences.push(format!(
                    "Page {} dimensions/rotation differ: {:.1}x{:.1} ({}°) vs {:.1}x{:.1} ({}°)",
                    p_num, wa, ha, a.rotate, wb, hb, b.rotate
                ));
            }
        }
        let ca = doc_a.get_page_content(pid_a);
        let cb = doc_b.get_page_content(pid_b);
        if ca != cb {
            differences.push(format!(
                "Page {} content stream differs ({} B vs {} B)",
                p_num,
                ca.len(),
                cb.len()
            ));
        }
    }

    if differences.is_empty() {
        differences.push("No structural or page-content differences detected.".to_string());
    }

    Ok(PdfCompareReport {
        pages_a: info_a.page_count,
        pages_b: info_b.page_count,
        size_a: info_a.file_size_bytes,
        size_b: info_b.file_size_bytes,
        version_a: info_a.version,
        version_b: info_b.version,
        differences,
    })
}

// =============================================================================
// Phase 2: Production Engine Extensions (Items 8–16)
// =============================================================================

// --- Item 8: PDF to Images & PDF to Text ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageExportFormat {
    Png,
    Jpg,
}

impl ImageExportFormat {
    pub fn ext(self) -> &'static str {
        match self {
            ImageExportFormat::Png => "png",
            ImageExportFormat::Jpg => "jpg",
        }
    }
}

fn rotate_rgba_image(rgba: image::RgbaImage, rotation_delta: i32) -> image::RgbaImage {
    match ((rotation_delta % 360) + 360) % 360 {
        90 => image::imageops::rotate90(&rgba),
        180 => image::imageops::rotate180(&rgba),
        270 => image::imageops::rotate270(&rgba),
        _ => rgba,
    }
}

fn encode_exported_page(
    rgba: image::RgbaImage,
    rotation_delta: i32,
    format: ImageExportFormat,
    page_label: usize,
) -> Result<(Vec<u8>, &'static str)> {
    let rotated = rotate_rgba_image(rgba, rotation_delta);
    let mut buf = std::io::Cursor::new(Vec::new());
    match format {
        ImageExportFormat::Png => {
            image::DynamicImage::ImageRgba8(rotated)
                .write_to(&mut buf, image::ImageFormat::Png)
                .map_err(|e| anyhow!("Failed to encode page {}: {}", page_label, e))?;
        }
        ImageExportFormat::Jpg => {
            let rgb = image::DynamicImage::ImageRgba8(rotated).to_rgb8();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90);
            enc.encode_image(&rgb)
                .map_err(|e| anyhow!("Failed to encode page {}: {}", page_label, e))?;
        }
    }
    Ok((buf.into_inner(), format.ext()))
}

/// Export selected pages in organizer order, applying each page's extra rotation.
pub fn pdf_pages_to_images_cancellable(
    input: &Path,
    output_dir: &Path,
    transforms: &[PageTransform],
    format: ImageExportFormat,
    dpi: u32,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    if transforms.is_empty() {
        bail!("Select at least one page to export.");
    }
    let info = inspect_pdf(input)?;
    if info.is_encrypted {
        bail!("PDF is password-protected. Unlock it first before exporting images.");
    }
    fs::create_dir_all(output_dir)?;

    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("page");
    let clamped_dpi = dpi.clamp(72, 300);
    #[cfg(not(target_os = "linux"))]
    let target_width_px = ((8.5_f32 * clamped_dpi as f32).round() as u32).clamp(600, 2600);

    let mut exported = 0usize;
    for t in transforms {
        check_cancel(cancel)?;
        if t.original_page == 0 || t.original_page as usize > info.page_count {
            bail!("Page {} not found", t.original_page);
        }
        let page_idx = t.original_page as usize - 1;
        #[cfg(target_os = "linux")]
        let result = crate::pdf_preview::render_at_dpi(input, page_idx, clamped_dpi);
        #[cfg(not(target_os = "linux"))]
        let result = crate::pdf_preview::render_single_pdf_page(input, page_idx, target_width_px);
        let rendered =
            result.map_err(|e| anyhow!("Failed to render page {}: {}", page_idx + 1, e))?;
        let rgba = image::RgbaImage::from_raw(
            rendered.width as u32,
            rendered.height as u32,
            rendered.rgba,
        )
        .ok_or_else(|| anyhow!("Invalid image buffer for page {}", page_idx + 1))?;
        let (bytes, ext) = encode_exported_page(rgba, t.rotation_delta, format, page_idx + 1)?;
        let out_stem = format!("{}_page_{:03}", stem, t.original_page);
        let out_path = unique_file_path(output_dir, &out_stem, ext);
        write_bytes_atomic(&out_path, &bytes, cancel)?;
        exported += 1;
    }
    Ok(exported)
}

/// Export every page of a PDF to PNG or JPG images in `output_dir` at the given DPI.
#[cfg(not(target_os = "android"))]
pub fn pdf_to_images_cancellable(
    input: &Path,
    output_dir: &Path,
    format: ImageExportFormat,
    dpi: u32,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let info = inspect_pdf(input)?;
    if info.is_encrypted {
        bail!("PDF is password-protected. Unlock it first before exporting images.");
    }
    if info.page_count == 0 {
        bail!("PDF has no pages to export.");
    }
    fs::create_dir_all(output_dir)?;

    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("page");
    let clamped_dpi = dpi.clamp(72, 300);
    // Estimate pixel width from standard Letter width (8.5") scaled by DPI
    #[cfg(not(target_os = "linux"))]
    let target_width_px = ((8.5_f32 * clamped_dpi as f32).round() as u32).clamp(600, 2600);

    let mut exported = 0usize;
    for page_idx in 0..info.page_count {
        check_cancel(cancel)?;
        #[cfg(target_os = "linux")]
        let result = crate::pdf_preview::render_at_dpi(input, page_idx, clamped_dpi);
        #[cfg(not(target_os = "linux"))]
        let result = crate::pdf_preview::render_single_pdf_page(input, page_idx, target_width_px);
        let rendered = result.map_err(|e| anyhow!("Failed to render page {}: {}", page_idx + 1, e))?;
        let out_stem = format!("{}_page_{:03}", stem, page_idx + 1);
        let out_path = unique_file_path(output_dir, &out_stem, format.ext());
        let rgba = image::RgbaImage::from_raw(
            rendered.width as u32,
            rendered.height as u32,
            rendered.rgba,
        )
        .ok_or_else(|| anyhow!("Invalid image buffer for page {}", page_idx + 1))?;

        save_with_writer(&out_path, cancel, |w| {
            match format {
                ImageExportFormat::Png => {
                    let mut buf = std::io::Cursor::new(Vec::new());
                    image::DynamicImage::ImageRgba8(rgba)
                        .write_to(&mut buf, image::ImageFormat::Png)
                        .map_err(|e| anyhow!("Failed to encode page {}: {}", page_idx + 1, e))?;
                    use std::io::Write;
                    w.write_all(&buf.into_inner())?;
                }
                ImageExportFormat::Jpg => {
                    let rgb = image::DynamicImage::ImageRgba8(rgba).to_rgb8();
                    let mut buf = std::io::Cursor::new(Vec::new());
                    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90);
                    enc.encode_image(&rgb)
                        .map_err(|e| anyhow!("Failed to encode page {}: {}", page_idx + 1, e))?;
                    use std::io::Write;
                    w.write_all(&buf.into_inner())?;
                }
            }
            Ok(())
        })?;
        exported += 1;
    }
    Ok(exported)
}

/// Extract text from selected pages in organizer order into a `.txt` file.
pub fn pdf_pages_to_text_cancellable(
    input: &Path,
    output_txt: &Path,
    transforms: &[PageTransform],
    cancel: Option<&AtomicBool>,
) -> Result<(usize, usize)> {
    check_cancel(cancel)?;
    if transforms.is_empty() {
        bail!("Select at least one page to extract text from.");
    }
    let doc = load_editable_pdf(input)?;
    let pages = doc.get_pages();
    if pages.is_empty() {
        bail!("PDF has no pages.");
    }

    let mut out = String::new();
    let mut total_chars = 0usize;
    for t in transforms {
        check_cancel(cancel)?;
        if t.original_page == 0 || !pages.contains_key(&t.original_page) {
            bail!("Page {} not found", t.original_page);
        }
        let text = doc
            .extract_text(&[t.original_page])
            .map_err(|e| anyhow!("Failed to extract text from page {}: {}", t.original_page, e))?;
        let trimmed = text.trim();
        out.push_str(&format!("=== Page {} ===\n", t.original_page));
        if !trimmed.is_empty() {
            out.push_str(trimmed);
            total_chars += trimmed.chars().count();
        }
        out.push_str("\n\n");
    }

    write_bytes_atomic(output_txt, out.as_bytes(), cancel)?;
    Ok((transforms.len(), total_chars))
}

/// Extract text from every page of a PDF and write atomically to a `.txt` file.
pub fn pdf_to_text_cancellable(
    input: &Path,
    output_txt: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<(usize, usize)> {
    check_cancel(cancel)?;
    let doc = load_editable_pdf(input)?;
    let pages = doc.get_pages();
    let total = pages.len();
    if total == 0 {
        bail!("PDF has no pages.");
    }

    let mut out = String::new();
    let mut total_chars = 0usize;
    for page_num in pages.keys() {
        check_cancel(cancel)?;
        let text = doc
            .extract_text(&[*page_num])
            .map_err(|e| anyhow!("Failed to extract text from page {}: {}", page_num, e))?;
        let trimmed = text.trim();
        out.push_str(&format!("=== Page {} ===\n", page_num));
        if !trimmed.is_empty() {
            out.push_str(trimmed);
            total_chars += trimmed.chars().count();
        }
        out.push_str("\n\n");
    }

    write_bytes_atomic(output_txt, out.as_bytes(), cancel)?;
    Ok((total, total_chars))
}

// --- Item 9: Add Page Numbers (6 positions, 3 formats, start, font size, margin, range) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageNumberPosition {
    BottomCenter,
    BottomLeft,
    BottomRight,
    TopCenter,
    TopLeft,
    TopRight,
}

impl PageNumberPosition {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            PageNumberPosition::BottomCenter => "Bottom Center",
            PageNumberPosition::BottomLeft => "Bottom Left",
            PageNumberPosition::BottomRight => "Bottom Right",
            PageNumberPosition::TopCenter => "Top Center",
            PageNumberPosition::TopLeft => "Top Left",
            PageNumberPosition::TopRight => "Top Right",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageNumberFormat {
    NumberOnly,
    PageN,
    OfTotal,
}

impl PageNumberFormat {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            PageNumberFormat::NumberOnly => "1",
            PageNumberFormat::PageN => "Page 1",
            PageNumberFormat::OfTotal => "1/N",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PageNumberOptions {
    pub position: PageNumberPosition,
    pub format: PageNumberFormat,
    pub start_number: u32,
    pub font_size: f32,
    pub margin_pt: f32,
    pub page_range: String,
}

impl Default for PageNumberOptions {
    fn default() -> Self {
        Self {
            position: PageNumberPosition::BottomCenter,
            format: PageNumberFormat::OfTotal,
            start_number: 1,
            font_size: 10.0,
            margin_pt: 22.0,
            page_range: String::new(),
        }
    }
}

pub fn add_page_numbers_advanced_cancellable(
    input: &Path,
    output: &Path,
    opts: &PageNumberOptions,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    let pages = doc.get_pages();
    let total_pages = pages.len() as u32;
    if total_pages == 0 {
        bail!("PDF has no pages.");
    }

    let target_pages: HashSet<u32> = if opts.page_range.trim().is_empty() {
        (1..=total_pages).collect()
    } else {
        parse_page_ranges(&opts.page_range, total_pages)?
            .into_iter()
            .collect()
    };

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
        "Encoding" => "WinAnsiEncoding",
    });

    let font_size = opts.font_size.clamp(6.0, 48.0);
    let margin = opts.margin_pt.clamp(6.0, 144.0);
    let display_total = opts
        .start_number
        .saturating_add(total_pages.saturating_sub(1));
    let mut stamped = 0usize;

    for (page_num, page_id) in pages {
        check_cancel(cancel)?;
        if !target_pages.contains(&page_num) {
            continue;
        }
        let geom = get_page_geometry(&doc, page_id).unwrap_or(PageGeometry {
            x0: 0.0,
            y0: 0.0,
            x1: 595.28,
            y1: 841.89,
            raw_w: 595.28,
            raw_h: 841.89,
            rotate: 0,
        });
        let (vis_w, vis_h) = geom.visual_size();
        let vis_ctm = visual_to_pdf_ctm(geom);
        let display_n = opts.start_number.saturating_add(page_num.saturating_sub(1));
        let label = match opts.format {
            PageNumberFormat::NumberOnly => format!("{}", display_n),
            PageNumberFormat::PageN => format!("Page {}", display_n),
            PageNumberFormat::OfTotal => format!("{}/{}", display_n, display_total),
        };
        let label_bytes = encode_winansi_text(&label);
        let label_w = estimate_helvetica_bold_width(&label_bytes, font_size);

        let nx = match opts.position {
            PageNumberPosition::BottomLeft | PageNumberPosition::TopLeft => margin,
            PageNumberPosition::BottomCenter | PageNumberPosition::TopCenter => {
                ((vis_w - label_w) * 0.5).max(margin * 0.5)
            }
            PageNumberPosition::BottomRight | PageNumberPosition::TopRight => {
                (vis_w - label_w - margin).max(margin * 0.5)
            }
        };
        let ny = match opts.position {
            PageNumberPosition::BottomLeft
            | PageNumberPosition::BottomCenter
            | PageNumberPosition::BottomRight => margin,
            PageNumberPosition::TopLeft
            | PageNumberPosition::TopCenter
            | PageNumberPosition::TopRight => (vis_h - margin - font_size).max(margin),
        };

        let ops = vec![
            Operation::new("q", vec![]),
            ctm_to_ops(vis_ctm),
            Operation::new("BT", vec![]),
            Operation::new("rg", vec![0.25.into(), 0.25.into(), 0.25.into()]),
            Operation::new("Tf", vec![Object::Name(b"FPn".to_vec()), font_size.into()]),
            Operation::new("Td", vec![nx.into(), ny.into()]),
            Operation::new(
                "Tj",
                vec![Object::String(label_bytes, StringFormat::Literal)],
            ),
            Operation::new("ET", vec![]),
            Operation::new("Q", vec![]),
        ];

        append_isolated_page_content(&mut doc, page_id, ops)?;
        merge_into_page_resources(
            &mut doc,
            page_id,
            b"Font",
            vec![(b"FPn".to_vec(), Object::Reference(font_id))],
        )?;
        stamped += 1;
    }

    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(stamped)
}

// --- Item 10: Advanced Watermark (image watermark, color, position/tile, page range) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatermarkPosition {
    Center,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Tile,
}

impl WatermarkPosition {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            WatermarkPosition::Center => "Center",
            WatermarkPosition::TopLeft => "Top Left",
            WatermarkPosition::TopRight => "Top Right",
            WatermarkPosition::BottomLeft => "Bottom Left",
            WatermarkPosition::BottomRight => "Bottom Right",
            WatermarkPosition::Tile => "Tile (Grid)",
        }
    }
}

#[derive(Debug, Clone)]
pub struct WatermarkConfig {
    pub text: String,
    pub image_path: Option<PathBuf>,
    pub font_size: f32,
    pub angle_deg: f32,
    pub opacity: f32,
    pub color_rgb: [f32; 3],
    pub position: WatermarkPosition,
    pub page_range: String,
    pub image_scale: f32,
}

impl Default for WatermarkConfig {
    fn default() -> Self {
        Self {
            text: "CONFIDENTIAL".to_string(),
            image_path: None,
            font_size: 46.0,
            angle_deg: 38.0,
            opacity: 0.25,
            color_rgb: [0.45, 0.45, 0.45],
            position: WatermarkPosition::Center,
            page_range: String::new(),
            image_scale: 0.25,
        }
    }
}

pub fn add_watermark_advanced_cancellable(
    input: &Path,
    output: &Path,
    cfg: &WatermarkConfig,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    let wm_trimmed = cfg.text.trim();
    if wm_trimmed.is_empty() && cfg.image_path.is_none() {
        bail!("Enter watermark text or select a watermark image.");
    }
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    let pages = doc.get_pages();
    let total_pages = pages.len() as u32;
    if total_pages == 0 {
        bail!("PDF has no pages.");
    }

    let target_pages: HashSet<u32> = if cfg.page_range.trim().is_empty() {
        (1..=total_pages).collect()
    } else {
        parse_page_ranges(&cfg.page_range, total_pages)?
            .into_iter()
            .collect()
    };

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
        "Encoding" => "WinAnsiEncoding",
    });

    let gs_id = doc.add_object(dictionary! {
        "Type" => "ExtGState",
        "ca" => cfg.opacity.clamp(0.05, 1.0),
        "CA" => cfg.opacity.clamp(0.05, 1.0),
    });

    // Optional image watermark XObject
    let img_xobj: Option<(ObjectId, f32, f32)> = if let Some(ref img_path) = cfg.image_path {
        let dyn_img = image::open(img_path)
            .with_context(|| format!("Failed to open watermark image {}", img_path.display()))?;
        let rgba = dyn_img.to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut rgb_raw = Vec::with_capacity((w * h * 3) as usize);
        let mut alpha_raw = Vec::with_capacity((w * h) as usize);
        let mut has_alpha = false;
        for px in rgba.pixels() {
            rgb_raw.push(px[0]);
            rgb_raw.push(px[1]);
            rgb_raw.push(px[2]);
            alpha_raw.push(px[3]);
            if px[3] < 255 {
                has_alpha = true;
            }
        }
        let smask_id = if has_alpha {
            let mut smask_stream = Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => w as i64,
                    "Height" => h as i64,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                alpha_raw,
            );
            let _ = smask_stream.compress();
            Some(doc.add_object(smask_stream))
        } else {
            None
        };
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        };
        if let Some(sid) = smask_id {
            dict.set("SMask", Object::Reference(sid));
        }
        let mut img_stream = Stream::new(dict, rgb_raw);
        let _ = img_stream.compress();
        Some((doc.add_object(img_stream), w as f32, h as f32))
    } else {
        None
    };

    let rad = cfg.angle_deg.to_radians();
    let cos = rad.cos();
    let sin = rad.sin();
    let font_size = cfg.font_size.max(10.0);
    let wm_bytes = encode_winansi_text(wm_trimmed);
    let wm_text_w = estimate_helvetica_bold_width(&wm_bytes, font_size);
    let [cr, cg, cb] = cfg.color_rgb;
    let mut stamped = 0usize;

    for (page_num, page_id) in pages {
        check_cancel(cancel)?;
        if !target_pages.contains(&page_num) {
            continue;
        }
        let geom = get_page_geometry(&doc, page_id).unwrap_or(PageGeometry {
            x0: 0.0,
            y0: 0.0,
            x1: 595.28,
            y1: 841.89,
            raw_w: 595.28,
            raw_h: 841.89,
            rotate: 0,
        });
        let (vis_w, vis_h) = geom.visual_size();
        let vis_ctm = visual_to_pdf_ctm(geom);
        let mut ops: Vec<Operation> = Vec::new();

        let anchor_points: Vec<(f32, f32)> = match cfg.position {
            WatermarkPosition::Center => vec![(vis_w * 0.5, vis_h * 0.5)],
            WatermarkPosition::TopLeft => vec![(vis_w * 0.22, vis_h * 0.80)],
            WatermarkPosition::TopRight => vec![(vis_w * 0.78, vis_h * 0.80)],
            WatermarkPosition::BottomLeft => vec![(vis_w * 0.22, vis_h * 0.20)],
            WatermarkPosition::BottomRight => vec![(vis_w * 0.78, vis_h * 0.20)],
            WatermarkPosition::Tile => {
                let mut pts = Vec::new();
                for gy in [0.2_f32, 0.5, 0.8] {
                    for gx in [0.25_f32, 0.75] {
                        pts.push((vis_w * gx, vis_h * gy));
                    }
                }
                pts
            }
        };

        if let Some((_, iw, ih)) = img_xobj {
            let draw_w = (vis_w * cfg.image_scale.clamp(0.05, 0.9)).max(24.0);
            let draw_h = draw_w * (ih / iw.max(1.0));
            for &(ax, ay) in &anchor_points {
                let tx = ax - draw_w * 0.5;
                let ty = ay - draw_h * 0.5;
                ops.push(Operation::new("q", vec![]));
                ops.push(ctm_to_ops(vis_ctm));
                ops.push(Operation::new("gs", vec![Object::Name(b"GSWm".to_vec())]));
                ops.push(Operation::new(
                    "cm",
                    vec![
                        draw_w.into(),
                        0.0.into(),
                        0.0.into(),
                        draw_h.into(),
                        tx.into(),
                        ty.into(),
                    ],
                ));
                ops.push(Operation::new("Do", vec![Object::Name(b"ImWm".to_vec())]));
                ops.push(Operation::new("Q", vec![]));
            }
        } else if !wm_bytes.is_empty() {
            let half_w = wm_text_w * 0.5;
            let half_h = font_size * 0.35;
            for &(ax, ay) in &anchor_points {
                let tx = ax - (half_w * cos - half_h * sin);
                let ty = ay - (half_w * sin + half_h * cos);
                ops.push(Operation::new("q", vec![]));
                ops.push(ctm_to_ops(vis_ctm));
                ops.push(Operation::new("gs", vec![Object::Name(b"GSWm".to_vec())]));
                ops.push(Operation::new("BT", vec![]));
                ops.push(Operation::new(
                    "rg",
                    vec![
                        cr.clamp(0.0, 1.0).into(),
                        cg.clamp(0.0, 1.0).into(),
                        cb.clamp(0.0, 1.0).into(),
                    ],
                ));
                ops.push(Operation::new(
                    "Tf",
                    vec![Object::Name(b"FWm".to_vec()), font_size.into()],
                ));
                ops.push(Operation::new(
                    "Tm",
                    vec![
                        cos.into(),
                        sin.into(),
                        (-sin).into(),
                        cos.into(),
                        tx.into(),
                        ty.into(),
                    ],
                ));
                ops.push(Operation::new(
                    "Tj",
                    vec![Object::String(wm_bytes.clone(), StringFormat::Literal)],
                ));
                ops.push(Operation::new("ET", vec![]));
                ops.push(Operation::new("Q", vec![]));
            }
        }

        if !ops.is_empty() {
            append_isolated_page_content(&mut doc, page_id, ops)?;
            merge_into_page_resources(
                &mut doc,
                page_id,
                b"Font",
                vec![(b"FWm".to_vec(), Object::Reference(font_id))],
            )?;
            merge_into_page_resources(
                &mut doc,
                page_id,
                b"ExtGState",
                vec![(b"GSWm".to_vec(), Object::Reference(gs_id))],
            )?;
            if let Some((img_id, _, _)) = img_xobj {
                merge_into_page_resources(
                    &mut doc,
                    page_id,
                    b"XObject",
                    vec![(b"ImWm".to_vec(), Object::Reference(img_id))],
                )?;
            }
            stamped += 1;
        }
    }

    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(stamped)
}

// --- Item 11: Protect PDF (AES-256 + Permissions) ---

#[derive(Debug, Clone, Copy)]
pub struct PdfPermissions {
    pub allow_print: bool,
    pub allow_copy: bool,
    pub allow_edit: bool,
}

impl Default for PdfPermissions {
    fn default() -> Self {
        Self {
            allow_print: true,
            allow_copy: true,
            allow_edit: false,
        }
    }
}

fn generate_random_32_bytes() -> [u8; 32] {
    #[cfg(windows)]
    {
        extern "system" {
            fn SystemFunction036(buf: *mut u8, len: u32) -> u8;
        }
        let mut key = [0u8; 32];
        // SAFETY: RtlGenRandom fills the provided valid buffer of length 32.
        let ok = unsafe { SystemFunction036(key.as_mut_ptr(), key.len() as u32) };
        if ok != 0 {
            return key;
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(mut f) = File::open("/dev/urandom") {
            use std::io::Read;
            let mut key = [0u8; 32];
            if f.read_exact(&mut key).is_ok() {
                return key;
            }
        }
    }
    // Fallback entropy mix if OS RNG is unavailable
    let id1 = generate_unique_file_id(Path::new("rustpdf-aes256-a"));
    let id2 = generate_unique_file_id(Path::new("rustpdf-aes256-b"));
    let mut key = [0u8; 32];
    key[..16].copy_from_slice(&id1);
    key[16..].copy_from_slice(&id2);
    key
}

/// Encrypt a PDF with AES-256 (PDF 2.0 / V5 / R6) and explicit permission flags.
pub fn protect_pdf_aes256_cancellable(
    input: &Path,
    output: &Path,
    user_password: &str,
    owner_password: &str,
    perms: PdfPermissions,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    if user_password.is_empty() && owner_password.is_empty() {
        bail!("Provide at least a user or owner password.");
    }
    check_cancel(cancel)?;
    let mut doc =
        Document::load(input).with_context(|| format!("Failed to load {}", input.display()))?;
    if doc.is_encrypted() || doc.was_encrypted() {
        bail!("PDF is already encrypted. Unlock it first before re-encrypting.");
    }

    let owner = if owner_password.is_empty() {
        user_password
    } else {
        owner_password
    };

    if doc.trailer.get(b"ID").is_err() {
        let id = generate_unique_file_id(input);
        let id_obj = Object::String(id.to_vec(), StringFormat::Hexadecimal);
        doc.trailer.set("ID", vec![id_obj.clone(), id_obj]);
    }
    if doc.version.as_str() < "2.0" {
        doc.version = "2.0".to_string();
    }

    doc.prune_objects();
    doc.compress();

    let mut flags = lopdf::Permissions::empty();
    if perms.allow_print {
        flags |= lopdf::Permissions::PRINTABLE | lopdf::Permissions::PRINTABLE_IN_HIGH_QUALITY;
    }
    if perms.allow_copy {
        flags |= lopdf::Permissions::COPYABLE | lopdf::Permissions::COPYABLE_FOR_ACCESSIBILITY;
    }
    if perms.allow_edit {
        flags |= lopdf::Permissions::MODIFIABLE
            | lopdf::Permissions::ANNOTABLE
            | lopdf::Permissions::FILLABLE
            | lopdf::Permissions::ASSEMBLABLE;
    }

    let mut crypt_filters = std::collections::BTreeMap::new();
    crypt_filters.insert(
        b"StdCF".to_vec(),
        Arc::new(lopdf::encryption::crypt_filters::Aes256CryptFilter)
            as Arc<dyn lopdf::encryption::crypt_filters::CryptFilter>,
    );
    #[cfg(not(target_os = "android"))]
    let file_key = generate_random_32_bytes();
    #[cfg(target_os = "android")]
    let file_key = {
        use std::io::Read;
        let mut bytes = [0u8; 32];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        bytes
    };

    let state =
        lopdf::encryption::EncryptionState::try_from(lopdf::encryption::EncryptionVersion::V5 {
            encrypt_metadata: true,
            crypt_filters,
            file_encryption_key: &file_key,
            stream_filter: b"StdCF".to_vec(),
            string_filter: b"StdCF".to_vec(),
            owner_password: owner,
            user_password,
            permissions: flags,
        })?;
    doc.encrypt(&state)?;
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(())
}

// --- Item 12: Compress PDF (quality slider, target size, size estimate) ---

/// Fast heuristic estimate of compressed PDF size in bytes (offline, non-destructive).
pub fn estimate_compressed_size_bytes(input: &Path, quality: u8) -> u64 {
    let orig = fs::metadata(input).map(|m| m.len()).unwrap_or(0);
    if orig == 0 {
        return 0;
    }
    let q = quality.clamp(15, 95) as f64;
    let ratio = (0.35 + 0.60 * (q / 95.0)).clamp(0.32, 0.96);
    ((orig as f64) * ratio).round() as u64
}

fn recompress_doc_with_quality(
    doc: &mut Document,
    quality: u8,
    max_dim: Option<u32>,
    strip_metadata: bool,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    if strip_metadata {
        doc.trailer.remove(b"Info");
        if let Ok(catalog_id) = doc.trailer.get(b"Root").and_then(|o| o.as_reference()) {
            if let Ok(Object::Dictionary(cat)) = doc.get_object_mut(catalog_id) {
                cat.remove(b"Metadata");
                cat.remove(b"PieceInfo");
            }
        }
    }
    let mask_ids = collect_mask_object_ids(doc);
    let image_ids: Vec<ObjectId> = doc
        .objects
        .iter()
        .filter_map(|(&id, obj)| {
            let s = obj.as_stream().ok()?;
            if s.dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) == Some(b"Image") {
                Some(id)
            } else {
                None
            }
        })
        .collect();

    for id in image_ids {
        check_cancel(cancel)?;
        if mask_ids.contains(&id) {
            continue;
        }
        let Some(stream) = doc.objects.get(&id).and_then(|o| o.as_stream().ok()) else {
            continue;
        };
        if stream
            .dict
            .get(b"ImageMask")
            .ok()
            .and_then(|o| o.as_bool().ok())
            == Some(true)
            || stream.dict.has(b"Decode")
        {
            continue;
        }
        let bpc = stream
            .dict
            .get(b"BitsPerComponent")
            .ok()
            .and_then(|o| obj_as_i32(doc, o))
            .unwrap_or(0);
        if bpc != 8 {
            continue;
        }
        let Some(w) = stream
            .dict
            .get(b"Width")
            .ok()
            .and_then(|o| obj_as_i32(doc, o))
            .filter(|&v| v > 0)
            .map(|v| v as u32)
        else {
            continue;
        };
        let Some(h) = stream
            .dict
            .get(b"Height")
            .ok()
            .and_then(|o| obj_as_i32(doc, o))
            .filter(|&v| v > 0)
            .map(|v| v as u32)
        else {
            continue;
        };
        if (w as u64) * (h as u64) < 64 * 64 {
            continue;
        }
        let Some(channels) = stream
            .dict
            .get(b"ColorSpace")
            .ok()
            .and_then(|cs| color_space_channels(doc, cs))
            .filter(|&c| c == 1 || c == 3)
        else {
            continue;
        };
        let has_mask = stream.dict.has(b"SMask") || stream.dict.has(b"Mask");
        let filters = stream.filters().unwrap_or_default();
        let orig_len = stream.content.len();

        let decoded: Option<(u32, u32, Vec<u8>)> = if is_lossless_reencodable_image(&filters) {
            stream.get_plain_content().ok().and_then(|plain| {
                if plain.len() == (w as usize) * (h as usize) * channels {
                    Some((w, h, plain))
                } else {
                    None
                }
            })
        } else if filters.as_slice() == [b"DCTDecode".as_slice()] {
            image::load_from_memory_with_format(&stream.content, image::ImageFormat::Jpeg)
                .ok()
                .map(|img| {
                    let raw = if channels == 1 {
                        img.to_luma8().into_raw()
                    } else {
                        img.to_rgb8().into_raw()
                    };
                    (w, h, raw)
                })
        } else {
            None
        };

        let Some((cur_w, cur_h, cur_raw)) = decoded else {
            continue;
        };

        let (out_w, out_h, out_raw) = if let Some(limit) = max_dim {
            if !has_mask && cur_w.max(cur_h) > limit {
                let scale = (limit as f32) / (cur_w.max(cur_h) as f32);
                let nw = ((cur_w as f32) * scale).round().max(1.0) as u32;
                let nh = ((cur_h as f32) * scale).round().max(1.0) as u32;
                let resized = if channels == 3 {
                    RgbImage::from_raw(cur_w, cur_h, cur_raw).map(|img| {
                        DynamicImage::ImageRgb8(img)
                            .resize_exact(nw, nh, image::imageops::FilterType::Triangle)
                            .to_rgb8()
                            .into_raw()
                    })
                } else {
                    image::GrayImage::from_raw(cur_w, cur_h, cur_raw).map(|img| {
                        DynamicImage::ImageLuma8(img)
                            .resize_exact(nw, nh, image::imageops::FilterType::Triangle)
                            .to_luma8()
                            .into_raw()
                    })
                };
                match resized {
                    Some(buf) => (nw, nh, buf),
                    None => continue,
                }
            } else {
                (cur_w, cur_h, cur_raw)
            }
        } else {
            (cur_w, cur_h, cur_raw)
        };

        if let Ok(jpeg_buf) = encode_jpeg_bytes(&out_raw, out_w, out_h, channels, quality) {
            if jpeg_buf.len() < orig_len {
                if let Some(Object::Stream(s_mut)) = doc.objects.get_mut(&id) {
                    s_mut.dict.set("Width", out_w as i64);
                    s_mut.dict.set("Height", out_h as i64);
                    s_mut.dict.set("Filter", "DCTDecode");
                    s_mut.dict.remove(b"DecodeParms");
                    s_mut.set_content(jpeg_buf);
                }
            }
        }
    }
    Ok(())
}

pub fn compress_pdf_advanced_cancellable(
    input: &Path,
    output: &Path,
    quality: u8,
    max_dim: Option<u32>,
    target_size_kb: Option<u64>,
    strip_metadata: bool,
    cancel: Option<&AtomicBool>,
) -> Result<(u64, u64)> {
    check_cancel(cancel)?;
    let before = fs::metadata(input)?.len();

    let attempts: Vec<(u8, Option<u32>)> = if target_size_kb.is_some() {
        let mut list = vec![(quality.clamp(15, 95), max_dim)];
        for (q, d) in [
            (60u8, Some(1600u32)),
            (45, Some(1280)),
            (30, Some(1024)),
            (20, Some(800)),
        ] {
            if q < quality {
                list.push((q, d));
            }
        }
        list
    } else {
        vec![(quality.clamp(15, 95), max_dim)]
    };

    let target_bytes = target_size_kb.map(|kb| kb.saturating_mul(1024));
    let mut best_after = before;

    for (attempt_q, attempt_dim) in attempts {
        check_cancel(cancel)?;
        let mut doc = load_editable_pdf(input)?;
        doc.prune_objects();
        doc.delete_zero_length_streams();
        recompress_doc_with_quality(&mut doc, attempt_q, attempt_dim, strip_metadata, cancel)?;
        doc.compress();
        save_doc_atomic(&mut doc, output, cancel)?;
        let after = fs::metadata(output)?.len();
        best_after = after;
        if let Some(target) = target_bytes {
            if after <= target {
                break;
            }
        } else {
            break;
        }
    }

    Ok((before, best_after))
}

// --- Item 13: Redact PDF (true content removal + opaque box) ---

/// Normalized redaction box in visual page coordinates (origin top-left, `0.0..=1.0`).
#[derive(Debug, Clone, Copy)]
pub struct RedactionRect {
    pub page: u32, // 1-based page number
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl RedactionRect {
    pub fn normalized(self) -> Self {
        Self {
            page: self.page,
            x0: self.x0.min(self.x1).clamp(0.0, 1.0),
            y0: self.y0.min(self.y1).clamp(0.0, 1.0),
            x1: self.x0.max(self.x1).clamp(0.0, 1.0),
            y1: self.y0.max(self.y1).clamp(0.0, 1.0),
        }
    }
}

/// Permanently remove text and image drawing ops falling inside the given boxes,
/// then draw solid black rectangles over the redacted regions.
pub fn redact_pdf_cancellable(
    input: &Path,
    output: &Path,
    rects: &[RedactionRect],
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    if rects.is_empty() {
        bail!("Draw at least one redaction box on the preview first.");
    }
    check_cancel(cancel)?;
    let mut doc = load_editable_pdf(input)?;
    let pages = doc.get_pages();
    let mut by_page: HashMap<u32, Vec<RedactionRect>> = HashMap::new();
    for r in rects {
        let nr = r.normalized();
        if (nr.x1 - nr.x0) > 0.002 && (nr.y1 - nr.y0) > 0.002 {
            by_page.entry(nr.page).or_default().push(nr);
        }
    }
    if by_page.is_empty() {
        bail!("No valid redaction areas selected.");
    }

    let mut applied = 0usize;
    for (page_num, page_rects) in &by_page {
        check_cancel(cancel)?;
        let Some(&page_id) = pages.get(page_num) else {
            continue;
        };
        let geom = get_page_geometry(&doc, page_id).unwrap_or(PageGeometry {
            x0: 0.0,
            y0: 0.0,
            x1: 595.28,
            y1: 841.89,
            raw_w: 595.28,
            raw_h: 841.89,
            rotate: 0,
        });
        let (vis_w, vis_h) = geom.visual_size();
        // Convert normalized top-left rects to PDF bottom-left rects
        let pdf_boxes: Vec<(f32, f32, f32, f32)> = page_rects
            .iter()
            .map(|r| {
                let bx0 = geom.x0 + r.x0 * vis_w;
                let bx1 = geom.x0 + r.x1 * vis_w;
                let by0 = geom.y0 + (1.0 - r.y1) * vis_h;
                let by1 = geom.y0 + (1.0 - r.y0) * vis_h;
                (bx0, by0, bx1, by1)
            })
            .collect();

        // Parse & strip text/image ops whose position falls inside any redaction box
        let raw_content = doc.get_page_content(page_id);
        {
            if let Ok(mut content) = Content::decode(&raw_content) {
                let mut cur_tx = 0.0_f32;
                let mut cur_ty = 0.0_f32;
                let mut cur_leading = 0.0_f32;
                let mut cur_ctm = [1.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0];
                let mut ctm_stack: Vec<[f32; 6]> = Vec::new();
                let mut filtered_ops = Vec::with_capacity(content.operations.len());

                let in_any_box = |px: f32, py: f32| -> bool {
                    pdf_boxes.iter().any(|&(bx0, by0, bx1, by1)| {
                        px >= bx0 - 4.0 && px <= bx1 + 4.0 && py >= by0 - 4.0 && py <= by1 + 4.0
                    })
                };

                for op in content.operations.drain(..) {
                    match op.operator.as_str() {
                        "q" => {
                            ctm_stack.push(cur_ctm);
                            filtered_ops.push(op);
                        }
                        "Q" => {
                            if let Some(prev) = ctm_stack.pop() {
                                cur_ctm = prev;
                            }
                            filtered_ops.push(op);
                        }
                        "cm" if op.operands.len() == 6 => {
                            if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                                obj_as_f32(&doc, &op.operands[0]),
                                obj_as_f32(&doc, &op.operands[1]),
                                obj_as_f32(&doc, &op.operands[2]),
                                obj_as_f32(&doc, &op.operands[3]),
                                obj_as_f32(&doc, &op.operands[4]),
                                obj_as_f32(&doc, &op.operands[5]),
                            ) {
                                cur_ctm = [
                                    cur_ctm[0] * a + cur_ctm[2] * b,
                                    cur_ctm[1] * a + cur_ctm[3] * b,
                                    cur_ctm[0] * c + cur_ctm[2] * d,
                                    cur_ctm[1] * c + cur_ctm[3] * d,
                                    cur_ctm[0] * e + cur_ctm[2] * f + cur_ctm[4],
                                    cur_ctm[1] * e + cur_ctm[3] * f + cur_ctm[5],
                                ];
                            }
                            filtered_ops.push(op);
                        }
                        "BT" => {
                            cur_tx = 0.0;
                            cur_ty = 0.0;
                            filtered_ops.push(op);
                        }
                        "TL" if op.operands.len() == 1 => {
                            if let Some(v) = obj_as_f32(&doc, &op.operands[0]) {
                                cur_leading = v;
                            }
                            filtered_ops.push(op);
                        }
                        "Tm" if op.operands.len() == 6 => {
                            if let (Some(e), Some(f)) = (
                                obj_as_f32(&doc, &op.operands[4]),
                                obj_as_f32(&doc, &op.operands[5]),
                            ) {
                                cur_tx = e;
                                cur_ty = f;
                            }
                            filtered_ops.push(op);
                        }
                        "Td" | "TD" if op.operands.len() == 2 => {
                            if let (Some(dx), Some(dy)) = (
                                obj_as_f32(&doc, &op.operands[0]),
                                obj_as_f32(&doc, &op.operands[1]),
                            ) {
                                if op.operator == "TD" {
                                    cur_leading = -dy;
                                }
                                cur_tx += dx;
                                cur_ty += dy;
                            }
                            filtered_ops.push(op);
                        }
                        "T*" => {
                            cur_ty -= cur_leading;
                            filtered_ops.push(op);
                        }
                        "Tj" | "TJ" | "'" | "\"" => {
                            let gx = cur_ctm[0] * cur_tx + cur_ctm[2] * cur_ty + cur_ctm[4];
                            let gy = cur_ctm[1] * cur_tx + cur_ctm[3] * cur_ty + cur_ctm[5];
                            if !in_any_box(gx, gy) {
                                filtered_ops.push(op);
                            }
                        }
                        "Do" => {
                            let ix = cur_ctm[4] + cur_ctm[0] * 0.5;
                            let iy = cur_ctm[5] + cur_ctm[3] * 0.5;
                            if !in_any_box(ix, iy) {
                                filtered_ops.push(op);
                            }
                        }
                        _ => filtered_ops.push(op),
                    }
                }
                content.operations = filtered_ops;
                if let Ok(encoded) = content.encode() {
                    let _ = doc.change_page_content(page_id, encoded);
                }
            }
        }

        // Paint opaque black marker rectangles over the redacted areas
        let vis_ctm = visual_to_pdf_ctm(geom);
        let mut draw_ops = vec![
            Operation::new("q", vec![]),
            ctm_to_ops(vis_ctm),
            Operation::new("rg", vec![0.0.into(), 0.0.into(), 0.0.into()]),
        ];
        for r in page_rects {
            let rx = r.x0 * vis_w;
            let ry = (1.0 - r.y1) * vis_h;
            let rw = (r.x1 - r.x0) * vis_w;
            let rh = (r.y1 - r.y0) * vis_h;
            draw_ops.push(Operation::new(
                "re",
                vec![rx.into(), ry.into(), rw.into(), rh.into()],
            ));
            draw_ops.push(Operation::new("f", vec![]));
            applied += 1;
        }
        draw_ops.push(Operation::new("Q", vec![]));
        append_isolated_page_content(&mut doc, page_id, draw_ops)?;
    }

    doc.prune_objects();
    doc.compress();
    save_doc_atomic(&mut doc, output, cancel)?;
    Ok(applied)
}

// --- Item 14: Split PDF (Ranges, Burst, Every N, By Size, By Bookmarks) ---

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum SplitMode {
    Ranges(String),
    BurstAll,
    EveryN(u32),
    BySizeKb(u64),
    ByBookmarks,
}

fn save_page_subset(
    base_doc: &Document,
    total_pages: u32,
    keep_pages: &[u32],
    out_file: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let keep_set: HashSet<u32> = keep_pages.iter().copied().collect();
    let mut doc = base_doc.clone();
    let to_delete: Vec<u32> = (1..=total_pages)
        .filter(|p| !keep_set.contains(p))
        .collect();
    doc.delete_pages(&to_delete);
    doc.prune_objects();
    doc.renumber_objects();
    doc.compress();
    save_doc_atomic(&mut doc, out_file, cancel)
}

pub fn split_pdf_advanced_cancellable(
    input: &Path,
    mode: SplitMode,
    output_path_or_dir: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    match mode {
        SplitMode::Ranges(expr) => {
            split_pdf_cancellable(input, &expr, false, output_path_or_dir, cancel)
        }
        SplitMode::BurstAll => split_pdf_cancellable(input, "", true, output_path_or_dir, cancel),
        SplitMode::EveryN(n) => {
            let chunk = n.max(1);
            check_cancel(cancel)?;
            let mut base_doc = load_editable_pdf(input)?;
            let pages = base_doc.get_pages();
            let total = pages.len() as u32;
            if total == 0 {
                bail!("PDF has no pages.");
            }
            for &pid in pages.values() {
                materialize_page_inherited_attrs(&mut base_doc, pid)?;
            }
            fs::create_dir_all(output_path_or_dir)?;
            let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("part");
            let mut parts = 0usize;
            let mut start = 1u32;
            while start <= total {
                check_cancel(cancel)?;
                let end = (start + chunk - 1).min(total);
                let keep: Vec<u32> = (start..=end).collect();
                parts += 1;
                let out_stem = format!("{}_part_{:03}_p{}-{}", stem, parts, start, end);
                let out_file = unique_file_path(output_path_or_dir, &out_stem, "pdf");
                save_page_subset(&base_doc, total, &keep, &out_file, cancel)?;
                start = end + 1;
            }
            Ok(parts)
        }
        SplitMode::BySizeKb(max_kb) => {
            let max_bytes = max_kb.max(32).saturating_mul(1024);
            check_cancel(cancel)?;
            let total_file_bytes = fs::metadata(input)?.len();
            let mut base_doc = load_editable_pdf(input)?;
            let pages = base_doc.get_pages();
            let total = pages.len() as u32;
            if total == 0 {
                bail!("PDF has no pages.");
            }
            for &pid in pages.values() {
                materialize_page_inherited_attrs(&mut base_doc, pid)?;
            }
            fs::create_dir_all(output_path_or_dir)?;
            let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("part");
            let est_per_page = (total_file_bytes / (total as u64)).max(1);
            let pages_per_part = (max_bytes / est_per_page).max(1) as u32;
            let mut parts = 0usize;
            let mut start = 1u32;
            while start <= total {
                check_cancel(cancel)?;
                let end = (start + pages_per_part - 1).min(total);
                let keep: Vec<u32> = (start..=end).collect();
                parts += 1;
                let out_stem = format!("{}_size_{:03}", stem, parts);
                let out_file = unique_file_path(output_path_or_dir, &out_stem, "pdf");
                save_page_subset(&base_doc, total, &keep, &out_file, cancel)?;
                start = end + 1;
            }
            Ok(parts)
        }
        SplitMode::ByBookmarks => {
            check_cancel(cancel)?;
            let info = inspect_pdf(input)?;
            // Flatten the bookmarks tree to get all page numbers
            let flat_bookmarks = flatten_bookmarks(&info.bookmarks);
            if flat_bookmarks.is_empty() {
                bail!("This PDF has no bookmarks/outlines to split by.");
            }
            let total = info.page_count as u32;
            let mut starts: Vec<u32> = flat_bookmarks
                .iter()
                .map(|(_, p)| (*p).clamp(1, total))
                .collect();
            starts.sort_unstable();
            starts.dedup();
            if starts.first().copied() != Some(1) {
                starts.insert(0, 1);
            }
            let mut base_doc = load_editable_pdf(input)?;
            let pages = base_doc.get_pages();
            for &pid in pages.values() {
                materialize_page_inherited_attrs(&mut base_doc, pid)?;
            }
            fs::create_dir_all(output_path_or_dir)?;
            let stem = input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("chapter");
            let mut parts = 0usize;
            for (i, &start) in starts.iter().enumerate() {
                check_cancel(cancel)?;
                let end = starts
                    .get(i + 1)
                    .map(|s| s.saturating_sub(1))
                    .unwrap_or(total);
                if end < start {
                    continue;
                }
                let keep: Vec<u32> = (start..=end).collect();
                parts += 1;
                let out_stem = format!("{}_bm_{:03}_p{}-{}", stem, parts, start, end);
                let out_file = unique_file_path(output_path_or_dir, &out_stem, "pdf");
                save_page_subset(&base_doc, total, &keep, &out_file, cancel)?;
            }
            Ok(parts)
        }
    }
}

// --- Item 15: Merge PDF with per-file page ranges ---

pub fn merge_pdfs_with_ranges_cancellable(
    inputs: &[(PathBuf, String)],
    output: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<usize> {
    if inputs.is_empty() {
        bail!("Select at least one PDF file to merge.");
    }
    let all_empty = inputs.iter().all(|(_, r)| r.trim().is_empty());
    if all_empty {
        let paths: Vec<PathBuf> = inputs.iter().map(|(p, _)| p.clone()).collect();
        return merge_pdfs_cancellable(&paths, output, cancel);
    }

    check_cancel(cancel)?;
    let mut temp_files: Vec<PathBuf> = Vec::new();
    let mut resolved_inputs: Vec<PathBuf> = Vec::with_capacity(inputs.len());
    let res = (|| -> Result<usize> {
        for (idx, (path, range_expr)) in inputs.iter().enumerate() {
            check_cancel(cancel)?;
            if range_expr.trim().is_empty() {
                resolved_inputs.push(path.clone());
            } else {
                #[cfg(target_os = "android")]
                let temp_dir = output.parent().context("Missing output directory")?.to_owned();
                #[cfg(not(target_os = "android"))]
                let temp_dir = std::env::temp_dir();
                let tmp = temp_dir.join(format!(
                    "rustpdf_merge_sub_{}_{}.pdf",
                    TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed),
                    idx
                ));
                split_pdf_cancellable(path, range_expr, false, &tmp, cancel)?;
                temp_files.push(tmp.clone());
                resolved_inputs.push(tmp);
            }
        }
        merge_pdfs_cancellable(&resolved_inputs, output, cancel)
    })();

    for t in temp_files {
        let _ = fs::remove_file(t);
    }
    res
}

// --- Item 16: Parallel Batch Processing ---

#[derive(Debug, Clone)]
pub enum BatchStatus {
    Pending,
    Running,
    Done(String),
    Failed(String),
}

#[allow(dead_code)]
pub fn run_batch_parallel<W, F>(files: &[PathBuf], worker: W, on_update: F)
where
    W: Fn(&Path) -> Result<String> + Send + Sync,
    F: Fn(usize, BatchStatus) + Send + Sync,
{
    use rayon::prelude::*;
    files.par_iter().enumerate().for_each(|(idx, path)| {
        on_update(idx, BatchStatus::Running);
        match worker(path) {
            Ok(msg) => on_update(idx, BatchStatus::Done(msg)),
            Err(err) => on_update(idx, BatchStatus::Failed(err.to_string())),
        }
    });
}

/// Parallel batch runner that honors an `AtomicBool` cancellation flag.
/// Files not yet started when `cancel` is set are skipped and reported as failed("Cancelled").
pub fn run_batch_parallel_cancellable<W, F>(
    files: &[PathBuf],
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: W,
    on_update: F,
) where
    W: Fn(&Path) -> Result<String> + Send + Sync,
    F: Fn(usize, BatchStatus) + Send + Sync,
{
    use rayon::prelude::*;
    use std::sync::atomic::Ordering;
    files.par_iter().enumerate().for_each(|(idx, path)| {
        if cancel.load(Ordering::Relaxed) {
            on_update(idx, BatchStatus::Failed("Cancelled".to_string()));
            return;
        }
        on_update(idx, BatchStatus::Running);
        match worker(path) {
            Ok(msg) => {
                if cancel.load(Ordering::Relaxed) {
                    on_update(idx, BatchStatus::Failed("Cancelled".to_string()));
                } else {
                    on_update(idx, BatchStatus::Done(msg));
                }
            }
            Err(err) => on_update(idx, BatchStatus::Failed(err.to_string())),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn create_test_png(path: &Path, color: [u8; 3]) {
        let mut img = RgbImage::new(64, 64);
        for pixel in img.pixels_mut() {
            *pixel = Rgb(color);
        }
        img.save(path).unwrap();
    }

    #[test]
    fn test_parse_page_ranges() {
        assert_eq!(parse_page_ranges("1-3, 5", 10).unwrap(), vec![1, 2, 3, 5]);
        assert_eq!(parse_page_ranges("", 3).unwrap(), vec![1, 2, 3]);
        assert!(parse_page_ranges("0-2", 5).is_err());
        assert!(parse_page_ranges("4-2", 5).is_err());
        assert!(parse_page_ranges("1-6", 5).is_err());
        assert!(validate_remove_ranges("", 5).is_err());
        assert!(validate_remove_ranges("1-5", 5).is_err());
        assert_eq!(validate_remove_ranges("2,4", 5).unwrap(), vec![2, 4]);
        assert!(validate_extract_ranges("", 5).is_err());
        assert_eq!(validate_extract_ranges("1, 3", 5).unwrap(), vec![1, 3]);
    }

    #[test]
    fn test_full_pdf_pipeline() {
        let tmp = std::env::temp_dir().join("rustpdf_test_suite");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let img1 = tmp.join("a.png");
        let img2 = tmp.join("b.png");
        create_test_png(&img1, [20, 20, 20]);
        create_test_png(&img2, [220, 220, 220]);

        let pdf_a = tmp.join("a.pdf");
        let pdf_b = tmp.join("b.pdf");
        assert_eq!(
            images_to_pdf(
                &[img1.clone(), img2.clone()],
                &pdf_a,
                PageSizePreset::A4,
                16.0
            )
            .unwrap(),
            2
        );
        assert_eq!(
            images_to_pdf(&[img2], &pdf_b, PageSizePreset::FitToImage, 0.0).unwrap(),
            1
        );

        let merged = tmp.join("merged.pdf");
        assert_eq!(merge_pdfs(&[pdf_a.clone(), pdf_b], &merged).unwrap(), 3);
        let info = inspect_pdf(&merged).unwrap();
        assert_eq!(info.page_count, 3);
        assert_eq!(info.page_sizes_pt.len(), 3);

        let split_out = tmp.join("split.pdf");
        assert_eq!(split_pdf(&merged, "1, 3", false, &split_out).unwrap(), 2);
        assert_eq!(inspect_pdf(&split_out).unwrap().page_count, 2);

        let rotated = tmp.join("rotated.pdf");
        let transforms = vec![
            PageTransform {
                original_page: 2,
                rotation_delta: 90,
            },
            PageTransform {
                original_page: 1,
                rotation_delta: 180,
            },
        ];
        assert_eq!(
            transform_pages(&split_out, &rotated, &transforms).unwrap(),
            2
        );

        let compressed = tmp.join("compressed.pdf");
        let (before, after) = compress_pdf(&rotated, &compressed, CompressionLevel::High).unwrap();
        assert!(before > 0 && after > 0);

        let watermarked = tmp.join("watermarked.pdf");
        let wm_opts = WatermarkOptions {
            text: "TEST".to_string(),
            font_size: 36.0,
            angle_deg: 30.0,
            opacity: 0.3,
            add_page_numbers: true,
        };
        assert_eq!(
            add_watermark_and_numbers(&compressed, &watermarked, &wm_opts).unwrap(),
            2
        );

        let meta_out = tmp.join("meta.pdf");
        let meta = PdfMetadata {
            title: "RustPDF Test".into(),
            author: "RustPDF".into(),
            ..Default::default()
        };
        edit_metadata(&watermarked, &meta_out, &meta).unwrap();
        let meta_info = inspect_pdf(&meta_out).unwrap();
        assert_eq!(meta_info.metadata.title, "RustPDF Test");
        assert_eq!(meta_info.metadata.author, "RustPDF");

        let protected = tmp.join("protected.pdf");
        protect_pdf(&meta_out, &protected, "secret123", "owner123").unwrap();
        let unlocked = tmp.join("unlocked.pdf");
        unlock_pdf(&protected, &unlocked, "secret123").unwrap();
        let unlocked_info = inspect_pdf(&unlocked).unwrap();
        assert_eq!(
            unlocked_info.page_count, 2,
            "unlocked info: {:?}",
            unlocked_info
        );

        let extracted_dir = tmp.join("extracted");
        let img_count = extract_images_from_pdf(&unlocked, &extracted_dir).unwrap();
        assert!(img_count >= 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_all_26_tools_and_edge_cases() {
        use image::{Rgba, RgbaImage};

        let tmp = std::env::temp_dir().join("rustpdf_m1_comprehensive");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        // 1. Transparent RGBA PNG -> images_to_pdf & sign_pdf (must preserve alpha via /SMask)
        let rgba_png = tmp.join("alpha_sig.png");
        {
            let mut img = RgbaImage::new(40, 20);
            for (x, _, px) in img.enumerate_pixels_mut() {
                *px = if x < 20 {
                    Rgba([0, 0, 0, 0])
                } else {
                    Rgba([194, 94, 49, 255])
                };
            }
            img.save(&rgba_png).unwrap();
        }
        let img_pdf = tmp.join("from_alpha.pdf");
        assert_eq!(
            images_to_pdf(&[rgba_png.clone()], &img_pdf, PageSizePreset::A4, 12.0).unwrap(),
            1
        );
        // Verify /SMask was attached
        let d_img = Document::load(&img_pdf).unwrap();
        let has_smask = d_img
            .objects
            .values()
            .any(|o| o.as_stream().map(|s| s.dict.has(b"SMask")).unwrap_or(false));
        assert!(has_smask, "Transparent PNG should emit /SMask");

        // 2. Build a synthetic PDF with:
        //    - Nested /Pages tree with inherited /MediaBox [50 50 645 892], /Rotate 90, /Resources
        //    - Indirect /Font and /XObject dictionaries
        //    - AcroForm + Widget annotation with /AP /N state sub-dict (/Yes / /Off) + /AS /Yes
        let complex_pdf = tmp.join("complex.pdf");
        {
            let mut doc = Document::with_version("1.5");
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let font_dict_id = doc.add_object(dictionary! {
                "FExisting" => font_id,
            });
            let res_id = doc.add_object(dictionary! {
                "Font" => font_dict_id,
            });

            // 20x20 RGB FlateDecode image + Indexed 4x4 image
            let rgb_bytes = vec![120u8; 20 * 20 * 3];
            let mut img_stream = Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 20,
                    "Height" => 20,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                },
                rgb_bytes,
            );
            let _ = img_stream.compress();
            let img_id = doc.add_object(img_stream);

            let idx_lookup = vec![255u8, 0, 0, 0, 255, 0];
            let idx_stream = Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 4,
                    "Height" => 4,
                    "ColorSpace" => vec![
                        Object::Name(b"Indexed".to_vec()),
                        Object::Name(b"DeviceRGB".to_vec()),
                        Object::Integer(1),
                        Object::String(idx_lookup, StringFormat::Literal),
                    ],
                    "BitsPerComponent" => 8,
                },
                vec![0, 1, 0, 1, 1, 0, 1, 0, 0, 1, 0, 1, 1, 0, 1, 0],
            );
            let idx_id = doc.add_object(idx_stream);
            let xobj_dict_id = doc.add_object(dictionary! {
                "ImRgb" => img_id,
                "ImIdx" => idx_id,
            });

            let ap_yes_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.0.into(), 0.0.into(), 20.0.into(), 20.0.into()],
                },
                b"0 0 20 20 re f\n".to_vec(),
            ));
            let ap_off_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.0.into(), 0.0.into(), 20.0.into(), 20.0.into()],
                },
                b"0 0 20 20 re S\n".to_vec(),
            ));
            let ap_n_dict_id = doc.add_object(dictionary! {
                "Yes" => ap_yes_id,
                "Off" => ap_off_id,
            });
            let annot_id = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Widget",
                "Rect" => vec![100.0.into(), 100.0.into(), 120.0.into(), 120.0.into()],
                "AS" => "Yes",
                "AP" => dictionary! { "N" => ap_n_dict_id },
            });

            let c1 = doc.add_object(Stream::new(dictionary! {}, b"q 2 0 0 2 0 0 cm\n".to_vec()));
            let c2 = doc.add_object(Stream::new(
                dictionary! {},
                b"BT /FExisting 12 Tf 70 70 Td (P2) Tj ET\n".to_vec(),
            ));

            let sub_pages_id = doc.new_object_id();
            let root_pages_id = doc.new_object_id();

            let p1_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => sub_pages_id,
                "Resources" => dictionary! { "XObject" => xobj_dict_id },
                "Contents" => c1,
                "Annots" => vec![Object::Reference(annot_id)],
            });
            let p2_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => sub_pages_id,
                "Contents" => c2,
            });

            doc.objects.insert(
                sub_pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Parent" => root_pages_id,
                    "MediaBox" => vec![50.0.into(), 50.0.into(), 645.0.into(), 892.0.into()],
                    "Rotate" => 90,
                    "Resources" => res_id,
                    "Kids" => vec![Object::Reference(p1_id), Object::Reference(p2_id)],
                    "Count" => 2,
                }),
            );
            doc.objects.insert(
                root_pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(sub_pages_id)],
                    "Count" => 2,
                }),
            );
            let cat_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => root_pages_id,
                "AcroForm" => dictionary! { "Fields" => vec![Object::Reference(annot_id)] },
            });
            doc.trailer.set("Root", cat_id);
            doc.save(&complex_pdf).unwrap();
        }

        // Inspect checks inherited MediaBox [50 50 645 892] (595x842) swapped by Rotate 90 -> (842, 595)
        let c_info = inspect_pdf(&complex_pdf).unwrap();
        assert_eq!(c_info.page_count, 2);
        assert!((c_info.page_sizes_pt[0].0 - 842.0).abs() < 0.5);
        assert!((c_info.page_sizes_pt[0].1 - 595.0).abs() < 0.5);

        // 3. Watermark + PageNumbers (WinAnsi non-ASCII + preserves indirect Font/XObject + CTM isolation)
        let wm_out = tmp.join("wm.pdf");
        add_watermark_and_numbers(
            &complex_pdf,
            &wm_out,
            &WatermarkOptions {
                text: "CONFIDENTIAL — €100".to_string(),
                font_size: 28.0,
                angle_deg: 45.0,
                opacity: 0.4,
                add_page_numbers: true,
            },
        )
        .unwrap();
        let d_wm = Document::load(&wm_out).unwrap();
        let p1_wm = d_wm.get_pages()[&1];
        assert!(
            d_wm.get_page_fonts(p1_wm)
                .unwrap()
                .contains_key(b"FWm".as_slice()),
            "FWm font must exist"
        );
        // Existing XObject ImRgb must NOT be wiped!
        let res_wm = resolve_resources_chain(&d_wm, p1_wm);
        assert!(res_wm
            .get(b"XObject")
            .unwrap()
            .as_dict()
            .unwrap()
            .has(b"ImRgb"));

        // 4. Sign with transparent PNG (preserves ImRgb XObject & adds SigImg with SMask)
        let signed = tmp.join("signed.pdf");
        sign_pdf(&wm_out, &rgba_png, &signed, 1, 0.8, 0.2, 80.0).unwrap();
        let d_sig = Document::load(&signed).unwrap();
        let res_sig = resolve_resources_chain(&d_sig, d_sig.get_pages()[&1]);
        let xobj_sig = res_sig.get(b"XObject").unwrap().as_dict().unwrap();
        assert!(xobj_sig.has(b"ImRgb"));
        assert!(xobj_sig.has(b"SigImg"));

        // 5. Flatten (bakes /AP /N /Yes into page content and strips /Annots & /AcroForm)
        let flattened = tmp.join("flattened.pdf");
        flatten_pdf(&signed, &flattened).unwrap();
        let d_flat = Document::load(&flattened).unwrap();
        assert!(!d_flat.catalog().unwrap().has(b"AcroForm"));
        let p1_flat = d_flat.get_pages()[&1];
        assert!(!d_flat.get_dictionary(p1_flat).unwrap().has(b"Annots"));
        let p1_flat_content =
            String::from_utf8_lossy(&d_flat.get_page_content(p1_flat)).to_string();
        assert!(p1_flat_content.contains(&format!("FlatAnnot_{}_0", p1_flat.0)));

        // 6. PagesPerSheet (2-up, non-empty Form XObject Resources)
        let nup_out = tmp.join("nup.pdf");
        assert_eq!(pages_per_sheet(&flattened, &nup_out, 2).unwrap(), 1);
        let d_nup = Document::load(&nup_out).unwrap();
        assert_eq!(d_nup.get_pages().len(), 1);

        // 7. Overlay (multi-page overlay onto complex PDF, no ObjectId collision, prunes dead pages)
        let ov_out = tmp.join("overlay.pdf");
        assert_eq!(overlay_pdf(&complex_pdf, &wm_out, &ov_out).unwrap(), 2);
        assert_eq!(inspect_pdf(&ov_out).unwrap().page_count, 2);

        // 8. Crop & PageSize on rotated/non-zero origin PDF
        let cropped = tmp.join("cropped.pdf");
        crop_pdf(&complex_pdf, &cropped, 20.0, 10.0, 30.0, 15.0).unwrap();
        let crop_info = inspect_pdf(&cropped).unwrap();
        assert!((crop_info.page_sizes_pt[0].0 - (842.0 - 25.0)).abs() < 0.5);
        assert!((crop_info.page_sizes_pt[0].1 - (595.0 - 50.0)).abs() < 0.5);
        assert!(crop_pdf(&complex_pdf, &cropped, 400.0, 400.0, 250.0, 10.0).is_err());

        let resized = tmp.join("resized.pdf");
        resize_pdf_pages(&cropped, &resized, PageSizePreset::Letter).unwrap();
        let r_info = inspect_pdf(&resized).unwrap();
        assert!((r_info.page_sizes_pt[0].0 - 612.0).abs() < 0.5);
        assert!((r_info.page_sizes_pt[0].1 - 792.0).abs() < 0.5);

        // 9. Organize duplicate page + SortPages + Rotate + RemovePages + Split burst
        let org_out = tmp.join("org.pdf");
        transform_pages(
            &complex_pdf,
            &org_out,
            &[
                PageTransform {
                    original_page: 1,
                    rotation_delta: 0,
                },
                PageTransform {
                    original_page: 1,
                    rotation_delta: 90,
                },
                PageTransform {
                    original_page: 2,
                    rotation_delta: 180,
                },
            ],
        )
        .unwrap();
        let org_info = inspect_pdf(&org_out).unwrap();
        assert_eq!(org_info.page_count, 3);
        // Page 1 rotated 0 delta stays 90 deg -> (842, 595); page 2 (dup of 1) +90 -> 180 deg -> (595, 842)
        assert!((org_info.page_sizes_pt[0].0 - 842.0).abs() < 0.5);
        assert!((org_info.page_sizes_pt[1].0 - 595.0).abs() < 0.5);

        let sorted = tmp.join("sorted.pdf");
        sort_pages_mode(&org_out, &sorted, SortMode::Reverse).unwrap();
        assert_eq!(inspect_pdf(&sorted).unwrap().page_count, 3);

        let rot_bulk = tmp.join("rot_bulk.pdf");
        assert_eq!(rotate_pages_bulk(&sorted, &rot_bulk, "1,3", 90).unwrap(), 2);

        let rem_out = tmp.join("removed.pdf");
        assert_eq!(remove_pages(&rot_bulk, &rem_out, "2").unwrap(), 1);
        assert_eq!(inspect_pdf(&rem_out).unwrap().page_count, 2);

        let burst_dir = tmp.join("burst");
        assert_eq!(split_pdf(&rem_out, "", true, &burst_dir).unwrap(), 2);
        // Second burst into same dir must not overwrite existing files
        assert_eq!(split_pdf(&rem_out, "", true, &burst_dir).unwrap(), 2);
        assert_eq!(fs::read_dir(&burst_dir).unwrap().count(), 4);

        // 10. Merge preserves page order even with reversed ObjectIds
        let m1 = tmp.join("m1.pdf");
        let m2 = tmp.join("m2.pdf");
        images_to_pdf(&[rgba_png.clone()], &m1, PageSizePreset::A4, 0.0).unwrap();
        images_to_pdf(&[rgba_png.clone()], &m2, PageSizePreset::Letter, 0.0).unwrap();
        let m_out = tmp.join("merged_order.pdf");
        merge_pdfs(&[m1.clone(), m2.clone()], &m_out).unwrap();
        let m_info = inspect_pdf(&m_out).unwrap();
        assert!((m_info.page_sizes_pt[0].0 - 595.28).abs() < 0.5);
        assert!((m_info.page_sizes_pt[1].0 - 612.0).abs() < 0.5);

        // 11. ExtractImages (RGB + Indexed + skips /SMask standalone)
        let ex_dir = tmp.join("ex_imgs");
        let ex_count = extract_images_from_pdf(&complex_pdf, &ex_dir).unwrap();
        assert_eq!(ex_count, 2);

        // 12. Metadata (Unicode UTF-16BE) + Bookmarks (Unicode UTF-16BE) + RemoveMetadata
        let meta_pdf = tmp.join("meta_u.pdf");
        edit_metadata(
            &m_out,
            &meta_pdf,
            &PdfMetadata {
                title: "Résumé — 测试 €".into(),
                author: "Ångström".into(),
                subject: "Subj".into(),
                keywords: "k1, k2".into(),
                creator: "Creator".into(),
                producer: "Producer".into(),
            },
        )
        .unwrap();
        let mi = inspect_pdf(&meta_pdf).unwrap();
        assert_eq!(mi.metadata.title, "Résumé — 测试 €");
        assert_eq!(mi.metadata.author, "Ångström");

        let bm_pdf = tmp.join("bm.pdf");
        edit_bookmarks(
            &meta_pdf,
            &bm_pdf,
            &[("Intro — 序章".into(), 1), ("Page Two".into(), 2)],
        )
        .unwrap();
        let bi = inspect_pdf(&bm_pdf).unwrap();
        assert_eq!(
            flatten_bookmarks(&bi.bookmarks),
            vec![("Intro — 序章".to_string(), 1), ("Page Two".to_string(), 2)]
        );
        assert!(edit_bookmarks(&meta_pdf, &bm_pdf, &[("Bad".into(), 99)]).is_err());

        let clean_pdf = tmp.join("clean.pdf");
        remove_metadata(&bm_pdf, &clean_pdf).unwrap();
        assert!(inspect_pdf(&clean_pdf).unwrap().metadata.title.is_empty());

        // 13. WebOptimize + Compare + Repair + Atomic in-place overwrite
        let web_pdf = tmp.join("web.pdf");
        let (wb, wa) = web_optimize_pdf(&complex_pdf, &web_pdf).unwrap();
        assert!(wb > 0 && wa > 0);
        let cmp = compare_pdfs(&complex_pdf, &meta_pdf).unwrap();
        assert!(cmp.differences.len() >= 2);

        // In-place atomic overwrite
        let inplace = tmp.join("inplace.pdf");
        fs::copy(&bm_pdf, &inplace).unwrap();
        rotate_pages_bulk(&inplace, &inplace, "1", 90).unwrap();
        assert_eq!(inspect_pdf(&inplace).unwrap().page_count, 2);

        // Repair damaged xref
        let damaged = tmp.join("damaged.pdf");
        let mut raw_bytes = fs::read(&bm_pdf).unwrap();
        if let Some(pos) = raw_bytes.windows(4).rposition(|w| w == b"xref") {
            raw_bytes[pos + 5] = b'X';
        }
        fs::write(&damaged, &raw_bytes).unwrap();
        let repaired = tmp.join("repaired.pdf");
        assert_eq!(repair_pdf(&damaged, &repaired).unwrap(), 2);

        // 14. Encryption guard + Protect/Unlock + CancelFlag
        let enc_pdf = tmp.join("enc.pdf");
        protect_pdf(&bm_pdf, &enc_pdf, "pass123", "own123").unwrap();
        assert!(protect_pdf(&enc_pdf, &tmp.join("enc2.pdf"), "a", "b").is_err());
        assert!(compress_pdf(&enc_pdf, &tmp.join("c_enc.pdf"), CompressionLevel::Low).is_err());
        assert!(unlock_pdf(&enc_pdf, &tmp.join("bad_unlock.pdf"), "wrong").is_err());
        let unl_pdf = tmp.join("unl.pdf");
        unlock_pdf(&enc_pdf, &unl_pdf, "pass123").unwrap();
        assert!(!inspect_pdf(&unl_pdf).unwrap().is_encrypted);

        let cancel = Arc::new(AtomicBool::new(true));
        let sentinel = tmp.join("should_not_change.pdf");
        fs::write(&sentinel, b"ORIGINAL").unwrap();
        assert!(
            compress_pdf_cancellable(&bm_pdf, &sentinel, CompressionLevel::Low, Some(&cancel))
                .is_err()
        );
        assert_eq!(fs::read(&sentinel).unwrap(), b"ORIGINAL");

        // 15. Real-world UHV-II_Lab_Test_Reports.pdf check if present in parent dir
        let sample = Path::new("..").join("UHV-II_Lab_Test_Reports.pdf");
        if sample.exists() {
            let s_info = inspect_pdf(&sample).unwrap();
            assert_eq!(s_info.page_count, 11);

            let sample_ex = tmp.join("sample_ex");
            let n_ex = extract_images_from_pdf(&sample, &sample_ex).unwrap();
            assert_eq!(
                n_ex, 11,
                "Expected 11 RGB images (CCITTFaxDecode SMasks skipped)"
            );

            let s_prot = tmp.join("sample_prot.pdf");
            protect_pdf(&sample, &s_prot, "u123", "o123").unwrap();
            let prot_size = fs::metadata(&s_prot).unwrap().len();
            assert!(
                prot_size < s_info.file_size_bytes * 2,
                "protect_pdf bloated sample to {} bytes",
                prot_size
            );
            let s_unl = tmp.join("sample_unl.pdf");
            unlock_pdf(&s_prot, &s_unl, "u123").unwrap();
            assert_eq!(inspect_pdf(&s_unl).unwrap().page_count, 11);

            let s_comp_med = tmp.join("sample_med.pdf");
            let (sb, sa_med) =
                compress_pdf(&sample, &s_comp_med, CompressionLevel::Medium).unwrap();
            assert!(
                sa_med < sb,
                "Medium compression should shrink sample ({} -> {})",
                sb,
                sa_med
            );
        }

        let _ = fs::remove_dir_all(&tmp);
    }
}
