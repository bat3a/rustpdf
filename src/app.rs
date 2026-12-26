use crate::icons::LibraryIcon;
use crate::icons::{self, IconKind, UiIcon};
use crate::pdf_engine::{self, Bookmark, CancelFlag, CompressionLevel, PageSizePreset, PageTransform, PdfCompareReport, PdfInfo, PdfMetadata, SortMode};
use crate::theme::{self, SP_12, SP_16, SP_24, SP_28, SP_32, SP_4, SP_8};
use crate::ui_kit::{self, ToastKind};
use egui::{
    Align, Color32, CornerRadius, Frame, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Vec2,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Instant, SystemTime};

const LAZY_CACHE_LIMIT: usize = 120;
const LAZY_MAX_INFLIGHT: usize = 4;

/// Flatten a tree of Bookmarks into a flat list of (title, page) tuples for editing.
fn flatten_bookmarks(bookmarks: &[Bookmark]) -> Vec<(String, u32)> {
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

/// Move either one page or the whole selected group to the hovered tile.
/// Returns the new index of the first moved page, or `None` when the drop is a no-op.
fn reorder_organize_pages(
    pages: &mut Vec<PageTransform>,
    selected: &mut HashSet<usize>,
    dragged: usize,
    target: usize,
) -> Option<usize> {
    if dragged >= pages.len() || target >= pages.len() || dragged == target {
        return None;
    }
    let mut moving: Vec<usize> = if selected.contains(&dragged) {
        selected
            .iter()
            .copied()
            .filter(|&idx| idx < pages.len())
            .collect()
    } else {
        vec![dragged]
    };
    if moving.is_empty() {
        moving.push(dragged);
    }
    moving.sort_unstable();
    if moving.contains(&target) {
        return None;
    }
    let removed_before_target = moving.iter().filter(|&&idx| idx < target).count();
    let insert_at = if target > dragged {
        target - removed_before_target + 1
    } else {
        target - removed_before_target
    };
    let moved_items: Vec<PageTransform> = moving.iter().map(|&idx| pages[idx].clone()).collect();
    for &idx in moving.iter().rev() {
        pages.remove(idx);
    }
    let insert_at = insert_at.min(pages.len());
    for (offset, item) in moved_items.into_iter().enumerate() {
        pages.insert(insert_at + offset, item);
    }
    selected.clear();
    for offset in 0..moving.len() {
        selected.insert(insert_at + offset);
    }
    Some(insert_at)
}

#[derive(Debug, Clone)]
struct CachedFileMeta {
    exists: bool,
    size_bytes: u64,
    page_count: Option<usize>,
    #[allow(dead_code)]
    modified: Option<SystemTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClearQueueKind {
    Merge,
    Batch,
    ImagesToPdf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tool {
    Home,
    View,
    Organize,
    Merge,
    Split,
    Compress,
    Protect,
    Unlock,
    Rotate,
    RemovePages,
    ExtractPages,
    SortPages,
    ImagesToPdf,
    ExtractImages,
    Watermark,
    PageNumbers,
    Overlay,
    Sign,
    Crop,
    PagesPerSheet,
    PageSize,
    Flatten,
    RemoveMetadata,
    EditMetadata,
    Bookmarks,
    Repair,
    Compare,
    WebOptimize,
    PdfToImages,
    PdfToText,
    Redact,
    Batch,
    Settings,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum HomeFilter {
    All,
    Favorites,
    Recent,
    Category(Category),
}

#[derive(Debug, Clone)]
enum StatusMessage {
    Idle,
    Info(String),
    Success(String),
    Error(String),
}

enum ProcessingOutcome {
    Message(Result<String, String>),
    Compare(Result<PdfCompareReport, String>),
}

struct ProcessingTask {
    label: String,
    started_at: Instant,
    rx: mpsc::Receiver<ProcessingOutcome>,
    cancel: CancelFlag,
    cancelling: bool,
    output_path: Option<PathBuf>,
}

type ThumbKey = (PathBuf, Option<SystemTime>);

enum DialogTarget {
    SinglePdf,
    MergeAdd,
    ImagesAdd,
    SecondPdf,
    SignImage,
    SaveSplit,
    BurstDir,
    SaveMerge,
    SaveCompress,
    SaveOrganize(u64),
    SaveOriginal(u64),
    SaveRotate,
    SaveRemove,
    SaveExtract,
    SaveSort,
    SaveImagesToPdf,
    ExtractImagesDir,
    SaveWatermark,
    SavePageNumbers,
    SaveOverlay,
    SaveSign,
    SaveCrop,
    SaveNup,
    SavePageSize,
    SaveFlatten,
    SaveRemoveMeta,
    SaveEditMeta,
    SaveBookmarks,
    SaveProtect,
    SaveUnlock,
    SaveRepair,
    SaveWebOpt,
    WatermarkImage,
    PdfToImagesDir,
    SavePdfToText,
    SaveRedact,
    SaveSelectedPdf,
    SelectedImagesPngDir,
    SelectedImagesJpgDir,
    SaveSelectedText,
    SplitOutDir,
    BatchAdd,
    BatchOutDir,
    DefaultOutputDir,
}

enum DialogResult {
    File(DialogTarget, Option<PathBuf>),
    Files(DialogTarget, Option<Vec<PathBuf>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectedExportAction {
    Pdf,
    PngImages,
    JpgImages,
    Text,
}

struct InspectTask {
    request_id: u64,
    path: PathBuf,
    rx: mpsc::Receiver<Result<PdfInfo, String>>,
}

struct PreviewTask {
    request_id: u64,
    rx: mpsc::Receiver<Result<crate::pdf_preview::PreviewBundle, String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Category {
    Organize,
    Convert,
    Security,
    Optimize,
}

impl Category {
    fn title(self) -> &'static str {
        match self {
            Category::Organize => "Organize & Split",
            Category::Convert => "Convert & Create",
            Category::Security => "Security & Sign",
            Category::Optimize => "Optimize & Edit",
        }
    }

    fn style(self, dark: bool) -> (LibraryIcon, Color32) {
        let (icon, color) = match self {
            Self::Organize => (LibraryIcon::Organize, Color32::from_rgb(96, 76, 210)),
            Self::Convert => (LibraryIcon::Convert, Color32::from_rgb(11, 128, 116)),
            Self::Optimize => (LibraryIcon::Optimize, Color32::from_rgb(190, 88, 29)),
            Self::Security => (LibraryIcon::Security, Color32::from_rgb(43, 103, 192)),
        };
        (
            icon,
            if dark {
                ui_kit::lerp_color(color, Color32::WHITE, 0.42)
            } else {
                color
            },
        )
    }

    fn key(self) -> &'static str {
        match self {
            Self::Organize => "Organize",
            Self::Convert => "Convert",
            Self::Optimize => "Optimize",
            Self::Security => "Security",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "organize" => Some(Self::Organize),
            "convert" => Some(Self::Convert),
            "optimize" => Some(Self::Optimize),
            "security" => Some(Self::Security),
            _ => None,
        }
    }
}

struct ToolCardMeta {
    tool: Tool,
    cat: Category,
    icon: IconKind,
    title: &'static str,
    desc: &'static str,
    #[allow(dead_code)]
    badge: Option<&'static str>,
}

const ALL_TOOLS: &[ToolCardMeta] = &[
    // Organize & Split
    ToolCardMeta {
        tool: Tool::View,
        cat: Category::Organize,
        icon: IconKind::View,
        title: "View PDF",
        desc: "Read PDFs with continuous scroll",
        badge: Some("New"),
    },
    ToolCardMeta {
        tool: Tool::Organize,
        cat: Category::Organize,
        icon: IconKind::Organize,
        title: "Organize PDFs",
        desc: "Reorder, rotate & delete pages",
        badge: Some("Popular"),
    },
    ToolCardMeta {
        tool: Tool::Merge,
        cat: Category::Organize,
        icon: IconKind::Merge,
        title: "Merge PDF",
        desc: "Combine multiple PDFs into one",
        badge: Some("Fast"),
    },
    ToolCardMeta {
        tool: Tool::Split,
        cat: Category::Organize,
        icon: IconKind::Split,
        title: "Split PDF",
        desc: "Split by range or burst pages",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::ExtractPages,
        cat: Category::Organize,
        icon: IconKind::Extract,
        title: "Extract PDF Pages",
        desc: "Save selected pages as new PDF",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::RemovePages,
        cat: Category::Organize,
        icon: IconKind::Remove,
        title: "Remove PDF Pages",
        desc: "Delete specific page ranges",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::SortPages,
        cat: Category::Organize,
        icon: IconKind::Sort,
        title: "Sort PDF Pages",
        desc: "Reverse, odd-first, or even-first",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::Rotate,
        cat: Category::Organize,
        icon: IconKind::Rotate,
        title: "Rotate PDF Pages",
        desc: "Rotate all or selected pages",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::PagesPerSheet,
        cat: Category::Organize,
        icon: IconKind::PagesPerSheet,
        title: "Pages per Sheet",
        desc: "2-up or 4-up N-up sheet layout",
        badge: None,
    },
    // Convert & Create
    ToolCardMeta {
        tool: Tool::ImagesToPdf,
        cat: Category::Convert,
        icon: IconKind::ImagesToPdf,
        title: "Images to PDF",
        desc: "Bundle PNG, JPG & WebP to PDF",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::ExtractImages,
        cat: Category::Convert,
        icon: IconKind::ExtractImages,
        title: "Extract PDF Images",
        desc: "Export embedded images to folder",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::PdfToImages,
        cat: Category::Convert,
        icon: IconKind::PdfToImages,
        title: "PDF to Images",
        desc: "Render pages to PNG or JPG",
        badge: Some("New"),
    },
    ToolCardMeta {
        tool: Tool::PdfToText,
        cat: Category::Convert,
        icon: IconKind::PdfToText,
        title: "PDF to Text",
        desc: "Extract readable text to .txt",
        badge: Some("New"),
    },
    ToolCardMeta {
        tool: Tool::Watermark,
        cat: Category::Convert,
        icon: IconKind::Watermark,
        title: "Add Watermark",
        desc: "Text or image watermark & tiling",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::PageNumbers,
        cat: Category::Convert,
        icon: IconKind::PageNumbers,
        title: "Add Page Numbers",
        desc: "Stamp 'Page X / Y' footers",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::Overlay,
        cat: Category::Convert,
        icon: IconKind::Overlay,
        title: "PDF Overlay",
        desc: "Stamp letterhead or background PDF",
        badge: None,
    },
    // Security & Sign
    ToolCardMeta {
        tool: Tool::Sign,
        cat: Category::Security,
        icon: IconKind::Sign,
        title: "Sign PDF",
        desc: "Place signature image onto a page",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::Protect,
        cat: Category::Security,
        icon: IconKind::Protect,
        title: "Protect PDF",
        desc: "Encrypt PDF with a password",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::Unlock,
        cat: Category::Security,
        icon: IconKind::Unlock,
        title: "Unlock PDF",
        desc: "Remove password protection",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::Redact,
        cat: Category::Security,
        icon: IconKind::Redact,
        title: "Redact PDF",
        desc: "Permanently remove sensitive areas",
        badge: Some("New"),
    },
    ToolCardMeta {
        tool: Tool::Flatten,
        cat: Category::Security,
        icon: IconKind::Flatten,
        title: "Flatten PDF",
        desc: "Strip forms and annotations",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::RemoveMetadata,
        cat: Category::Security,
        icon: IconKind::RemoveMeta,
        title: "Remove Metadata",
        desc: "Wipe Author, Info & XMP tags",
        badge: None,
    },
    // Optimize & Edit
    ToolCardMeta {
        tool: Tool::Compress,
        cat: Category::Optimize,
        icon: IconKind::Compress,
        title: "Compress PDF",
        desc: "Shrink file size offline",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::WebOptimize,
        cat: Category::Optimize,
        icon: IconKind::WebOptimize,
        title: "Web Optimize PDF",
        desc: "Compress streams for fast web",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::Crop,
        cat: Category::Optimize,
        icon: IconKind::Crop,
        title: "Crop PDF",
        desc: "Trim page margins cleanly",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::Repair,
        cat: Category::Optimize,
        icon: IconKind::Repair,
        title: "Repair PDF",
        desc: "Rebuild & prune broken PDFs",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::Compare,
        cat: Category::Optimize,
        icon: IconKind::Compare,
        title: "Compare PDFs",
        desc: "Diff pages, size & metadata",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::EditMetadata,
        cat: Category::Optimize,
        icon: IconKind::EditMeta,
        title: "Edit Metadata",
        desc: "Update Title, Author & Keywords",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::Bookmarks,
        cat: Category::Optimize,
        icon: IconKind::Bookmarks,
        title: "Edit Bookmarks",
        desc: "Add or replace outline bookmarks",
        badge: None,
    },
    ToolCardMeta {
        tool: Tool::PageSize,
        cat: Category::Optimize,
        icon: IconKind::PageSize,
        title: "Change Page Size",
        desc: "Scale pages to A4 or Letter",
        badge: None,
    },
];

pub struct RustPdfApp {
    #[cfg(windows)]
    notices: crate::notices::Notices,
    active_tool: Tool,
    history_back: Vec<Tool>,
    history_forward: Vec<Tool>,
    recent_tools: Vec<Tool>,
    favorites: HashSet<Tool>,
    expanded_categories: HashSet<Category>,
    favorites_expanded: bool,
    recent_expanded: bool,
    search_query: String,
    home_filter: HomeFilter,
    status: StatusMessage,

    processing: Option<ProcessingTask>,
    pending_dialog: Option<mpsc::Receiver<DialogResult>>,
    pending_inspect: Option<InspectTask>,
    pending_preview: Option<PreviewTask>,
    next_request_id: u64,
    active_doc_request_id: u64,
    viewer_synced_request_id: u64,
    preview_textures: Vec<egui::TextureHandle>,
    preview_total_pages: usize,
    preview_page_idx: usize,
    preview_error: Option<String>,
    preview_zoom: f32,
    lazy_preview_cache: HashMap<(u64, usize, u32), egui::TextureHandle>,
    lazy_preview_order: VecDeque<(u64, usize, u32)>,
    lazy_errors: HashMap<(u64, usize, u32), String>,
    lazy_preview_pending: HashSet<(u64, usize, u32)>,
    lazy_preview_tx: mpsc::Sender<((u64, usize, u32), Result<crate::pdf_preview::RenderedPage, String>)>,
    lazy_preview_rx: mpsc::Receiver<((u64, usize, u32), Result<crate::pdf_preview::RenderedPage, String>)>,
    file_meta_cache: HashMap<PathBuf, CachedFileMeta>,
    file_meta_pending: HashSet<PathBuf>,
    file_meta_tx: mpsc::Sender<(PathBuf, CachedFileMeta)>,
    file_meta_rx: mpsc::Receiver<(PathBuf, CachedFileMeta)>,
    pending_overwrite: Option<DialogResult>,
    pending_clear_queue: Option<ClearQueueKind>,
    last_window_size: Option<[f32; 2]>,
    window_size_dirty_at: Option<Instant>,
    last_output_path: Option<PathBuf>,
    last_used_dir: Option<PathBuf>,
    password_prompt_path: Option<PathBuf>,
    password_prompt_input: String,
    password_prompt_show: bool,
    password_prompt_error: Option<String>,
    thumb_cache: std::collections::HashMap<ThumbKey, egui::TextureHandle>,
    thumb_pending: HashSet<ThumbKey>,
    thumb_tx: mpsc::Sender<(ThumbKey, Option<crate::pdf_preview::RenderedPage>)>,
    thumb_rx: mpsc::Receiver<(ThumbKey, Option<crate::pdf_preview::RenderedPage>)>,

    // Shared single-file / multi-file inputs
    single_pdf: Option<PathBuf>,
    single_info: Option<PdfInfo>,
    merge_files: Vec<PathBuf>,
    merge_ranges: Vec<String>,
    merge_page_counts: std::collections::HashMap<PathBuf, usize>,
    merge_drag_idx: Option<usize>,

    // Split / Extract / Remove / Rotate
    page_ranges: String,
    split_burst_all: bool,
    split_mode_idx: usize, // 0=Ranges, 1=Burst, 2=EveryN, 3=BySize, 4=ByBookmarks
    split_every_n: u32,
    split_size_kb: u64,
    bulk_rotate_deg: i32,

    // Compress
    compress_level: CompressionLevel,
    compress_use_custom: bool,
    compress_quality: u8,
    compress_target_kb_enabled: bool,
    compress_target_kb: u64,
    compress_max_dim: u32,
    compress_strip_meta: bool,

    // PDF to Images
    pdf2img_format: pdf_engine::ImageExportFormat,
    pdf2img_dpi: u32,

    // Redact PDF
    redact_rects: Vec<pdf_engine::RedactionRect>,
    redact_drag_start: Option<(u32, Pos2)>,

    // Batch workspace (Compress, Rotate, Unlock, RemoveMetadata, Watermark)
    batch_tool: Tool,
    batch_files: Vec<PathBuf>,
    batch_statuses: Vec<pdf_engine::BatchStatus>,
    batch_rx: Option<mpsc::Receiver<(usize, pdf_engine::BatchStatus)>>,
    batch_running: bool,
    batch_cancel: Option<CancelFlag>,
    batch_cancelling: bool,
    batch_out_dir: Option<PathBuf>,
    compress_est_cache: Option<(PathBuf, u8, u64)>,

    // Organize
    organize_pages: Vec<PageTransform>,
    organize_undo: Vec<Vec<PageTransform>>,
    organize_redo: Vec<Vec<PageTransform>>,
    organize_selected: HashSet<usize>,
    organize_last_anchor: Option<usize>,
    organize_drag_idx: Option<usize>,

    // Sort
    sort_mode: SortMode,

    // Images -> PDF
    img2pdf_files: Vec<PathBuf>,
    img2pdf_preset: PageSizePreset,
    img2pdf_margin: f32,

    // Watermark & Page Numbers
    wm_text: String,
    wm_image: Option<PathBuf>,
    wm_font_size: f32,
    wm_angle: f32,
    wm_opacity: f32,
    wm_color: [f32; 3],
    wm_position: pdf_engine::WatermarkPosition,
    wm_range: String,
    wm_image_scale: f32,

    pn_position: pdf_engine::PageNumberPosition,
    pn_format: pdf_engine::PageNumberFormat,
    pn_start: u32,
    pn_font_size: f32,
    pn_margin: f32,
    pn_range: String,

    // Overlay & Compare
    second_pdf: Option<PathBuf>,
    compare_report: Option<PdfCompareReport>,

    // Sign PDF
    sig_image: Option<PathBuf>,
    sig_aspect: Option<f32>,
    sig_page: u32,
    sig_x_pct: f32,
    sig_y_pct: f32,
    sig_width_pt: f32,

    // Crop
    crop_top: f32,
    crop_right: f32,
    crop_bottom: f32,
    crop_left: f32,

    // Pages per sheet & Page size
    n_up: u8,
    target_page_size: PageSizePreset,

    // Security
    sec_user_pw: String,
    sec_user_pw_confirm: String,
    sec_owner_pw: String,
    sec_unlock_pw: String,
    sec_show_pw: bool,
    sec_allow_print: bool,
    sec_allow_copy: bool,
    sec_allow_edit: bool,

    // Metadata
    meta_edit: PdfMetadata,

    // Bookmarks
    bookmarks: Vec<(String, u32)>,
    new_bm_title: String,
    new_bm_page: u32,

    // Phase 3: Persistence, Settings, Shortcuts, Errors
    config: crate::config::AppConfig,
    show_shortcuts: bool,
    last_error_raw: Option<String>,
    viewer: crate::viewer::ViewerState,
    hotkey_guard: Option<crate::windows_integration::GlobalHotkeyGuard>,
    hotkey_rx: Option<mpsc::Receiver<()>>,
    hotkey_status: Option<String>,
    pdf_assoc_registered: bool,
    pdf_assoc_message: Option<String>,
}

impl Default for RustPdfApp {
    fn default() -> Self {
        let mut favorites = HashSet::new();
        favorites.insert(Tool::Merge);
        favorites.insert(Tool::Compress);
        favorites.insert(Tool::Split);
        favorites.insert(Tool::ImagesToPdf);

        let mut expanded_categories = HashSet::new();
        expanded_categories.insert(Category::Organize);

        let (thumb_tx, thumb_rx) = mpsc::channel();
        let (lazy_preview_tx, lazy_preview_rx) = mpsc::channel();
        let (file_meta_tx, file_meta_rx) = mpsc::channel();
        Self {
            #[cfg(windows)]
            notices: Default::default(),
            active_tool: Tool::Home,
            history_back: Vec::new(),
            history_forward: Vec::new(),
            recent_tools: Vec::new(),
            favorites,
            expanded_categories,
            favorites_expanded: false,
            recent_expanded: false,
            search_query: String::new(),
            home_filter: HomeFilter::All,
            status: StatusMessage::Idle,
            processing: None,
            pending_dialog: None,
            pending_inspect: None,
            pending_preview: None,
            next_request_id: 0,
            active_doc_request_id: 0,
            viewer_synced_request_id: 0,
            preview_textures: Vec::new(),
            preview_total_pages: 0,
            preview_page_idx: 0,
            preview_error: None,
            preview_zoom: 1.0,
            lazy_preview_cache: HashMap::new(),
            lazy_preview_order: VecDeque::new(),
            lazy_errors: HashMap::new(),
            lazy_preview_pending: HashSet::new(),
            lazy_preview_tx,
            lazy_preview_rx,
            file_meta_cache: HashMap::new(),
            file_meta_pending: HashSet::new(),
            file_meta_tx,
            file_meta_rx,
            pending_overwrite: None,
            pending_clear_queue: None,
            last_window_size: None,
            window_size_dirty_at: None,
            last_output_path: None,
            last_used_dir: None,
            password_prompt_path: None,
            password_prompt_input: String::new(),
            password_prompt_show: false,
            password_prompt_error: None,
            thumb_cache: std::collections::HashMap::new(),
            thumb_pending: HashSet::new(),
            thumb_tx,
            thumb_rx,
            single_pdf: None,
            single_info: None,
            merge_files: Vec::new(),
            merge_ranges: Vec::new(),
            merge_page_counts: std::collections::HashMap::new(),
            merge_drag_idx: None,
            page_ranges: String::new(),
            split_burst_all: false,
            split_mode_idx: 0,
            split_every_n: 2,
            split_size_kb: 1024,
            bulk_rotate_deg: 90,
            compress_level: CompressionLevel::Medium,
            compress_use_custom: false,
            compress_quality: 75,
            compress_target_kb_enabled: false,
            compress_target_kb: 500,
            compress_max_dim: 1600,
            compress_strip_meta: false,
            pdf2img_format: pdf_engine::ImageExportFormat::Png,
            pdf2img_dpi: 150,
            redact_rects: Vec::new(),
            redact_drag_start: None,
            batch_tool: Tool::Compress,
            batch_files: Vec::new(),
            batch_statuses: Vec::new(),
            batch_rx: None,
            batch_running: false,
            batch_cancel: None,
            batch_cancelling: false,
            batch_out_dir: None,
            compress_est_cache: None,
            organize_pages: Vec::new(),
            organize_undo: Vec::new(),
            organize_redo: Vec::new(),
            organize_selected: HashSet::new(),
            organize_last_anchor: None,
            organize_drag_idx: None,
            sort_mode: SortMode::Reverse,
            img2pdf_files: Vec::new(),
            img2pdf_preset: PageSizePreset::A4,
            img2pdf_margin: 24.0,
            wm_text: "CONFIDENTIAL".to_string(),
            wm_image: None,
            wm_font_size: 48.0,
            wm_angle: 35.0,
            wm_opacity: 0.25,
            wm_color: [0.45, 0.45, 0.45],
            wm_position: pdf_engine::WatermarkPosition::Center,
            wm_range: String::new(),
            wm_image_scale: 0.28,
            pn_position: pdf_engine::PageNumberPosition::BottomCenter,
            pn_format: pdf_engine::PageNumberFormat::OfTotal,
            pn_start: 1,
            pn_font_size: 10.0,
            pn_margin: 22.0,
            pn_range: String::new(),
            second_pdf: None,
            compare_report: None,
            sig_image: None,
            sig_aspect: None,
            sig_page: 1,
            sig_x_pct: 0.72,
            sig_y_pct: 0.14,
            sig_width_pt: 140.0,
            crop_top: 20.0,
            crop_right: 20.0,
            crop_bottom: 20.0,
            crop_left: 20.0,
            n_up: 2,
            target_page_size: PageSizePreset::A4,
            sec_user_pw: String::new(),
            sec_user_pw_confirm: String::new(),
            sec_owner_pw: String::new(),
            sec_unlock_pw: String::new(),
            sec_show_pw: false,
            sec_allow_print: true,
            sec_allow_copy: true,
            sec_allow_edit: false,
            meta_edit: PdfMetadata::default(),
            bookmarks: vec![("Cover".to_string(), 1)],
            new_bm_title: String::new(),
            new_bm_page: 1,
            config: crate::config::AppConfig::default(),
            show_shortcuts: false,
            last_error_raw: None,
            viewer: crate::viewer::ViewerState::default(),
            hotkey_guard: None,
            hotkey_rx: None,
            hotkey_status: None,
            pdf_assoc_registered: false,
            pdf_assoc_message: None,
        }
    }
}

enum SidebarIconKind {
    Library(LibraryIcon),
    Ui(UiIcon),
    Tool(IconKind),
}

fn paint_sidebar_icon(
    painter: &egui::Painter,
    center: Pos2,
    kind: SidebarIconKind,
    size: f32,
    color: Color32,
) {
    match kind {
        SidebarIconKind::Library(icon) => icons::paint_library(painter, center, icon, size, color),
        SidebarIconKind::Ui(icon) => icons::paint_ui_icon(
            painter,
            Rect::from_center_size(center, Vec2::splat(size)),
            icon,
            color,
        ),
        SidebarIconKind::Tool(icon) => icons::paint_icon_mono(
            painter,
            Rect::from_center_size(center, Vec2::splat(size)),
            icon,
            color,
        ),
    }
}

fn sidebar_row(
    ui: &mut egui::Ui,
    active: bool,
    label: &str,
    count: Option<usize>,
    icon: SidebarIconKind,
    tint: Option<Color32>,
    height: f32,
    indent: f32,
    font: egui::FontId,
) -> egui::Response {
    let t = theme::tokens(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
    let color = tint.unwrap_or(t.accent);
    let selected = ui_kit::lerp_color(t.bg_sidebar, color, if t.dark { 0.19 } else { 0.10 });
    let main = height >= 36.0;
    let label_x = rect.left() + indent + if main { 40.0 } else { 29.0 };
    let icon_center = rect.left_center() + Vec2::new(indent + if main { 19.0 } else { 14.0 }, 0.0);
    let label_right = if count.is_some() { rect.right() - 42.0 } else { rect.right() - 12.0 };
    let shown = ui_kit::ellipsize_px(ui, label, &font, (label_right - label_x).max(20.0));
    let painter = ui.painter();
    if active || resp.hovered() {
        painter.rect_filled(rect, 9, if active { selected } else { t.surface_subtle });
    }
    if resp.has_focus() {
        painter.rect_stroke(rect, 9, t.focus_ring(), StrokeKind::Inside);
    }
    if main && tint.is_some() && !active {
        painter.rect_filled(
            Rect::from_center_size(icon_center, Vec2::splat(27.0)),
            7,
            selected,
        );
    }
    let icon_color = if active || tint.is_some() {
        color
    } else {
        t.text_secondary
    };
    paint_sidebar_icon(
        painter,
        icon_center,
        icon,
        if main { 18.0 } else { 15.0 },
        icon_color,
    );
    painter.text(
        Pos2::new(label_x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        shown,
        font,
        if active { color } else { t.text_primary },
    );
    if let Some(n) = count {
        let badge = Rect::from_center_size(
            Pos2::new(rect.right() - 18.0, rect.center().y),
            Vec2::new(23.0, 19.0),
        );
        painter.rect_filled(badge, 7, if active { t.surface } else { t.surface_subtle });
        painter.text(
            badge.center(),
            egui::Align2::CENTER_CENTER,
            n.to_string(),
            theme::font_micro(),
            if active { color } else { t.text_secondary },
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn paint_sidebar_expand_details(ui: &egui::Ui, rect: Rect, count: usize, expanded: bool) {
    let t = theme::tokens(ui.ctx());
    ui.painter().text(
        Pos2::new(rect.right() - 30.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        count.to_string(),
        theme::font_micro(),
        t.text_muted,
    );
    let chev = Rect::from_center_size(
        Pos2::new(rect.right() - 13.0, rect.center().y),
        Vec2::splat(15.0),
    );
    icons::paint_ui_icon(
        ui.painter(),
        chev,
        if expanded {
            UiIcon::ChevronDown
        } else {
            UiIcon::ChevronRight
        },
        t.text_secondary,
    );
}

impl RustPdfApp {
    fn tool_key(tool: Tool) -> Option<&'static str> {
        Some(match tool {
            Tool::View => "View",
            Tool::Organize => "Organize",
            Tool::Merge => "Merge",
            Tool::Split => "Split",
            Tool::Compress => "Compress",
            Tool::Protect => "Protect",
            Tool::Unlock => "Unlock",
            Tool::Rotate => "Rotate",
            Tool::RemovePages => "RemovePages",
            Tool::ExtractPages => "ExtractPages",
            Tool::SortPages => "SortPages",
            Tool::ImagesToPdf => "ImagesToPdf",
            Tool::ExtractImages => "ExtractImages",
            Tool::Watermark => "Watermark",
            Tool::PageNumbers => "PageNumbers",
            Tool::Overlay => "Overlay",
            Tool::Sign => "Sign",
            Tool::Crop => "Crop",
            Tool::PagesPerSheet => "PagesPerSheet",
            Tool::PageSize => "PageSize",
            Tool::Flatten => "Flatten",
            Tool::RemoveMetadata => "RemoveMetadata",
            Tool::EditMetadata => "EditMetadata",
            Tool::Bookmarks => "Bookmarks",
            Tool::Repair => "Repair",
            Tool::Compare => "Compare",
            Tool::WebOptimize => "WebOptimize",
            Tool::PdfToImages => "PdfToImages",
            Tool::PdfToText => "PdfToText",
            Tool::Redact => "Redact",
            Tool::Batch => "Batch",
            Tool::Home | Tool::Settings => return None,
        })
    }

    fn tool_from_key(key: &str) -> Option<Tool> {
        match key {
            "View" => Some(Tool::View),
            "Organize" => Some(Tool::Organize),
            "Merge" => Some(Tool::Merge),
            "Split" => Some(Tool::Split),
            "Compress" => Some(Tool::Compress),
            "Protect" => Some(Tool::Protect),
            "Unlock" => Some(Tool::Unlock),
            "Rotate" => Some(Tool::Rotate),
            "RemovePages" => Some(Tool::RemovePages),
            "ExtractPages" => Some(Tool::ExtractPages),
            "SortPages" => Some(Tool::SortPages),
            "ImagesToPdf" => Some(Tool::ImagesToPdf),
            "ExtractImages" => Some(Tool::ExtractImages),
            "Watermark" => Some(Tool::Watermark),
            "PageNumbers" => Some(Tool::PageNumbers),
            "Overlay" => Some(Tool::Overlay),
            "Sign" => Some(Tool::Sign),
            "Crop" => Some(Tool::Crop),
            "PagesPerSheet" => Some(Tool::PagesPerSheet),
            "PageSize" => Some(Tool::PageSize),
            "Flatten" => Some(Tool::Flatten),
            "RemoveMetadata" => Some(Tool::RemoveMetadata),
            "EditMetadata" => Some(Tool::EditMetadata),
            "Bookmarks" => Some(Tool::Bookmarks),
            "Repair" => Some(Tool::Repair),
            "Compare" => Some(Tool::Compare),
            "WebOptimize" => Some(Tool::WebOptimize),
            "PdfToImages" => Some(Tool::PdfToImages),
            "PdfToText" => Some(Tool::PdfToText),
            "Redact" => Some(Tool::Redact),
            "Batch" => Some(Tool::Batch),
            _ => None,
        }
    }

    fn sync_config_collections(&mut self) {
        self.config.favorites = ALL_TOOLS
            .iter()
            .filter(|m| self.favorites.contains(&m.tool))
            .filter_map(|m| Self::tool_key(m.tool).map(str::to_owned))
            .collect();
        self.config.recent_tools = self
            .recent_tools
            .iter()
            .filter_map(|&t| Self::tool_key(t).map(str::to_owned))
            .collect();
    }

    fn sync_config_expansion(&mut self) {
        self.config.expanded_categories = [
            Category::Organize,
            Category::Convert,
            Category::Optimize,
            Category::Security,
        ]
        .iter()
        .filter(|cat| self.expanded_categories.contains(cat))
        .map(|cat| cat.key().to_owned())
        .collect();
        self.config.favorites_expanded = self.favorites_expanded;
        self.config.recent_expanded = self.recent_expanded;
    }

    fn set_category_expanded(&mut self, cat: Category, expanded: bool) {
        if expanded {
            self.expanded_categories.insert(cat);
        } else {
            self.expanded_categories.remove(&cat);
        }
        self.sync_config_expansion();
        self.config.save();
    }

    fn set_favorites_expanded(&mut self, expanded: bool) {
        self.favorites_expanded = expanded;
        self.sync_config_expansion();
        self.config.save();
    }

    fn set_recent_expanded(&mut self, expanded: bool) {
        self.recent_expanded = expanded;
        self.sync_config_expansion();
        self.config.save();
    }

    fn note_used_dir(&mut self, path: &Path) {
        let dir = if path.is_dir() {
            Some(path.to_path_buf())
        } else {
            path.parent().map(|p| p.to_path_buf())
        };
        if let Some(d) = dir {
            if self.last_used_dir.as_ref() != Some(&d) {
                self.last_used_dir = Some(d.clone());
                self.config.last_used_dir = Some(d);
                self.config.save();
            }
        }
    }

    fn request_file_meta(&mut self, path: &Path, inspect_pages: bool) {
        if self.file_meta_cache.contains_key(path) || self.file_meta_pending.contains(path) {
            return;
        }
        let pb = path.to_path_buf();
        self.file_meta_pending.insert(pb.clone());
        let tx = self.file_meta_tx.clone();
        std::thread::spawn(move || {
            let meta = match std::fs::metadata(&pb) {
                Ok(m) if m.is_file() => {
                    let page_count = if inspect_pages
                        && pb
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.eq_ignore_ascii_case("pdf"))
                            .unwrap_or(false)
                    {
                        pdf_engine::inspect_pdf(&pb).ok().map(|i| i.page_count)
                    } else {
                        None
                    };
                    CachedFileMeta {
                        exists: true,
                        size_bytes: m.len(),
                        page_count,
                        modified: m.modified().ok(),
                    }
                }
                _ => CachedFileMeta {
                    exists: false,
                    size_bytes: 0,
                    page_count: None,
                    modified: None,
                },
            };
            let _ = tx.send((pb, meta));
        });
    }

    fn request_lazy_page(&mut self, page_idx: usize, width_px: u32) -> Option<egui::TextureId> {
        let doc_id = self.active_doc_request_id;
        let key = (doc_id, page_idx, width_px);
        if let Some(tex) = self.lazy_preview_cache.get(&key) {
            return Some(tex.id());
        }
        if !self.lazy_errors.contains_key(&key)
            && self.lazy_preview_pending.len() < LAZY_MAX_INFLIGHT
            && !self.lazy_preview_pending.contains(&key)
        {
            if let Some(pdf_path) = self.single_pdf.clone() {
                self.lazy_preview_pending.insert(key);
                let tx = self.lazy_preview_tx.clone();
                Self::thumb_pool().spawn(move || {
                    let rp =
                        crate::pdf_preview::render_single_pdf_page(&pdf_path, page_idx, width_px)
                            .map_err(|err| err.to_string());
                    let _ = tx.send((key, rp));
                });
            }
        }
        // Fallback to any already-cached texture for this page index (different width)
        self.lazy_preview_cache
            .iter()
            .find(|((d, p, _), _)| *d == doc_id && *p == page_idx)
            .map(|(_, tex)| tex.id())
    }

    fn lazy_page_tex(&self, page_idx: usize, preferred_width: u32) -> Option<&egui::TextureHandle> {
        let doc_id = self.active_doc_request_id;
        if let Some(tex) = self
            .lazy_preview_cache
            .get(&(doc_id, page_idx, preferred_width))
        {
            return Some(tex);
        }
        self.lazy_preview_cache
            .iter()
            .find(|((d, p, _), _)| *d == doc_id && *p == page_idx)
            .map(|(_, tex)| tex)
    }

    fn current_thumb_width(&self) -> u32 {
        self.config.preview_quality.thumb_width_px()
    }

    fn current_preview_max_width(&self) -> u32 {
        self.config.preview_quality.max_width_px()
    }

    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::theme::install_fonts(&cc.egui_ctx);
        let mut app = Self::default();
        let cfg = crate::config::AppConfig::load();
        let system_dark = cc
            .egui_ctx
            .system_theme()
            .map(|t| t == egui::Theme::Dark)
            .unwrap_or(false);
        crate::theme::apply_studio_theme(&cc.egui_ctx, cfg.theme_mode.resolve_dark(system_dark));
        if !cfg.favorites.is_empty() {
            app.favorites = cfg
                .favorites
                .iter()
                .filter_map(|k| Self::tool_from_key(k))
                .collect();
        }
        app.recent_tools = cfg
            .recent_tools
            .iter()
            .filter_map(|k| Self::tool_from_key(k))
            .collect();
        app.expanded_categories = cfg
            .expanded_categories
            .iter()
            .filter_map(|k| Category::from_key(k))
            .collect();
        app.favorites_expanded = cfg.favorites_expanded;
        app.recent_expanded = cfg.recent_expanded;
        app.last_used_dir = cfg
            .last_used_dir
            .clone()
            .or_else(|| cfg.default_output_dir.clone());
        app.batch_out_dir = cfg
            .default_output_dir
            .clone()
            .or_else(|| cfg.last_used_dir.clone());
        app.config = cfg;
        app.pdf_assoc_registered = crate::windows_integration::is_registered_pdf_handler();
        if app.config.quick_open_hotkey != crate::config::QuickOpenHotkey::Off {
            app.apply_global_hotkey(&cc.egui_ctx, app.config.quick_open_hotkey);
        }
        app
    }

    fn apply_global_hotkey(&mut self, ctx: &egui::Context, hotkey: crate::config::QuickOpenHotkey) {
        self.hotkey_guard = None;
        self.hotkey_rx = None;
        self.hotkey_status = None;
        if hotkey == crate::config::QuickOpenHotkey::Off {
            return;
        }
        match crate::windows_integration::GlobalHotkeyGuard::start(hotkey, ctx.clone()) {
            Ok((guard, rx)) => {
                self.hotkey_guard = Some(guard);
                self.hotkey_rx = Some(rx);
                self.hotkey_status = Some(format!(
                    "Listening for {} system-wide while RustPDF is running.",
                    hotkey.label()
                ));
            }
            Err(err) => {
                self.hotkey_status = Some(err.to_string());
            }
        }
    }

    pub fn open_cli_pdf(&mut self, path: PathBuf) {
        self.record_recent_file(&path);
        self.navigate_to(Tool::Organize);
        self.load_single_pdf(path);
    }

    pub fn open_cli_pdf_in_viewer(&mut self, path: PathBuf) {
        self.record_recent_file(&path);
        self.navigate_to(Tool::View);
        self.load_single_pdf(path);
    }

    fn record_recent_file(&mut self, path: &Path) {
        let pb = path.to_path_buf();
        self.config.recent_files.retain(|p| p != &pb);
        self.config.recent_files.insert(0, pb);
        self.config.recent_files.truncate(10);
        self.config.save();
    }

    #[allow(dead_code)]
    pub(crate) fn new_for_test() -> Self {
        Self::default()
    }

    fn thumb_pool() -> &'static rayon::ThreadPool {
        static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
        POOL.get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(4)
                .thread_name(|i| format!("rustpdf-thumb-{}", i))
                .build()
                .expect("Failed to create thumbnail thread pool")
        })
    }

    fn file_mtime(path: &Path) -> Option<SystemTime> {
        std::fs::metadata(path).and_then(|m| m.modified()).ok()
    }

    fn ensure_pdf_extension(mut path: PathBuf) -> PathBuf {
        let has_pdf = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("pdf"))
            .unwrap_or(false);
        if !has_pdf {
            let mut name = path.file_name().unwrap_or_default().to_os_string();
            name.push(".pdf");
            path.set_file_name(name);
        }
        path
    }

    fn canonical_like(path: &Path) -> PathBuf {
        if let Ok(c) = std::fs::canonicalize(path) {
            return c;
        }
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            let norm_parent = if parent.as_os_str().is_empty() {
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
            } else {
                std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf())
            };
            return norm_parent.join(name);
        }
        path.to_path_buf()
    }

    pub(crate) fn paths_match(a: &Path, b: &Path) -> bool {
        let ca = Self::canonical_like(a);
        let cb = Self::canonical_like(b);
        let sa = ca.to_string_lossy();
        let sb = cb.to_string_lossy();
        let sa_clean = sa.strip_prefix(r"\\?\").unwrap_or(&sa);
        let sb_clean = sb.strip_prefix(r"\\?\").unwrap_or(&sb);
        #[cfg(windows)]
        {
            sa_clean.eq_ignore_ascii_case(sb_clean)
        }
        #[cfg(not(windows))]
        {
            sa_clean == sb_clean
        }
    }

    fn check_readable_image_header(path: &Path) -> Result<(), String> {
        let reader = image::ImageReader::open(path)
            .map_err(|e| format!("Failed to open image '{}': {}", path.display(), e))?
            .with_guessed_format()
            .map_err(|e| {
                format!(
                    "Failed to detect image format for '{}': {}",
                    path.display(),
                    e
                )
            })?;
        let (w, h) = reader
            .into_dimensions()
            .map_err(|e| format!("Invalid or unreadable image '{}': {}", path.display(), e))?;
        if w == 0 || h == 0 {
            return Err(format!(
                "Image '{}' has invalid 0x0 dimensions.",
                path.display()
            ));
        }
        Ok(())
    }

    fn compute_image_aspect(path: &Path) -> Option<f32> {
        let reader = image::ImageReader::open(path)
            .ok()?
            .with_guessed_format()
            .ok()?;
        let (w, h) = reader.into_dimensions().ok()?;
        if w == 0 || h == 0 {
            None
        } else {
            Some((h as f32) / (w as f32))
        }
    }

    /// Spawn a non-blocking OS file dialog on a dedicated thread so the UI never freezes.
    fn open_dialog<F>(&mut self, f: F)
    where
        F: FnOnce() -> DialogResult + Send + 'static,
    {
        if self.pending_dialog.is_some() || self.processing.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending_dialog = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
    }

    fn pick_single_pdf_async(&mut self) {
        let initial = self.last_used_dir.clone();
        self.open_dialog(move || {
            let mut d = rfd::FileDialog::new().add_filter("PDF", &["pdf"]);
            if let Some(dir) = initial {
                d = d.set_directory(dir);
            }
            DialogResult::File(DialogTarget::SinglePdf, d.pick_file())
        });
    }

    fn pick_merge_pdfs_async(&mut self) {
        let initial = self.last_used_dir.clone();
        self.open_dialog(move || {
            let mut d = rfd::FileDialog::new().add_filter("PDF", &["pdf"]);
            if let Some(dir) = initial {
                d = d.set_directory(dir);
            }
            DialogResult::Files(DialogTarget::MergeAdd, d.pick_files())
        });
    }

    fn pick_images_async(&mut self) {
        let initial = self.last_used_dir.clone();
        self.open_dialog(move || {
            let mut d =
                rfd::FileDialog::new().add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp"]);
            if let Some(dir) = initial {
                d = d.set_directory(dir);
            }
            DialogResult::Files(DialogTarget::ImagesAdd, d.pick_files())
        });
    }

    fn pick_second_pdf_async(&mut self) {
        let initial = self.last_used_dir.clone();
        self.open_dialog(move || {
            let mut d = rfd::FileDialog::new().add_filter("PDF", &["pdf"]);
            if let Some(dir) = initial {
                d = d.set_directory(dir);
            }
            DialogResult::File(DialogTarget::SecondPdf, d.pick_file())
        });
    }

    fn pick_sign_image_async(&mut self) {
        let initial = self.last_used_dir.clone();
        self.open_dialog(move || {
            let mut d =
                rfd::FileDialog::new().add_filter("Image", &["png", "jpg", "jpeg", "webp", "bmp"]);
            if let Some(dir) = initial {
                d = d.set_directory(dir);
            }
            DialogResult::File(DialogTarget::SignImage, d.pick_file())
        });
    }

    fn default_output_name(&self, suffix: &str) -> String {
        let stem = self
            .single_pdf
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("document");
        format!("{}_{}.pdf", stem, suffix)
    }

    fn save_pdf_dialog(&mut self, target: DialogTarget, default_name: &str) {
        let name = if default_name.ends_with(".pdf") {
            let suffix = default_name.trim_end_matches(".pdf");
            if self.single_pdf.is_some()
                && !matches!(
                    target,
                    DialogTarget::SaveMerge | DialogTarget::SaveImagesToPdf
                )
            {
                self.default_output_name(suffix)
            } else {
                default_name.to_string()
            }
        } else {
            default_name.to_string()
        };
        let initial_dir = self.last_used_dir.clone().or_else(|| {
            self.single_pdf
                .as_ref()
                .and_then(|p| p.parent())
                .map(|p| p.to_path_buf())
        });
        self.open_dialog(move || {
            let mut dlg = rfd::FileDialog::new()
                .set_file_name(&name)
                .add_filter("PDF", &["pdf"]);
            if let Some(dir) = initial_dir {
                dlg = dlg.set_directory(dir);
            }
            let picked = dlg.save_file();
            DialogResult::File(target, picked)
        });
    }

    fn pick_folder_dialog(&mut self, target: DialogTarget) {
        let initial = self.last_used_dir.clone();
        self.open_dialog(move || {
            let mut d = rfd::FileDialog::new();
            if let Some(dir) = initial {
                d = d.set_directory(dir);
            }
            DialogResult::File(target, d.pick_folder())
        });
    }

    fn selected_page_transforms(&self) -> Vec<PageTransform> {
        let mut indices: Vec<usize> = self
            .organize_selected
            .iter()
            .copied()
            .filter(|&idx| idx < self.organize_pages.len())
            .collect();
        indices.sort_unstable();
        indices
            .into_iter()
            .map(|idx| self.organize_pages[idx].clone())
            .collect()
    }

    fn start_selected_export(&mut self, action: SelectedExportAction) {
        if self.processing.is_some() || self.pending_dialog.is_some() {
            return;
        }
        if self.single_pdf.is_none() {
            self.status = StatusMessage::Error("Open a PDF before exporting pages.".into());
            return;
        }
        if self.organize_selected.is_empty() {
            self.status =
                StatusMessage::Error("Select one or more pages to export first.".into());
            return;
        }
        match action {
            SelectedExportAction::Pdf => {
                self.save_pdf_dialog(DialogTarget::SaveSelectedPdf, "selected.pdf");
            }
            SelectedExportAction::PngImages => {
                self.pick_folder_dialog(DialogTarget::SelectedImagesPngDir);
            }
            SelectedExportAction::JpgImages => {
                self.pick_folder_dialog(DialogTarget::SelectedImagesJpgDir);
            }
            SelectedExportAction::Text => {
                let default_name = self
                    .single_pdf
                    .as_ref()
                    .and_then(|p| p.file_stem())
                    .and_then(|s| s.to_str())
                    .map(|s| format!("{}_selected.txt", s))
                    .unwrap_or_else(|| "selected-pages.txt".to_string());
                let initial = self.last_used_dir.clone();
                self.open_dialog(move || {
                    let mut d = rfd::FileDialog::new()
                        .set_title("Export Selected Pages as Text")
                        .set_file_name(&default_name)
                        .add_filter("Text File", &["txt"]);
                    if let Some(dir) = initial {
                        d = d.set_directory(dir);
                    }
                    DialogResult::File(DialogTarget::SaveSelectedText, d.save_file())
                });
            }
        }
    }

    fn trigger_active_tool_save(&mut self) {
        let tool = self.active_tool;
        if self.processing.is_some() || self.pending_overwrite.is_some() {
            return;
        }
        if matches!(tool, Tool::Home | Tool::Settings | Tool::View | Tool::Batch) {
            if tool == Tool::Batch && !self.batch_files.is_empty() && !self.batch_running {
                if let Some(dir) = self.batch_out_dir.clone() {
                    self.start_batch_job(dir);
                } else {
                    self.pick_folder_dialog(DialogTarget::BatchOutDir);
                }
            }
            return;
        }
        if let Err(err) = self.validate_for_save(tool) {
            self.status = StatusMessage::Error(err);
            return;
        }
        match tool {
            Tool::Organize => {
                if let Some(path) = self.single_pdf.clone() {
                    self.handle_dialog_result(DialogResult::File(
                        DialogTarget::SaveOriginal(self.active_doc_request_id),
                        Some(path),
                    ));
                }
            }
            Tool::Merge => self.save_pdf_dialog(DialogTarget::SaveMerge, "merged.pdf"),
            Tool::Split => {
                if self.split_mode_idx == 0 {
                    self.save_pdf_dialog(DialogTarget::SaveSplit, "split.pdf");
                } else if self.split_mode_idx == 1 {
                    self.pick_folder_dialog(DialogTarget::BurstDir);
                } else {
                    self.pick_folder_dialog(DialogTarget::SplitOutDir);
                }
            }
            Tool::Compress => self.save_pdf_dialog(DialogTarget::SaveCompress, "compressed.pdf"),
            Tool::Rotate => self.save_pdf_dialog(DialogTarget::SaveRotate, "rotated.pdf"),
            Tool::RemovePages => self.save_pdf_dialog(DialogTarget::SaveRemove, "trimmed.pdf"),
            Tool::ExtractPages => self.save_pdf_dialog(DialogTarget::SaveExtract, "extracted.pdf"),
            Tool::SortPages => self.save_pdf_dialog(DialogTarget::SaveSort, "sorted.pdf"),
            Tool::ImagesToPdf => self.save_pdf_dialog(DialogTarget::SaveImagesToPdf, "images.pdf"),
            Tool::ExtractImages => self.pick_folder_dialog(DialogTarget::ExtractImagesDir),
            Tool::Watermark => self.save_pdf_dialog(DialogTarget::SaveWatermark, "watermarked.pdf"),
            Tool::PageNumbers => {
                self.save_pdf_dialog(DialogTarget::SavePageNumbers, "numbered.pdf")
            }
            Tool::Overlay => self.save_pdf_dialog(DialogTarget::SaveOverlay, "overlaid.pdf"),
            Tool::Sign => self.save_pdf_dialog(DialogTarget::SaveSign, "signed.pdf"),
            Tool::Crop => self.save_pdf_dialog(DialogTarget::SaveCrop, "cropped.pdf"),
            Tool::PagesPerSheet => self.save_pdf_dialog(DialogTarget::SaveNup, "nup.pdf"),
            Tool::PageSize => self.save_pdf_dialog(DialogTarget::SavePageSize, "resized.pdf"),
            Tool::Flatten => self.save_pdf_dialog(DialogTarget::SaveFlatten, "flattened.pdf"),
            Tool::RemoveMetadata => self.save_pdf_dialog(DialogTarget::SaveRemoveMeta, "clean.pdf"),
            Tool::EditMetadata => self.save_pdf_dialog(DialogTarget::SaveEditMeta, "edited.pdf"),
            Tool::Bookmarks => self.save_pdf_dialog(DialogTarget::SaveBookmarks, "bookmarked.pdf"),
            Tool::Protect => self.save_pdf_dialog(DialogTarget::SaveProtect, "protected.pdf"),
            Tool::Unlock => self.save_pdf_dialog(DialogTarget::SaveUnlock, "unlocked.pdf"),
            Tool::Repair => self.save_pdf_dialog(DialogTarget::SaveRepair, "repaired.pdf"),
            Tool::Compare => {
                if let (Some(a), Some(b)) = (self.single_pdf.clone(), self.second_pdf.clone()) {
                    self.run_compare_async(a, b);
                }
            }
            Tool::WebOptimize => self.save_pdf_dialog(DialogTarget::SaveWebOpt, "webopt.pdf"),
            Tool::PdfToImages => self.pick_folder_dialog(DialogTarget::PdfToImagesDir),
            Tool::PdfToText => {
                let default_name = self
                    .single_pdf
                    .as_ref()
                    .and_then(|p| p.file_stem())
                    .and_then(|s| s.to_str())
                    .map(|s| format!("{}_text.txt", s))
                    .unwrap_or_else(|| "extracted.txt".to_string());
                let initial = self.last_used_dir.clone();
                self.open_dialog(move || {
                    let mut d = rfd::FileDialog::new()
                        .set_title("Save Extracted Text")
                        .set_file_name(&default_name)
                        .add_filter("Text File", &["txt"]);
                    if let Some(dir) = initial {
                        d = d.set_directory(dir);
                    }
                    DialogResult::File(DialogTarget::SavePdfToText, d.save_file())
                });
            }
            Tool::Redact => self.save_pdf_dialog(DialogTarget::SaveRedact, "redacted.pdf"),
            Tool::Home | Tool::Settings | Tool::View | Tool::Batch => {}
        }
    }

    fn run_async<F>(&mut self, label: impl Into<String>, output_path: Option<PathBuf>, work: F)
    where
        F: FnOnce(CancelFlag) -> Result<String, String> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        self.status = StatusMessage::Idle;
        self.last_output_path = None;
        self.processing = Some(ProcessingTask {
            label: label.into(),
            started_at: Instant::now(),
            rx,
            cancel,
            cancelling: false,
            output_path,
        });
        std::thread::spawn(move || {
            let _ = tx.send(ProcessingOutcome::Message(work(cancel_worker)));
        });
    }

    fn run_compare_async(&mut self, a: PathBuf, b: PathBuf) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        self.status = StatusMessage::Idle;
        self.last_output_path = None;
        self.processing = Some(ProcessingTask {
            label: "Comparing PDFs...".to_string(),
            started_at: Instant::now(),
            rx,
            cancel,
            cancelling: false,
            output_path: None,
        });
        std::thread::spawn(move || {
            if let Err(e) = pdf_engine::check_cancel(Some(&cancel_worker)) {
                let _ = tx.send(ProcessingOutcome::Compare(Err(e.to_string())));
                return;
            }
            let res = pdf_engine::compare_pdfs(&a, &b).map_err(|e| e.to_string());
            if let Err(e) = pdf_engine::check_cancel(Some(&cancel_worker)) {
                let _ = tx.send(ProcessingOutcome::Compare(Err(e.to_string())));
                return;
            }
            let _ = tx.send(ProcessingOutcome::Compare(res));
        });
    }

    fn load_single_pdf(&mut self, path: PathBuf) {
        self.next_request_id += 1;
        let req_id = self.next_request_id;
        self.active_doc_request_id = req_id;

        let (tx, rx) = mpsc::channel();
        let p_clone = path.clone();
        self.note_used_dir(&path);
        self.record_recent_file(&path);
        self.single_pdf = Some(path.clone());
        self.single_info = None;
        self.organize_drag_idx = None;
        self.organize_last_anchor = None;
        self.organize_pages.clear();
        self.organize_selected.clear();
        self.organize_undo.clear();
        self.organize_redo.clear();
        self.preview_textures.clear();
        self.lazy_preview_cache.clear();
        self.lazy_preview_order.clear();
        self.lazy_preview_pending.clear();
        self.lazy_errors.clear();
        self.compress_est_cache = None;
        self.preview_total_pages = 0;
        self.preview_page_idx = 0;
        self.preview_error = None;
        self.compare_report = None;
        self.bookmarks.clear();
        self.status = StatusMessage::Idle;
        self.last_output_path = None;
        self.pending_inspect = Some(InspectTask {
            request_id: req_id,
            path: path.clone(),
            rx,
        });
        std::thread::spawn(move || {
            let res = pdf_engine::inspect_pdf(&p_clone).map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        // Lazy page previews are rendered on demand via `request_lazy_page` for ALL pages (no 40-page cap).
        self.pending_preview = None;
    }

    pub(crate) fn clear_single_pdf(&mut self) {
        self.next_request_id += 1;
        self.active_doc_request_id = self.next_request_id;
        self.pending_inspect = None;
        self.pending_preview = None;
        self.pending_overwrite = None;
        self.single_pdf = None;
        self.single_info = None;
        self.organize_pages.clear();
        self.organize_undo.clear();
        self.organize_redo.clear();
        self.organize_selected.clear();
        self.organize_last_anchor = None;
        self.organize_drag_idx = None;
        self.preview_textures.clear();
        self.lazy_preview_cache.clear();
        self.lazy_preview_order.clear();
        self.lazy_preview_pending.clear();
        self.lazy_errors.clear();
        self.compress_est_cache = None;
        self.preview_total_pages = 0;
        self.preview_page_idx = 0;
        self.preview_error = None;
        self.compare_report = None;
        self.bookmarks.clear();
    }

    fn apply_loaded_pdf_info(&mut self, path: PathBuf, info: PdfInfo) {
        let max_p = info.page_count.max(1) as u32;
        if self.active_tool == Tool::RemovePages {
            self.page_ranges.clear();
        } else {
            self.page_ranges = format!("1-{}", max_p);
        }
        self.organize_pages = (1..=info.page_count as u32)
            .map(|p| PageTransform {
                original_page: p,
                rotation_delta: 0,
            })
            .collect();
        self.meta_edit = info.metadata.clone();
        // Flatten bookmarks tree for the Bookmarks editing tool
        self.bookmarks = flatten_bookmarks(&info.bookmarks);
        self.sig_page = self.sig_page.clamp(1, max_p);
        self.new_bm_page = self.new_bm_page.clamp(1, max_p);
        self.compare_report = None;
        self.preview_total_pages = info.page_count;
        self.single_info = Some(info);
        self.single_pdf = Some(path);
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        // Poll optional global quick-open hotkey (Alt+Space / Ctrl+Alt+P)
        let mut hotkey_fired = false;
        if let Some(rx) = &self.hotkey_rx {
            while rx.try_recv().is_ok() {
                hotkey_fired = true;
            }
        }
        if hotkey_fired {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.navigate_to(Tool::View);
            if self.single_pdf.is_none() {
                self.pick_single_pdf_async();
            }
        }

        // 0. Poll parallel batch updates
        let mut batch_disconnected = false;
        if let Some(rx) = &self.batch_rx {
            loop {
                match rx.try_recv() {
                    Ok((idx, status)) => {
                        if let Some(slot) = self.batch_statuses.get_mut(idx) {
                            *slot = status;
                        }
                        ctx.request_repaint();
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        if self.batch_running {
                            ctx.request_repaint();
                        }
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        batch_disconnected = true;
                        break;
                    }
                }
            }
        }
        if batch_disconnected {
            self.batch_rx = None;
            self.batch_running = false;
            self.batch_cancel = None;
            let was_cancelled = self.batch_cancelling;
            self.batch_cancelling = false;
            let ok_count = self
                .batch_statuses
                .iter()
                .filter(|s| matches!(s, pdf_engine::BatchStatus::Done(_)))
                .count();
            let err_count = self
                .batch_statuses
                .iter()
                .filter(|s| matches!(s, pdf_engine::BatchStatus::Failed(_)))
                .count();
            self.status = if was_cancelled {
                StatusMessage::Info(format!(
                    "Batch cancelled: {} completed, {} skipped/failed.",
                    ok_count, err_count
                ))
            } else if err_count == 0 {
                StatusMessage::Success(format!("Batch complete: {} file(s) processed.", ok_count))
            } else {
                StatusMessage::Info(format!(
                    "Batch finished: {} succeeded, {} failed.",
                    ok_count, err_count
                ))
            };
        }

        // 0b. Poll async cached file metadata & page counts
        while let Ok((pb, meta)) = self.file_meta_rx.try_recv() {
            self.file_meta_pending.remove(&pb);
            if let Some(pc) = meta.page_count {
                self.merge_page_counts.insert(pb.clone(), pc);
            }
            self.file_meta_cache.insert(pb, meta);
            ctx.request_repaint();
        }
        if !self.file_meta_pending.is_empty() {
            ctx.request_repaint();
        }

        // 1. Poll async inspect_pdf
        let mut inspect_done = None;
        if let Some(insp) = &self.pending_inspect {
            match insp.rx.try_recv() {
                Ok(res) => inspect_done = Some((insp.request_id, insp.path.clone(), res)),
                Err(mpsc::TryRecvError::Disconnected) => {
                    inspect_done = Some((
                        insp.request_id,
                        insp.path.clone(),
                        Err("Inspection interrupted.".into()),
                    ));
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint();
                }
            }
        }
        if let Some((req_id, path, res)) = inspect_done {
            self.pending_inspect = None;
            if req_id == self.active_doc_request_id {
                match res {
                    Ok(info) => {
                        if info.is_encrypted && self.active_tool != Tool::Unlock {
                            self.password_prompt_path = Some(path.clone());
                            self.password_prompt_input.clear();
                            self.password_prompt_error = None;
                            self.single_info = Some(info);
                            self.single_pdf = Some(path);
                        } else {
                            self.apply_loaded_pdf_info(path, info);
                        }
                    }
                    Err(e) => {
                        let lower = e.to_ascii_lowercase();
                        if (lower.contains("encrypt") || lower.contains("password"))
                            && self.active_tool != Tool::Unlock
                        {
                            self.password_prompt_path = Some(path.clone());
                            self.password_prompt_input.clear();
                            self.password_prompt_error = None;
                            self.single_info = None;
                            self.single_pdf = Some(path);
                        } else if self.active_tool == Tool::Unlock
                            || self.active_tool == Tool::Repair
                        {
                            self.single_info = None;
                            self.single_pdf = Some(path);
                        } else {
                            self.status = StatusMessage::Error(e);
                        }
                    }
                }
            }
        }

        // 2. Poll async file dialog
        let mut dialog_done = None;
        if let Some(rx) = &self.pending_dialog {
            match rx.try_recv() {
                Ok(res) => dialog_done = Some(Some(res)),
                Err(mpsc::TryRecvError::Disconnected) => dialog_done = Some(None),
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint();
                }
            }
        }
        if let Some(maybe_res) = dialog_done {
            self.pending_dialog = None;
            if let Some(res) = maybe_res {
                self.handle_dialog_result(res);
            }
        }

        // 2b. Poll DPI-aware lazy page preview textures (bounded LRU cache)
        while let Ok((key, maybe_rp)) = self.lazy_preview_rx.try_recv() {
            self.lazy_preview_pending.remove(&key);
            if key.0 == self.active_doc_request_id {
                if let Ok(rp) = maybe_rp {
                    let img =
                        egui::ColorImage::from_rgba_unmultiplied([rp.width, rp.height], &rp.rgba);
                    let tex = ctx.load_texture(
                        format!("lazy_preview_{}_{}_{}", key.0, key.1, key.2),
                        img,
                        egui::TextureOptions::LINEAR,
                    );
                    self.lazy_preview_cache.insert(key, tex);
                    self.lazy_preview_order.retain(|k| *k != key);
                    self.lazy_preview_order.push_back(key);
                    // Zoomed pages are much larger than thumbnails. Bound their combined
                    // texture memory separately so browsing a long PDF stays affordable.
                    let mut bytes: usize = self
                        .lazy_preview_cache
                        .values()
                        .map(|tex| tex.byte_size())
                        .sum();
                    while self.lazy_preview_order.len() > LAZY_CACHE_LIMIT
                        || (bytes > 192 * 1024 * 1024 && self.lazy_preview_order.len() > 1)
                    {
                        if let Some(old_key) = self.lazy_preview_order.pop_front() {
                            if let Some(tex) = self.lazy_preview_cache.remove(&old_key) {
                                bytes = bytes.saturating_sub(tex.byte_size());
                            }
                        }
                    }
                    ctx.request_repaint();
                } else if let Err(err) = maybe_rp {
                    self.lazy_errors.insert(key, err);
                }
            }
        }
        if !self.lazy_preview_pending.is_empty() {
            ctx.request_repaint();
        }

        // 4. Poll async PDF preview renderer
        let mut preview_done = None;
        if let Some(prev) = &self.pending_preview {
            match prev.rx.try_recv() {
                Ok(res) => preview_done = Some((prev.request_id, res)),
                Err(mpsc::TryRecvError::Disconnected) => {
                    preview_done = Some((prev.request_id, Err("Preview renderer stopped.".into())));
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint();
                }
            }
        }
        if let Some((req_id, res)) = preview_done {
            self.pending_preview = None;
            if req_id == self.active_doc_request_id {
                match res {
                    Ok(bundle) => {
                        self.preview_total_pages = bundle.total_pages;
                        self.preview_textures = bundle
                            .pages
                            .into_iter()
                            .enumerate()
                            .map(|(i, rp)| {
                                let img = egui::ColorImage::from_rgba_unmultiplied(
                                    [rp.width, rp.height],
                                    &rp.rgba,
                                );
                                ctx.load_texture(
                                    format!("pdf_preview_page_{}_{}", req_id, i),
                                    img,
                                    egui::TextureOptions::LINEAR,
                                )
                            })
                            .collect();
                        self.preview_page_idx = 0;
                        self.preview_error = None;
                    }
                    Err(err) => {
                        self.preview_total_pages = 0;
                        self.preview_error = Some(err);
                    }
                }
            }
        }

        // 4b. Poll async thumbnails for Merge PDF & Images to PDF
        while let Ok((key, maybe_rp)) = self.thumb_rx.try_recv() {
            self.thumb_pending.remove(&key);
            if let Some(rp) = maybe_rp {
                let img = egui::ColorImage::from_rgba_unmultiplied([rp.width, rp.height], &rp.rgba);
                let tex = ctx.load_texture(
                    format!("thumb_{}", key.0.display()),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                self.thumb_cache.insert(key, tex);
            }
        }
        if !self.thumb_pending.is_empty() {
            ctx.request_repaint();
        }

        // 3. Poll async PDF processing
        let mut proc_done = None;
        if let Some(task) = &self.processing {
            match task.rx.try_recv() {
                Ok(outcome) => {
                    proc_done = Some((task.cancelling, task.output_path.clone(), Some(outcome)))
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    proc_done = Some((task.cancelling, task.output_path.clone(), None));
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint();
                }
            }
        }
        if let Some((was_cancelling, task_output_path, maybe_outcome)) = proc_done {
            self.processing = None;
            match maybe_outcome {
                Some(ProcessingOutcome::Message(Ok(msg))) => {
                    if let Some(ref out) = task_output_path {
                        self.thumb_cache
                            .retain(|(p, _), _| !Self::paths_match(p, out));
                        if out.is_file()
                            && self
                                .single_pdf
                                .as_ref()
                                .is_some_and(|sp| Self::paths_match(sp, out))
                        {
                            self.load_single_pdf(out.clone());
                        }
                        if self
                            .second_pdf
                            .as_ref()
                            .is_some_and(|sp| Self::paths_match(sp, out))
                        {
                            self.compare_report = None;
                        }
                    }
                    self.last_output_path = task_output_path;
                    self.status = StatusMessage::Success(msg);
                }
                Some(ProcessingOutcome::Message(Err(err))) => {
                    self.last_output_path = None;
                    if was_cancelling || err.contains("cancelled by user") {
                        self.status = StatusMessage::Info("Operation cancelled.".into());
                    } else {
                        self.status = StatusMessage::Error(err);
                    }
                }
                Some(ProcessingOutcome::Compare(Ok(rep))) => {
                    self.last_output_path = None;
                    self.compare_report = Some(rep);
                    self.status = StatusMessage::Success("Comparison complete.".into());
                }
                Some(ProcessingOutcome::Compare(Err(err))) => {
                    self.last_output_path = None;
                    if was_cancelling || err.contains("cancelled by user") {
                        self.status = StatusMessage::Info("Operation cancelled.".into());
                    } else {
                        self.status = StatusMessage::Error(err);
                    }
                }
                None => {
                    self.last_output_path = None;
                    if was_cancelling {
                        self.status = StatusMessage::Info("Operation cancelled.".into());
                    } else {
                        self.status = StatusMessage::Error("Processing interrupted.".into());
                    }
                }
            }
        }
    }

    fn format_compression_msg(before: u64, after: u64, out: &Path) -> String {
        if after < before && before > 0 {
            let pct = ((before - after) as f64 / before as f64) * 100.0;
            format!(
                "{} -> {} ({:.1}% saved) | {}",
                pdf_engine::format_bytes(before),
                pdf_engine::format_bytes(after),
                pct,
                out.display()
            )
        } else {
            format!(
                "{} -> {} (Already optimized) | {}",
                pdf_engine::format_bytes(before),
                pdf_engine::format_bytes(after),
                out.display()
            )
        }
    }

    fn needs_overwrite_confirmation(&self, res: &DialogResult) -> bool {
        if !self.config.ask_before_overwrite {
            return false;
        }
        if let DialogResult::File(DialogTarget::SaveOriginal(_), Some(path)) = res {
            return path.exists();
        }
        false
    }

    fn handle_dialog_result(&mut self, res: DialogResult) {
        if let DialogResult::File(ref target, Some(ref p)) = res {
            let would_replace_pdf_source = matches!(
                target,
                DialogTarget::SaveOrganize(_) | DialogTarget::SaveSelectedPdf
            );
            let would_replace_text_source = matches!(target, DialogTarget::SaveSelectedText);
            if (would_replace_pdf_source
                || would_replace_text_source)
                && self.single_pdf.as_ref().is_some_and(|input| {
                    let out_path = if would_replace_pdf_source {
                        Self::ensure_pdf_extension(p.clone())
                    } else {
                        p.clone()
                    };
                    Self::paths_match(input, &out_path)
                })
            {
                self.status =
                    StatusMessage::Error("Choose a different filename to save a copy.".into());
                return;
            }
            self.note_used_dir(p);
        }
        if self.needs_overwrite_confirmation(&res) {
            self.pending_overwrite = Some(res);
            return;
        }
        self.execute_dialog_result(res);
    }

    fn execute_dialog_result(&mut self, res: DialogResult) {
        match res {
            DialogResult::Files(DialogTarget::MergeAdd, Some(files)) => {
                if let Some(first) = files.first() {
                    self.note_used_dir(first);
                }
                for f in files {
                    self.request_file_meta(&f, true);
                    self.merge_files.push(f);
                    self.merge_ranges.push(String::new());
                }
            }
            DialogResult::Files(DialogTarget::BatchAdd, Some(files)) => {
                if let Some(first) = files.first() {
                    self.note_used_dir(first);
                }
                for f in files {
                    self.request_file_meta(&f, true);
                    self.batch_files.push(f);
                    self.batch_statuses.push(pdf_engine::BatchStatus::Pending);
                }
            }
            DialogResult::File(DialogTarget::WatermarkImage, Some(f)) => {
                self.wm_image = Some(f);
            }
            DialogResult::Files(DialogTarget::ImagesAdd, Some(files)) => {
                if let Some(first) = files.first() {
                    self.note_used_dir(first);
                }
                for f in &files {
                    self.request_file_meta(f, false);
                }
                self.img2pdf_files.extend(files);
            }
            DialogResult::File(DialogTarget::SinglePdf, Some(f)) => {
                if matches!(self.active_tool, Tool::Home | Tool::Settings) {
                    self.navigate_to(Tool::View);
                }
                self.load_single_pdf(f);
            }
            DialogResult::File(DialogTarget::SecondPdf, Some(f)) => {
                self.second_pdf = Some(f);
                self.compare_report = None;
            }
            DialogResult::File(DialogTarget::SignImage, Some(f)) => {
                self.sig_aspect = Self::compute_image_aspect(&f);
                self.sig_image = Some(f);
            }

            DialogResult::File(DialogTarget::SaveMerge, Some(raw_out)) => {
                let out = Self::ensure_pdf_extension(raw_out);
                let items: Vec<(PathBuf, String)> = self
                    .merge_files
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        (
                            p.clone(),
                            self.merge_ranges.get(i).cloned().unwrap_or_default(),
                        )
                    })
                    .collect();
                let out_work = out.clone();
                self.run_async("Merging PDFs...", Some(out), move |cancel| {
                    pdf_engine::merge_pdfs_with_ranges_cancellable(&items, &out_work, Some(&cancel))
                        .map(|n| format!("Merged {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                });
            }
            DialogResult::File(DialogTarget::BurstDir, Some(dir)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let dir_work = dir.clone();
                    self.run_async("Bursting PDF pages...", Some(dir), move |cancel| {
                        pdf_engine::split_pdf_cancellable(
                            &input,
                            "",
                            true,
                            &dir_work,
                            Some(&cancel),
                        )
                        .map(|n| format!("Exported {} PDFs -> {}", n, dir_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveSplit, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let ranges = self.page_ranges.clone();
                    let out_work = out.clone();
                    self.run_async("Splitting PDF...", Some(out), move |cancel| {
                        pdf_engine::split_pdf_cancellable(
                            &input,
                            &ranges,
                            false,
                            &out_work,
                            Some(&cancel),
                        )
                        .map(|n| format!("Extracted {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveCompress, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let use_custom = self.compress_use_custom;
                    let level = self.compress_level;
                    let q = self.compress_quality;
                    let max_dim = if self.compress_max_dim > 0 {
                        Some(self.compress_max_dim)
                    } else {
                        None
                    };
                    let target_kb = if self.compress_target_kb_enabled {
                        Some(self.compress_target_kb.max(20))
                    } else {
                        None
                    };
                    let strip_meta = self.compress_strip_meta;
                    let out_work = out.clone();
                    self.run_async("Compressing PDF...", Some(out), move |cancel| {
                        let res = if use_custom || target_kb.is_some() {
                            pdf_engine::compress_pdf_advanced_cancellable(
                                &input,
                                &out_work,
                                q,
                                max_dim,
                                target_kb,
                                strip_meta,
                                Some(&cancel),
                            )
                        } else {
                            pdf_engine::compress_pdf_cancellable(
                                &input,
                                &out_work,
                                level,
                                Some(&cancel),
                            )
                        };
                        res.map(|(b, a)| Self::format_compression_msg(b, a, &out_work))
                            .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(
                target @ (DialogTarget::SaveOrganize(_) | DialogTarget::SaveOriginal(_)),
                Some(raw_out),
            ) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = match target {
                        DialogTarget::SaveOriginal(id)
                            if id == self.active_doc_request_id && input == raw_out =>
                        {
                            input.clone()
                        }
                        DialogTarget::SaveOrganize(id) if id == self.active_doc_request_id => {
                            Self::ensure_pdf_extension(raw_out)
                        }
                        _ => return,
                    };
                    let ops = self.organize_pages.clone();
                    let out_work = out.clone();
                    self.run_async("Applying page changes...", Some(out), move |cancel| {
                        pdf_engine::transform_pages_cancellable(
                            &input,
                            &out_work,
                            &ops,
                            Some(&cancel),
                        )
                        .map(|n| format!("Saved {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveSelectedPdf, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let ops = self.selected_page_transforms();
                    if ops.is_empty() {
                        self.status =
                            StatusMessage::Error("Select at least one page to export.".into());
                        return;
                    }
                    let out = Self::ensure_pdf_extension(raw_out);
                    let out_work = out.clone();
                    self.run_async("Exporting selected pages as PDF...", Some(out), move |cancel| {
                        pdf_engine::transform_pages_cancellable(
                            &input,
                            &out_work,
                            &ops,
                            Some(&cancel),
                        )
                        .map(|n| format!("Exported {} selected pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(
                target @ (DialogTarget::SelectedImagesPngDir | DialogTarget::SelectedImagesJpgDir),
                Some(dir),
            ) => {
                if let Some(input) = self.single_pdf.clone() {
                    let ops = self.selected_page_transforms();
                    if ops.is_empty() {
                        self.status =
                            StatusMessage::Error("Select at least one page to export.".into());
                        return;
                    }
                    let format = match target {
                        DialogTarget::SelectedImagesPngDir => {
                            pdf_engine::ImageExportFormat::Png
                        }
                        _ => pdf_engine::ImageExportFormat::Jpg,
                    };
                    let dir_work = dir.clone();
                    let dpi = 150;
                    self.run_async(
                        "Exporting selected pages as images...",
                        Some(dir),
                        move |cancel| {
                            pdf_engine::pdf_pages_to_images_cancellable(
                                &input,
                                &dir_work,
                                &ops,
                                format,
                                dpi,
                                Some(&cancel),
                            )
                            .map(|n| {
                                format!(
                                    "Exported {} selected pages as {} images -> {}",
                                    n,
                                    format.ext(),
                                    dir_work.display()
                                )
                            })
                            .map_err(|e| e.to_string())
                        },
                    );
                }
            }
            DialogResult::File(DialogTarget::SaveSelectedText, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let ops = self.selected_page_transforms();
                    if ops.is_empty() {
                        self.status =
                            StatusMessage::Error("Select at least one page to export.".into());
                        return;
                    }
                    let mut out = raw_out;
                    if out.extension().is_none() {
                        out.set_extension("txt");
                    }
                    let out_work = out.clone();
                    self.run_async(
                        "Extracting text from selected pages...",
                        Some(out),
                        move |cancel| {
                            pdf_engine::pdf_pages_to_text_cancellable(
                                &input,
                                &out_work,
                                &ops,
                                Some(&cancel),
                            )
                            .map(|(pages, chars)| {
                                format!(
                                    "Exported text from {} selected pages ({} chars) -> {}",
                                    pages,
                                    chars,
                                    out_work.display()
                                )
                            })
                            .map_err(|e| e.to_string())
                        },
                    );
                }
            }
            DialogResult::File(DialogTarget::SaveRotate, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let ranges = self.page_ranges.clone();
                    let deg = self.bulk_rotate_deg;
                    let out_work = out.clone();
                    self.run_async("Rotating pages...", Some(out), move |cancel| {
                        pdf_engine::rotate_pages_bulk_cancellable(
                            &input,
                            &out_work,
                            &ranges,
                            deg,
                            Some(&cancel),
                        )
                        .map(|n| format!("Rotated {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveRemove, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let ranges = self.page_ranges.clone();
                    let out_work = out.clone();
                    self.run_async("Removing pages...", Some(out), move |cancel| {
                        pdf_engine::remove_pages_cancellable(
                            &input,
                            &out_work,
                            &ranges,
                            Some(&cancel),
                        )
                        .map(|n| format!("Removed {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveExtract, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let ranges = self.page_ranges.clone();
                    let out_work = out.clone();
                    self.run_async("Extracting pages...", Some(out), move |cancel| {
                        pdf_engine::split_pdf_cancellable(
                            &input,
                            &ranges,
                            false,
                            &out_work,
                            Some(&cancel),
                        )
                        .map(|n| format!("Extracted {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveSort, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let mode = self.sort_mode;
                    let out_work = out.clone();
                    self.run_async("Sorting pages...", Some(out), move |cancel| {
                        pdf_engine::sort_pages_mode_cancellable(
                            &input,
                            &out_work,
                            mode,
                            Some(&cancel),
                        )
                        .map(|n| format!("Sorted {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveImagesToPdf, Some(raw_out)) => {
                let out = Self::ensure_pdf_extension(raw_out);
                let files = self.img2pdf_files.clone();
                let preset = self.img2pdf_preset;
                let margin = self.img2pdf_margin;
                let out_work = out.clone();
                self.run_async("Building PDF from images...", Some(out), move |cancel| {
                    pdf_engine::images_to_pdf_cancellable(
                        &files,
                        &out_work,
                        preset,
                        margin,
                        Some(&cancel),
                    )
                    .map(|n| format!("Created {}-page PDF -> {}", n, out_work.display()))
                    .map_err(|e| e.to_string())
                });
            }
            DialogResult::File(DialogTarget::ExtractImagesDir, Some(dir)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let dir_work = dir.clone();
                    self.run_async("Extracting embedded images...", Some(dir), move |cancel| {
                        match pdf_engine::extract_images_from_pdf_cancellable(
                            &input,
                            &dir_work,
                            Some(&cancel),
                        ) {
                            Ok(0) => {
                                Err("No embedded raster images found in this PDF.".to_string())
                            }
                            Ok(n) => {
                                Ok(format!("Extracted {} images -> {}", n, dir_work.display()))
                            }
                            Err(e) => Err(e.to_string()),
                        }
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveWatermark, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let cfg = pdf_engine::WatermarkConfig {
                        text: self.wm_text.clone(),
                        image_path: self.wm_image.clone(),
                        font_size: self.wm_font_size,
                        angle_deg: self.wm_angle,
                        opacity: self.wm_opacity,
                        color_rgb: self.wm_color,
                        position: self.wm_position,
                        page_range: self.wm_range.clone(),
                        image_scale: self.wm_image_scale,
                    };
                    let out_work = out.clone();
                    self.run_async("Applying watermark...", Some(out), move |cancel| {
                        pdf_engine::add_watermark_advanced_cancellable(
                            &input,
                            &out_work,
                            &cfg,
                            Some(&cancel),
                        )
                        .map(|n| format!("Watermarked {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SavePageNumbers, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let opts = pdf_engine::PageNumberOptions {
                        position: self.pn_position,
                        format: self.pn_format,
                        start_number: self.pn_start,
                        font_size: self.pn_font_size,
                        margin_pt: self.pn_margin,
                        page_range: self.pn_range.clone(),
                    };
                    let out_work = out.clone();
                    self.run_async("Stamping page numbers...", Some(out), move |cancel| {
                        pdf_engine::add_page_numbers_advanced_cancellable(
                            &input,
                            &out_work,
                            &opts,
                            Some(&cancel),
                        )
                        .map(|n| format!("Numbered {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveOverlay, Some(raw_out)) => {
                if let (Some(base), Some(ov)) = (self.single_pdf.clone(), self.second_pdf.clone()) {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let out_work = out.clone();
                    self.run_async("Overlaying PDFs...", Some(out), move |cancel| {
                        pdf_engine::overlay_pdf_cancellable(&base, &ov, &out_work, Some(&cancel))
                            .map(|n| format!("Overlaid {} pages -> {}", n, out_work.display()))
                            .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveSign, Some(raw_out)) => {
                if let (Some(input), Some(sig)) = (self.single_pdf.clone(), self.sig_image.clone())
                {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let (pg, xp, yp, wp) = (
                        self.sig_page,
                        self.sig_x_pct,
                        self.sig_y_pct,
                        self.sig_width_pt,
                    );
                    let out_work = out.clone();
                    self.run_async("Signing PDF...", Some(out), move |cancel| {
                        pdf_engine::sign_pdf_cancellable(
                            &input,
                            &sig,
                            &out_work,
                            pg,
                            xp,
                            yp,
                            wp,
                            Some(&cancel),
                        )
                        .map(|_| format!("Signed PDF -> {}", out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveCrop, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let (t, r, b, l) = (
                        self.crop_top,
                        self.crop_right,
                        self.crop_bottom,
                        self.crop_left,
                    );
                    let out_work = out.clone();
                    self.run_async("Cropping PDF pages...", Some(out), move |cancel| {
                        pdf_engine::crop_pdf_cancellable(
                            &input,
                            &out_work,
                            t,
                            r,
                            b,
                            l,
                            Some(&cancel),
                        )
                        .map(|n| format!("Cropped {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveNup, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let nup = self.n_up;
                    let out_work = out.clone();
                    self.run_async("Generating N-up sheets...", Some(out), move |cancel| {
                        pdf_engine::pages_per_sheet_cancellable(
                            &input,
                            &out_work,
                            nup,
                            Some(&cancel),
                        )
                        .map(|n| format!("Created {}-sheet N-up PDF -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SavePageSize, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let ps = self.target_page_size;
                    let out_work = out.clone();
                    self.run_async("Resizing PDF pages...", Some(out), move |cancel| {
                        pdf_engine::resize_pdf_pages_cancellable(
                            &input,
                            &out_work,
                            ps,
                            Some(&cancel),
                        )
                        .map(|n| format!("Resized {} pages -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveFlatten, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let out_work = out.clone();
                    self.run_async("Flattening PDF...", Some(out), move |cancel| {
                        pdf_engine::flatten_pdf_cancellable(&input, &out_work, Some(&cancel))
                            .map(|n| format!("Flattened {} pages -> {}", n, out_work.display()))
                            .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveRemoveMeta, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let out_work = out.clone();
                    self.run_async("Stripping metadata...", Some(out), move |cancel| {
                        pdf_engine::remove_metadata_cancellable(&input, &out_work, Some(&cancel))
                            .map(|_| format!("Metadata stripped -> {}", out_work.display()))
                            .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveEditMeta, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let meta = self.meta_edit.clone();
                    let out_work = out.clone();
                    self.run_async("Updating metadata...", Some(out), move |cancel| {
                        pdf_engine::edit_metadata_cancellable(
                            &input,
                            &out_work,
                            &meta,
                            Some(&cancel),
                        )
                        .map(|_| format!("Saved metadata -> {}", out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveBookmarks, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let bms = self.bookmarks.clone();
                    let out_work = out.clone();
                    self.run_async("Writing bookmarks...", Some(out), move |cancel| {
                        pdf_engine::edit_bookmarks_cancellable(
                            &input,
                            &out_work,
                            &bms,
                            Some(&cancel),
                        )
                        .map(|n| format!("Saved {} bookmarks -> {}", n, out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveProtect, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let (up, op) = (self.sec_user_pw.clone(), self.sec_owner_pw.clone());
                    let perms = pdf_engine::PdfPermissions {
                        allow_print: self.sec_allow_print,
                        allow_copy: self.sec_allow_copy,
                        allow_edit: self.sec_allow_edit,
                    };
                    let out_work = out.clone();
                    self.run_async("Encrypting PDF (AES-256)...", Some(out), move |cancel| {
                        pdf_engine::protect_pdf_aes256_cancellable(
                            &input,
                            &out_work,
                            &up,
                            &op,
                            perms,
                            Some(&cancel),
                        )
                        .map(|_| format!("Encrypted PDF (AES-256) -> {}", out_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveUnlock, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let pw = self.sec_unlock_pw.clone();
                    let out_work = out.clone();
                    self.run_async("Unlocking PDF...", Some(out), move |cancel| {
                        pdf_engine::unlock_pdf_cancellable(&input, &out_work, &pw, Some(&cancel))
                            .map(|_| format!("Unlocked PDF -> {}", out_work.display()))
                            .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveRepair, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let out_work = out.clone();
                    self.run_async("Repairing PDF structure...", Some(out), move |cancel| {
                        pdf_engine::repair_pdf_cancellable(&input, &out_work, Some(&cancel))
                            .map(|n| format!("Repaired {} pages -> {}", n, out_work.display()))
                            .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveWebOpt, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let out_work = out.clone();
                    self.run_async("Optimizing for web...", Some(out), move |cancel| {
                        pdf_engine::web_optimize_pdf_cancellable(&input, &out_work, Some(&cancel))
                            .map(|(b, a)| Self::format_compression_msg(b, a, &out_work))
                            .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::PdfToImagesDir, Some(dir)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let fmt = self.pdf2img_format;
                    let dpi = self.pdf2img_dpi;
                    let dir_work = dir.clone();
                    self.run_async("Rendering pages to images...", Some(dir), move |cancel| {
                        pdf_engine::pdf_to_images_cancellable(
                            &input,
                            &dir_work,
                            fmt,
                            dpi,
                            Some(&cancel),
                        )
                        .map(|n| {
                            format!(
                                "Exported {} {} image(s) -> {}",
                                n,
                                fmt.ext().to_uppercase(),
                                dir_work.display()
                            )
                        })
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SavePdfToText, Some(out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out_path = if out.extension().is_none() {
                        out.with_extension("txt")
                    } else {
                        out
                    };
                    let out_work = out_path.clone();
                    self.run_async("Extracting text...", Some(out_path), move |cancel| {
                        pdf_engine::pdf_to_text_cancellable(&input, &out_work, Some(&cancel))
                            .map(|(p, c)| {
                                format!(
                                    "Extracted {} chars from {} pages -> {}",
                                    c,
                                    p,
                                    out_work.display()
                                )
                            })
                            .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SaveRedact, Some(raw_out)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let out = Self::ensure_pdf_extension(raw_out);
                    let rects = self.redact_rects.clone();
                    let out_work = out.clone();
                    self.run_async("Redacting PDF permanently...", Some(out), move |cancel| {
                        pdf_engine::redact_pdf_cancellable(&input, &out_work, &rects, Some(&cancel))
                            .map(|n| {
                                format!(
                                    "Permanently redacted {} region(s) -> {}",
                                    n,
                                    out_work.display()
                                )
                            })
                            .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::SplitOutDir, Some(dir)) => {
                if let Some(input) = self.single_pdf.clone() {
                    let mode = match self.split_mode_idx {
                        2 => pdf_engine::SplitMode::EveryN(self.split_every_n.max(1)),
                        3 => pdf_engine::SplitMode::BySizeKb(self.split_size_kb.max(32)),
                        4 => pdf_engine::SplitMode::ByBookmarks,
                        _ => pdf_engine::SplitMode::BurstAll,
                    };
                    let dir_work = dir.clone();
                    self.run_async("Splitting PDF...", Some(dir), move |cancel| {
                        pdf_engine::split_pdf_advanced_cancellable(
                            &input,
                            mode,
                            &dir_work,
                            Some(&cancel),
                        )
                        .map(|n| format!("Created {} split PDF(s) -> {}", n, dir_work.display()))
                        .map_err(|e| e.to_string())
                    });
                }
            }
            DialogResult::File(DialogTarget::BatchOutDir, Some(dir)) => {
                self.batch_out_dir = Some(dir.clone());
                self.note_used_dir(&dir);
            }
            DialogResult::File(DialogTarget::DefaultOutputDir, Some(dir)) => {
                self.config.default_output_dir = Some(dir.clone());
                self.last_used_dir = Some(dir.clone());
                if self.batch_out_dir.is_none() {
                    self.batch_out_dir = Some(dir);
                }
                self.config.save();
            }
            _ => {}
        }
    }

    pub(crate) fn navigate_to(&mut self, tool: Tool) {
        if self.active_tool != tool {
            self.history_back.push(self.active_tool);
            self.history_forward.clear();
            self.active_tool = tool;
            if let Some(meta) = ALL_TOOLS.iter().find(|meta| meta.tool == tool) {
                self.expanded_categories.insert(meta.cat);
            }
            self.status = StatusMessage::Idle;
            self.last_output_path = None;
            if tool == Tool::RemovePages {
                if let Some(ref info) = self.single_info {
                    let all_expr = format!("1-{}", info.page_count.max(1));
                    if self.page_ranges.trim() == all_expr {
                        self.page_ranges.clear();
                    }
                }
            }
            if tool != Tool::Home && tool != Tool::Settings {
                self.recent_tools.retain(|&t| t != tool);
                self.recent_tools.insert(0, tool);
                self.recent_tools.truncate(12);
                self.sync_config_collections();
                self.sync_config_expansion();
                self.config.save();
            }
        }
    }

    pub(crate) fn go_back(&mut self) {
        if let Some(prev) = self.history_back.pop() {
            self.history_forward.push(self.active_tool);
            self.active_tool = prev;
            self.status = StatusMessage::Idle;
            self.last_output_path = None;
        }
    }

    pub(crate) fn go_forward(&mut self) {
        if let Some(next) = self.history_forward.pop() {
            self.history_back.push(self.active_tool);
            self.active_tool = next;
            self.status = StatusMessage::Idle;
            self.last_output_path = None;
        }
    }

    pub(crate) fn ingest_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let pdfs: Vec<PathBuf> = paths
            .iter()
            .filter(|p| {
                !p.is_dir()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("pdf"))
                        .unwrap_or(false)
            })
            .cloned()
            .collect();
        let imgs: Vec<PathBuf> = paths
            .iter()
            .filter(|p| {
                !p.is_dir()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| {
                            matches!(
                                e.to_ascii_lowercase().as_str(),
                                "png" | "jpg" | "jpeg" | "webp" | "bmp"
                            )
                        })
                        .unwrap_or(false)
            })
            .cloned()
            .collect();

        match self.active_tool {
            Tool::Home => {
                if pdfs.len() > 1 {
                    for p in &pdfs {
                        self.request_file_meta(p, true);
                        self.merge_files.push(p.clone());
                        self.merge_ranges.push(String::new());
                    }
                    self.navigate_to(Tool::Merge);
                } else if let Some(p) = pdfs.into_iter().next() {
                    self.navigate_to(Tool::View);
                    self.load_single_pdf(p);
                } else if !imgs.is_empty() {
                    for p in &imgs {
                        self.request_file_meta(p, false);
                    }
                    self.img2pdf_files.extend(imgs);
                    self.navigate_to(Tool::ImagesToPdf);
                } else {
                    self.last_output_path = None;
                    self.status = StatusMessage::Error(
                        "Unsupported file type. Drop PDF or PNG/JPG/WebP/BMP image files.".into(),
                    );
                }
            }
            Tool::Merge => {
                if pdfs.is_empty() {
                    self.last_output_path = None;
                    self.status = StatusMessage::Error("Merge PDF only accepts .pdf files.".into());
                } else {
                    for p in pdfs {
                        self.request_file_meta(&p, true);
                        self.merge_files.push(p);
                        self.merge_ranges.push(String::new());
                    }
                }
            }
            Tool::Batch => {
                if pdfs.is_empty() {
                    self.last_output_path = None;
                    self.status =
                        StatusMessage::Error("Batch processing only accepts .pdf files.".into());
                } else {
                    for p in pdfs {
                        self.request_file_meta(&p, true);
                        self.batch_files.push(p);
                        self.batch_statuses.push(pdf_engine::BatchStatus::Pending);
                    }
                }
            }
            Tool::ImagesToPdf => {
                if imgs.is_empty() {
                    self.last_output_path = None;
                    self.status = StatusMessage::Error(
                        "Images to PDF only accepts PNG, JPG, WebP, or BMP image files.".into(),
                    );
                } else {
                    for p in &imgs {
                        self.request_file_meta(p, false);
                    }
                    self.img2pdf_files.extend(imgs);
                }
            }
            Tool::Sign => {
                if let Some(img) = imgs.into_iter().next() {
                    self.sig_aspect = Self::compute_image_aspect(&img);
                    self.sig_image = Some(img);
                } else if let Some(p) = pdfs.into_iter().next() {
                    self.load_single_pdf(p);
                } else {
                    self.last_output_path = None;
                    self.status = StatusMessage::Error(
                        "Sign PDF accepts a .pdf document or a PNG/JPG/WebP/BMP signature image."
                            .into(),
                    );
                }
            }
            Tool::View => {
                if let Some(p) = pdfs.into_iter().next() {
                    self.load_single_pdf(p);
                } else {
                    self.last_output_path = None;
                    self.status =
                        StatusMessage::Error("View PDF only accepts a .pdf file.".into());
                }
            }
            Tool::Overlay | Tool::Compare => {
                if pdfs.len() >= 2 {
                    self.load_single_pdf(pdfs[0].clone());
                    self.second_pdf = Some(pdfs[1].clone());
                } else if let Some(p) = pdfs.into_iter().next() {
                    if self.single_pdf.is_none() {
                        self.load_single_pdf(p);
                    } else {
                        self.second_pdf = Some(p);
                        self.compare_report = None;
                    }
                } else {
                    self.last_output_path = None;
                    self.status = StatusMessage::Error("This tool only accepts .pdf files.".into());
                }
            }
            _ => {
                if let Some(p) = pdfs.into_iter().next() {
                    self.load_single_pdf(p);
                } else {
                    self.last_output_path = None;
                    self.status = StatusMessage::Error("This tool only accepts .pdf files.".into());
                }
            }
        }
    }

    fn require_single_pdf(&self) -> Result<&PathBuf, String> {
        let Some(p) = self.single_pdf.as_ref() else {
            return Err("Select a PDF first.".to_string());
        };
        if !p.is_file() {
            return Err(format!("Selected PDF file not found: {}", p.display()));
        }
        Ok(p)
    }

    pub(crate) fn validate_for_save(&self, tool: Tool) -> Result<(), String> {
        match tool {
            Tool::Home => Ok(()),
            Tool::View => Ok(()),
            Tool::Organize => {
                self.require_single_pdf()?;
                if self.organize_pages.is_empty() {
                    return Err("At least 1 page is required to save.".into());
                }
                if let Some(info) = &self.single_info {
                    for pt in &self.organize_pages {
                        if pt.original_page == 0 || pt.original_page as usize > info.page_count {
                            return Err(format!(
                                "Page {} is out of bounds (1..={}).",
                                pt.original_page, info.page_count
                            ));
                        }
                    }
                }
                Ok(())
            }
            Tool::Merge => {
                if self.merge_files.is_empty() {
                    return Err("Add at least one PDF first.".into());
                }
                for p in &self.merge_files {
                    if !p.is_file() {
                        return Err(format!("PDF file not found: {}", p.display()));
                    }
                }
                Ok(())
            }
            Tool::Split => {
                self.require_single_pdf()?;
                if !self.split_burst_all {
                    let max_pages = self
                        .single_info
                        .as_ref()
                        .map(|i| i.page_count as u32)
                        .unwrap_or(u32::MAX);
                    if max_pages == 0 {
                        return Err("PDF has no pages.".into());
                    }
                    pdf_engine::validate_extract_ranges(&self.page_ranges, max_pages)
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            }
            Tool::ExtractPages => {
                self.require_single_pdf()?;
                let max_pages = self
                    .single_info
                    .as_ref()
                    .map(|i| i.page_count as u32)
                    .unwrap_or(u32::MAX);
                if max_pages == 0 {
                    return Err("PDF has no pages.".into());
                }
                pdf_engine::validate_extract_ranges(&self.page_ranges, max_pages)
                    .map_err(|e| e.to_string())?;
                Ok(())
            }
            Tool::RemovePages => {
                self.require_single_pdf()?;
                let max_pages = self
                    .single_info
                    .as_ref()
                    .map(|i| i.page_count as u32)
                    .unwrap_or(u32::MAX);
                if max_pages == 0 {
                    return Err("PDF has no pages.".into());
                }
                pdf_engine::validate_remove_ranges(&self.page_ranges, max_pages)
                    .map_err(|e| e.to_string())?;
                Ok(())
            }
            Tool::Rotate => {
                self.require_single_pdf()?;
                if !self.page_ranges.trim().is_empty() {
                    let max_pages = self
                        .single_info
                        .as_ref()
                        .map(|i| i.page_count as u32)
                        .unwrap_or(u32::MAX);
                    if max_pages == 0 {
                        return Err("PDF has no pages.".into());
                    }
                    pdf_engine::parse_page_ranges(&self.page_ranges, max_pages)
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            }
            Tool::Watermark => {
                self.require_single_pdf()?;
                if self.wm_text.trim().is_empty() && self.wm_image.is_none() {
                    return Err("Enter watermark text or select an image watermark.".into());
                }
                Ok(())
            }
            Tool::Sign => {
                self.require_single_pdf()?;
                let Some(sig) = self.sig_image.as_ref() else {
                    return Err("Select both a PDF and a signature image.".into());
                };
                if !sig.is_file() {
                    return Err(format!("Signature image not found: {}", sig.display()));
                }
                Self::check_readable_image_header(sig)?;
                if self.sig_page == 0 {
                    return Err("Target page must be at least 1.".into());
                }
                if let Some(info) = &self.single_info {
                    if info.page_count == 0 {
                        return Err("PDF has no pages.".into());
                    }
                    if self.sig_page as usize > info.page_count {
                        return Err(format!(
                            "Target page {} exceeds PDF page count ({}).",
                            self.sig_page, info.page_count
                        ));
                    }
                }
                Ok(())
            }
            Tool::Protect => {
                self.require_single_pdf()?;
                if self.sec_user_pw.is_empty() && self.sec_owner_pw.is_empty() {
                    return Err("Provide at least a user or owner password.".into());
                }
                if !self.sec_user_pw.is_empty()
                    && !self.sec_user_pw_confirm.is_empty()
                    && self.sec_user_pw != self.sec_user_pw_confirm
                {
                    return Err("User password confirmation does not match.".into());
                }
                if self.single_info.as_ref().is_some_and(|i| i.is_encrypted) {
                    return Err(
                        "PDF is already encrypted. Unlock it first before re-encrypting.".into(),
                    );
                }
                Ok(())
            }
            Tool::Crop => {
                self.require_single_pdf()?;
                if let Some(info) = &self.single_info {
                    if info.page_count == 0 {
                        return Err("PDF has no pages.".into());
                    }
                    let left = self.crop_left.max(0.0);
                    let right = self.crop_right.max(0.0);
                    let top = self.crop_top.max(0.0);
                    let bottom = self.crop_bottom.max(0.0);
                    for (idx, &(pw, ph)) in info.page_sizes_pt.iter().enumerate() {
                        let rw = pw - left - right;
                        let rh = ph - top - bottom;
                        if rw <= 20.0 || rh <= 20.0 {
                            return Err(format!(
                                "Crop margins are too large for page {} (resulting size {:.0}x{:.0} pt must exceed 20x20 pt).",
                                idx + 1,
                                rw,
                                rh
                            ));
                        }
                    }
                }
                Ok(())
            }
            Tool::Bookmarks => {
                self.require_single_pdf()?;
                for (title, page) in &self.bookmarks {
                    let t = title.trim();
                    if t.is_empty() {
                        continue;
                    }
                    if *page == 0 {
                        return Err(format!("Bookmark '{}' must target page >= 1.", t));
                    }
                    if let Some(info) = &self.single_info {
                        if *page as usize > info.page_count {
                            return Err(format!(
                                "Bookmark '{}' targets page {} (PDF has {} pages).",
                                t, page, info.page_count
                            ));
                        }
                    }
                }
                Ok(())
            }
            Tool::ImagesToPdf => {
                if self.img2pdf_files.is_empty() {
                    return Err("Add at least one image first.".into());
                }
                for p in &self.img2pdf_files {
                    if !p.is_file() {
                        return Err(format!("Image file not found: {}", p.display()));
                    }
                    Self::check_readable_image_header(p)?;
                }
                Ok(())
            }
            Tool::Overlay | Tool::Compare => {
                self.require_single_pdf()?;
                let Some(sec) = self.second_pdf.as_ref() else {
                    return Err(if tool == Tool::Overlay {
                        "Select both a base PDF and an overlay PDF.".into()
                    } else {
                        "Select both PDFs first.".into()
                    });
                };
                if !sec.is_file() {
                    return Err(format!("Second PDF file not found: {}", sec.display()));
                }
                Ok(())
            }
            Tool::Compress
            | Tool::SortPages
            | Tool::PagesPerSheet
            | Tool::ExtractImages
            | Tool::PageNumbers
            | Tool::PageSize
            | Tool::Flatten
            | Tool::RemoveMetadata
            | Tool::EditMetadata
            | Tool::Unlock
            | Tool::Repair
            | Tool::WebOptimize
            | Tool::PdfToImages
            | Tool::PdfToText => {
                self.require_single_pdf()?;
                Ok(())
            }
            Tool::Settings => Ok(()),
            Tool::Batch => {
                if self.batch_files.is_empty() {
                    return Err("Add at least one PDF to the batch queue first.".into());
                }
                Ok(())
            }
            Tool::Redact => {
                self.require_single_pdf()?;
                if self.redact_rects.is_empty() {
                    return Err("Draw at least one redaction box on the preview first.".into());
                }
                Ok(())
            }
        }
    }

    // -----------------------------------------------------------------------
    // M3 -> M4 crate-internal inspection & state-driver test seams
    // -----------------------------------------------------------------------
    #[allow(dead_code)]
    pub(crate) fn active_tool(&self) -> Tool {
        self.active_tool
    }

    #[allow(dead_code)]
    pub(crate) fn history_back(&self) -> &[Tool] {
        &self.history_back
    }

    #[allow(dead_code)]
    pub(crate) fn history_forward(&self) -> &[Tool] {
        &self.history_forward
    }

    #[allow(dead_code)]
    pub(crate) fn status_error(&self) -> Option<&str> {
        match &self.status {
            StatusMessage::Error(e) => Some(e.as_str()),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn status_success(&self) -> Option<&str> {
        match &self.status {
            StatusMessage::Success(s) => Some(s.as_str()),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn single_pdf(&self) -> Option<&PathBuf> {
        self.single_pdf.as_ref()
    }

    #[allow(dead_code)]
    pub(crate) fn single_info(&self) -> Option<&PdfInfo> {
        self.single_info.as_ref()
    }

    #[allow(dead_code)]
    pub(crate) fn viewer_path(&self) -> Option<&std::path::Path> {
        self.viewer.path()
    }

    #[allow(dead_code)]
    pub(crate) fn viewer_bookmarks(&self) -> &[Bookmark] {
        self.viewer.bookmarks()
    }

    #[allow(dead_code)]
    pub(crate) fn merge_files(&self) -> &[PathBuf] {
        &self.merge_files
    }

    #[allow(dead_code)]
    pub(crate) fn img2pdf_files(&self) -> &[PathBuf] {
        &self.img2pdf_files
    }

    #[allow(dead_code)]
    pub(crate) fn second_pdf(&self) -> Option<&PathBuf> {
        self.second_pdf.as_ref()
    }

    #[allow(dead_code)]
    pub(crate) fn sig_image(&self) -> Option<&PathBuf> {
        self.sig_image.as_ref()
    }

    #[allow(dead_code)]
    pub(crate) fn page_ranges(&self) -> &str {
        &self.page_ranges
    }

    #[allow(dead_code)]
    pub(crate) fn organize_pages(&self) -> &[PageTransform] {
        &self.organize_pages
    }

    #[allow(dead_code)]
    pub(crate) fn bookmarks(&self) -> &[(String, u32)] {
        &self.bookmarks
    }

    #[allow(dead_code)]
    pub(crate) fn sig_page(&self) -> u32 {
        self.sig_page
    }

    #[allow(dead_code)]
    pub(crate) fn compare_report(&self) -> Option<&PdfCompareReport> {
        self.compare_report.as_ref()
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.processing.is_some() || self.pending_dialog.is_some()
    }

    #[allow(dead_code)]
    pub(crate) fn set_page_ranges(&mut self, expr: impl Into<String>) {
        self.page_ranges = expr.into();
    }

    #[allow(dead_code)]
    pub(crate) fn set_wm_text(&mut self, text: impl Into<String>) {
        self.wm_text = text.into();
    }

    #[allow(dead_code)]
    pub(crate) fn set_passwords(
        &mut self,
        user: impl Into<String>,
        owner: impl Into<String>,
        unlock: impl Into<String>,
    ) {
        self.sec_user_pw = user.into();
        self.sec_owner_pw = owner.into();
        self.sec_unlock_pw = unlock.into();
    }

    #[allow(dead_code)]
    pub(crate) fn set_single_pdf_with_info(&mut self, path: PathBuf, info: PdfInfo) {
        self.next_request_id += 1;
        self.active_doc_request_id = self.next_request_id;
        self.pending_inspect = None;
        self.pending_preview = None;
        self.preview_textures.clear();
        self.preview_total_pages = info.page_count;
        self.preview_page_idx = 0;
        self.preview_error = None;
        self.status = StatusMessage::Idle;
        self.last_output_path = None;
        self.apply_loaded_pdf_info(path, info);
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            let paths: Vec<PathBuf> = dropped.into_iter().filter_map(|f| f.path).collect();
            self.ingest_paths(paths);
        }
    }
}

impl eframe::App for RustPdfApp {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::from(visuals.panel_fill).to_array()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(windows)]
        self.notices.show(ctx);
        // egui picks its style from its own theme preference, so keep that
        // preference (and the studio palette) aligned with the configured mode
        // every frame. This also follows the OS while ThemeMode::System is set.
        let sys_dark = ctx
            .system_theme()
            .map(|t| t == egui::Theme::Dark)
            .unwrap_or(false);
        let want_dark = self.config.theme_mode.resolve_dark(sys_dark);
        if ctx.style().visuals.dark_mode != want_dark {
            theme::apply_studio_theme(ctx, want_dark);
        }
        let t = theme::tokens(ctx);

        // Persist window size (debounced) when resized. Skip while the viewer
        // is full screen so monitor-sized bounds do not overwrite the saved
        // windowed dimensions.
        let viewer_fullscreen_persist_guard =
            self.active_tool == Tool::View && self.viewer.is_fullscreen();
        let screen_sz = ctx.screen_rect().size();
        if viewer_fullscreen_persist_guard {
            self.window_size_dirty_at = None;
        } else if screen_sz.x >= theme::MIN_WINDOW_W * 0.8
            && screen_sz.y >= theme::MIN_WINDOW_H * 0.8
        {
            let cur = [screen_sz.x.round(), screen_sz.y.round()];
            if self.last_window_size != Some(cur) {
                self.last_window_size = Some(cur);
                self.window_size_dirty_at = Some(Instant::now());
            }
        }
        if !viewer_fullscreen_persist_guard {
            if let Some(dirty_at) = self.window_size_dirty_at {
                if dirty_at.elapsed().as_secs_f32() > 0.6 {
                    if let Some([w, h]) = self.last_window_size {
                        if (self.config.window_width - w).abs() > 2.0
                            || (self.config.window_height - h).abs() > 2.0
                        {
                            self.config.window_width = w.max(theme::MIN_WINDOW_W);
                            self.config.window_height = h.max(theme::MIN_WINDOW_H);
                            self.config.save();
                        }
                    }
                    self.window_size_dirty_at = None;
                }
            }
        }

        self.poll_background(ctx);
        let is_busy = self.is_busy();
        if !is_busy {
            self.handle_dropped_files(ctx);
        } else {
            let _ = ctx.input(|i| i.raw.dropped_files.len());
        }

        let is_hovering_files = !is_busy && ctx.input(|i| !i.raw.hovered_files.is_empty());

        if !is_busy {
            let (ctrl_k, ctrl_o, ctrl_s, alt_space, esc, qmark, alt_left, alt_right) =
                ctx.input(|i| {
                    (
                        i.modifiers.ctrl && i.key_pressed(egui::Key::K),
                        i.modifiers.ctrl && i.key_pressed(egui::Key::O),
                        i.modifiers.ctrl && !i.modifiers.shift && i.key_pressed(egui::Key::S),
                        i.modifiers.alt && !i.modifiers.ctrl && i.key_pressed(egui::Key::Space),
                        i.key_pressed(egui::Key::Escape),
                        i.events
                            .iter()
                            .any(|e| matches!(e, egui::Event::Text(txt) if txt == "?")),
                        i.modifiers.alt && !i.modifiers.ctrl && i.key_pressed(egui::Key::ArrowLeft),
                        i.modifiers.alt
                            && !i.modifiers.ctrl
                            && i.key_pressed(egui::Key::ArrowRight),
                    )
                });

            if ctrl_k {
                self.navigate_to(Tool::Home);
                ctx.memory_mut(|m| m.request_focus(egui::Id::new("home_search_input")));
            } else if alt_space {
                self.navigate_to(Tool::View);
                if self.single_pdf.is_none() {
                    self.pick_single_pdf_async();
                }
            } else if ctrl_o {
                self.pick_single_pdf_async();
            } else if ctrl_s {
                self.trigger_active_tool_save();
            } else if qmark && !ctx.wants_keyboard_input() {
                self.show_shortcuts = !self.show_shortcuts;
            } else if esc {
                let org_modal_id = egui::Id::new("org_space_preview_open");
                let org_modal_open = ctx
                    .data(|d| d.get_temp::<bool>(org_modal_id))
                    .unwrap_or(false);
                if self.pending_overwrite.is_some() {
                    self.pending_overwrite = None;
                } else if self.pending_clear_queue.is_some() {
                    self.pending_clear_queue = None;
                } else if self.password_prompt_path.is_some() {
                    self.password_prompt_path = None;
                    self.password_prompt_error = None;
                } else if self.show_shortcuts {
                    self.show_shortcuts = false;
                } else if org_modal_open {
                    ctx.data_mut(|d| d.insert_temp(org_modal_id, false));
                } else if self.active_tool == Tool::View && self.viewer.is_fullscreen() {
                    self.viewer.set_fullscreen(false, ctx);
                } else if self.active_tool == Tool::Home && !self.search_query.is_empty() {
                    self.search_query.clear();
                } else if self.active_tool != Tool::Home && !ctx.wants_keyboard_input() {
                    self.navigate_to(Tool::Home);
                }
            } else if alt_left && !ctx.wants_keyboard_input() {
                self.go_back();
            } else if alt_right && !ctx.wants_keyboard_input() {
                self.go_forward();
            }
        }

        // If the user navigates away from the viewer while it is full screen,
        // restore the normal application chrome and window mode.
        if self.active_tool != Tool::View && self.viewer.is_fullscreen() {
            self.viewer.set_fullscreen(false, ctx);
        }
        let viewer_fullscreen = self.active_tool == Tool::View && self.viewer.is_fullscreen();

        // 1. Left navigation sidebar: brand, search, expandable sections, pinned footer
        if !viewer_fullscreen {
            let sidebar_w = if ctx.screen_rect().width() < 1040.0 {
                208.0
            } else {
                theme::SIDEBAR_W
            };
            egui::SidePanel::left("studio_sidebar")
                .show_separator_line(false)
                .exact_width(sidebar_w)
                .resizable(false)
                .frame(
                    Frame::new()
                        .fill(t.bg_sidebar)
                        .inner_margin(Margin::symmetric(12, 12)),
                )
                .show(ctx, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;

                    // Brand wordmark (returns Home)
                    let (brand_rect, brand_resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), 48.0),
                        Sense::click(),
                    );
                    if brand_resp.hovered() {
                        ui.painter().rect_filled(brand_rect, 9, t.surface_subtle);
                    }
                    let logo_rect = Rect::from_center_size(
                        Pos2::new(brand_rect.left() + 17.0, brand_rect.center().y),
                        Vec2::splat(30.0),
                    );
                    ui.painter().rect_filled(
                        logo_rect,
                        CornerRadius::same(theme::RADIUS_CONTROL),
                        t.accent,
                    );
                    icons::paint_icon_mono(
                        ui.painter(),
                        logo_rect.shrink(6.0),
                        IconKind::RustPdfLogo,
                        t.accent_fg,
                    );
                    ui.painter().text(
                        Pos2::new(logo_rect.right() + 10.0, brand_rect.center().y - 8.0),
                        egui::Align2::LEFT_CENTER,
                        "RustPDF",
                        theme::font_section(),
                        t.text_primary,
                    );
                    ui.painter().text(
                        Pos2::new(logo_rect.right() + 10.0, brand_rect.center().y + 9.0),
                        egui::Align2::LEFT_CENTER,
                        "Offline PDF Studio",
                        theme::font_caption(),
                        t.text_secondary,
                    );
                    if brand_resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Home")
                        .clicked()
                    {
                        self.home_filter = HomeFilter::All;
                        self.search_query.clear();
                        self.navigate_to(Tool::Home);
                    }

                    // Search field (also focused by Ctrl+K)
                    let mut search_changed = false;
                    Frame::new()
                        .fill(t.surface)
                        .stroke(t.hairline())
                        .corner_radius(CornerRadius::same(theme::RADIUS_CONTROL))
                        .inner_margin(Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (ir, _) = ui.allocate_exact_size(
                                    Vec2::splat(theme::ICON_SM),
                                    Sense::hover(),
                                );
                                icons::paint_ui_icon(ui.painter(), ir, UiIcon::Search, t.text_muted);
                                ui.add_space(2.0);
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.search_query)
                                        .id(egui::Id::new("home_search_input"))
                                        .frame(false)
                                        .text_color(t.text_primary)
                                        .hint_text("Search tools...")
                                        .desired_width(ui.available_width()),
                                );
                                search_changed = resp.changed();
                            });
                        });
                    if search_changed {
                        self.home_filter = HomeFilter::All;
                        if self.active_tool != Tool::Home {
                            self.navigate_to(Tool::Home);
                        }
                    }

                    egui::TopBottomPanel::bottom("sidebar_local_device_note")
                        .show_separator_line(false)
                        .frame(
                            Frame::new()
                                .fill(t.bg_sidebar)
                                .inner_margin(Margin::symmetric(0, 4)),
                        )
                        .show_inside(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_space(SP_4);
                                let (r, _) =
                                    ui.allocate_exact_size(Vec2::splat(17.0), Sense::hover());
                                icons::paint_ui_icon(
                                    ui.painter(),
                                    r,
                                    UiIcon::Shield,
                                    t.success,
                                );
                                ui.label(theme::type_caption("Files stay on this device", t))
                                    .on_hover_text(
                                        "All processing happens locally on your device. Zero data is uploaded.",
                                    );
                            });
                        });

                    let nav_h = (ui.available_height() - SP_4 as f32).max(160.0);
                    egui::ScrollArea::vertical()
                        .id_salt("studio_sidebar_scroll")
                        .auto_shrink([false, false])
                        .max_height(nav_h)
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 3.0;

                            let home_active = self.active_tool == Tool::Home
                                && self.home_filter == HomeFilter::All;
                            if sidebar_row(
                                ui,
                                home_active,
                                "Home",
                                None,
                                SidebarIconKind::Library(LibraryIcon::Home),
                                None,
                                38.0,
                                0.0,
                                theme::font_body(),
                            )
                            .clicked()
                            {
                                self.home_filter = HomeFilter::All;
                                self.search_query.clear();
                                self.navigate_to(Tool::Home);
                            }

                            let fav_active = (self.active_tool == Tool::Home
                                && self.home_filter == HomeFilter::Favorites)
                                || self.favorites.contains(&self.active_tool);
                            let fav_expanded = self.favorites_expanded;
                            let fav_items: Vec<_> = ALL_TOOLS
                                .iter()
                                .filter(|m| self.favorites.contains(&m.tool))
                                .collect();
                            let fav_resp = sidebar_row(
                                ui,
                                fav_active,
                                "Favorites",
                                None,
                                SidebarIconKind::Library(LibraryIcon::Star),
                                None,
                                38.0,
                                0.0,
                                theme::font_body(),
                            );
                            paint_sidebar_expand_details(
                                ui,
                                fav_resp.rect,
                                fav_items.len(),
                                fav_expanded,
                            );
                            if fav_resp
                                .on_hover_text(if fav_expanded {
                                    "Collapse section"
                                } else {
                                    "Expand section"
                                })
                                .clicked()
                            {
                                self.set_favorites_expanded(!fav_expanded);
                            }
                            if self.favorites_expanded {
                                for meta in fav_items {
                                    let tool_resp = sidebar_row(
                                        ui,
                                        self.active_tool == meta.tool,
                                        meta.title,
                                        None,
                                        SidebarIconKind::Tool(meta.icon),
                                        Some(t.accent),
                                        30.0,
                                        14.0,
                                        theme::font_caption(),
                                    )
                                    .on_hover_text(meta.desc);
                                    if tool_resp.clicked() {
                                        self.search_query.clear();
                                        self.navigate_to(meta.tool);
                                    }
                                }
                                ui.add_space(SP_4);
                            }

                            let rec_active = (self.active_tool == Tool::Home
                                && self.home_filter == HomeFilter::Recent)
                                || self.recent_tools.contains(&self.active_tool);
                            let rec_expanded = self.recent_expanded;
                            let rec_items: Vec<_> = self
                                .recent_tools
                                .iter()
                                .filter_map(|tool| ALL_TOOLS.iter().find(|m| m.tool == *tool))
                                .collect();
                            let rec_resp = sidebar_row(
                                ui,
                                rec_active,
                                "Recent tools",
                                None,
                                SidebarIconKind::Library(LibraryIcon::Recent),
                                None,
                                38.0,
                                0.0,
                                theme::font_body(),
                            );
                            paint_sidebar_expand_details(
                                ui,
                                rec_resp.rect,
                                rec_items.len(),
                                rec_expanded,
                            );
                            if rec_resp
                                .on_hover_text(if rec_expanded {
                                    "Collapse section"
                                } else {
                                    "Expand section"
                                })
                                .clicked()
                            {
                                self.set_recent_expanded(!rec_expanded);
                            }
                            if self.recent_expanded {
                                for meta in rec_items {
                                    let tool_resp = sidebar_row(
                                        ui,
                                        self.active_tool == meta.tool,
                                        meta.title,
                                        None,
                                        SidebarIconKind::Tool(meta.icon),
                                        Some(t.accent),
                                        30.0,
                                        14.0,
                                        theme::font_caption(),
                                    )
                                    .on_hover_text(meta.desc);
                                    if tool_resp.clicked() {
                                        self.search_query.clear();
                                        self.navigate_to(meta.tool);
                                    }
                                }
                                ui.add_space(SP_4);
                            }

                            ui.add_space(SP_12);
                            ui.label(
                                RichText::new("  TOOL LIBRARY")
                                    .font(theme::font_micro())
                                    .strong()
                                    .color(t.text_muted),
                            );
                            ui.add_space(2.0);

                            for cat in [
                                Category::Organize,
                                Category::Convert,
                                Category::Optimize,
                                Category::Security,
                            ] {
                                let (icon, color) = cat.style(t.dark);
                                let expanded = self.expanded_categories.contains(&cat);
                                let active_in_cat = (self.active_tool == Tool::Home
                                    && self.home_filter == HomeFilter::Category(cat))
                                    || ALL_TOOLS.iter().any(|meta| {
                                        meta.cat == cat && meta.tool == self.active_tool
                                    });
                                let cat_resp = sidebar_row(
                                    ui,
                                    active_in_cat,
                                    cat.title(),
                                    None,
                                    SidebarIconKind::Library(icon),
                                    Some(color),
                                    38.0,
                                    0.0,
                                    theme::font_body(),
                                );
                                {
                                    let p = ui.painter();
                                    let count = ALL_TOOLS
                                        .iter()
                                        .filter(|meta| meta.cat == cat)
                                        .count();
                                    p.text(
                                        Pos2::new(
                                            cat_resp.rect.right() - 30.0,
                                            cat_resp.rect.center().y,
                                        ),
                                        egui::Align2::RIGHT_CENTER,
                                        count.to_string(),
                                        theme::font_micro(),
                                        t.text_muted,
                                    );
                                    let chev = Rect::from_center_size(
                                        Pos2::new(
                                            cat_resp.rect.right() - 13.0,
                                            cat_resp.rect.center().y,
                                        ),
                                        Vec2::splat(15.0),
                                    );
                                    icons::paint_ui_icon(
                                        p,
                                        chev,
                                        if expanded {
                                            UiIcon::ChevronDown
                                        } else {
                                            UiIcon::ChevronRight
                                        },
                                        t.text_secondary,
                                    );
                                }
                                if cat_resp
                                    .on_hover_text(if expanded {
                                        "Collapse section"
                                    } else {
                                        "Expand section"
                                    })
                                    .clicked()
                                {
                                    self.set_category_expanded(cat, !expanded);
                                }
                                if self.expanded_categories.contains(&cat) {
                                    for meta in ALL_TOOLS.iter().filter(|m| m.cat == cat) {
                                        let tool_active = self.active_tool == meta.tool;
                                        let tool_resp = sidebar_row(
                                            ui,
                                            tool_active,
                                            meta.title,
                                            None,
                                            SidebarIconKind::Tool(meta.icon),
                                            Some(color),
                                            30.0,
                                            14.0,
                                            theme::font_caption(),
                                        )
                                        .on_hover_text(meta.desc);
                                        if tool_resp.clicked() {
                                            self.search_query.clear();
                                            self.navigate_to(meta.tool);
                                        }
                                    }
                                    ui.add_space(SP_4);
                                }
                            }

                            ui.add_space(SP_8);
                            let (sep, _) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 1.0),
                                Sense::hover(),
                            );
                            ui.painter().rect_filled(sep, 0.0, t.border);
                            ui.add_space(SP_8);

                            let batch_count = if self.batch_files.is_empty() {
                                None
                            } else {
                                Some(self.batch_files.len())
                            };
                            if sidebar_row(
                                ui,
                                self.active_tool == Tool::Batch,
                                "Batch",
                                batch_count,
                                SidebarIconKind::Library(LibraryIcon::Batch),
                                None,
                                38.0,
                                0.0,
                                theme::font_body(),
                            )
                            .clicked()
                            {
                                self.navigate_to(Tool::Batch);
                            }

                            if sidebar_row(
                                ui,
                                self.active_tool == Tool::Settings,
                                "Settings",
                                None,
                                SidebarIconKind::Ui(UiIcon::Settings),
                                None,
                                38.0,
                                0.0,
                                theme::font_body(),
                            )
                            .clicked()
                            {
                                self.navigate_to(Tool::Settings);
                            }

                            if sidebar_row(
                                ui,
                                self.show_shortcuts,
                                "Keyboard shortcuts",
                                None,
                                SidebarIconKind::Ui(UiIcon::Help),
                                None,
                                38.0,
                                0.0,
                                theme::font_body(),
                            )
                            .on_hover_text("Show keyboard shortcuts (?)")
                            .clicked()
                            {
                                self.show_shortcuts = !self.show_shortcuts;
                            }
                        });
                });
        }

        // 4. Main workspace canvas with responsive page padding
        egui::CentralPanel::default()
            .frame(Frame::new().fill(t.bg_app).inner_margin(Margin::symmetric(
                if ctx.screen_rect().width() < 1120.0 {
                    SP_16 as i8
                } else {
                    SP_32 as i8
                },
                SP_28 as i8,
            )))
            .show(ctx, |ui| {
                if self.active_tool == Tool::View {
                    let max_w = ui.available_width();
                    ui.vertical(|ui| {
                        ui.set_width(max_w);
                        self.ui_view(ui);
                    });
                } else {
                let viewport_height = ui.available_height();
                egui::ScrollArea::vertical()
                    .id_salt(("main_canvas_scroll", self.active_tool, self.home_filter))
                    .max_height(ui.available_height())
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let outer_w = ui.available_width();
                        let max_w = if self.active_tool == Tool::Home {
                            outer_w.min(theme::HOME_MAX_CONTENT_W)
                        } else {
                            outer_w
                        };
                        let pad_x = ((outer_w - max_w) * 0.5).max(0.0);
                        ui.horizontal(|ui| {
                            if pad_x > 1.0 {
                                ui.add_space((pad_x - ui.spacing().item_spacing.x).max(0.0));
                            }
                            ui.vertical(|ui| {
                                ui.set_width(max_w);
                                ui.set_max_height(viewport_height);
                                self.tool_content(ui);
                            });
                        });
                    });
                }
            });

        // 5. Tokenized Processing Modal Overlay
        if let Some(task) = &mut self.processing {
            let mut cancel_clicked = false;
            let is_cancelling = task.cancelling;
            let label_text = if is_cancelling {
                "Cancelling…".to_string()
            } else {
                task.label.clone()
            };
            let elapsed = task.started_at.elapsed().as_secs_f32();
            let prog = (1.0 - (-elapsed * 0.45).exp()).clamp(0.08, 0.94);
            let step = if is_cancelling {
                "Waiting for worker to stop safely…"
            } else {
                "Writing atomically on your device…"
            };
            ui_kit::modal_card(ctx, "processing_overlay", 400.0, |ui| {
                ui_kit::progress_card(ui, &label_text, step, prog, elapsed, &mut cancel_clicked);
            });
            if cancel_clicked {
                task.cancel.store(true, Ordering::Relaxed);
                task.cancelling = true;
            }
        }

        // 6. Tokenized Password Prompt Modal
        if let Some(enc_path) = self.password_prompt_path.clone() {
            let mut close_prompt = false;
            let mut go_unlock = false;
            let mut try_unlock = false;
            let fname = enc_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("document.pdf")
                .to_string();

            ui_kit::modal_card(ctx, "encrypted_password_modal", 420.0, |ui| {
                ui.label(theme::type_section_title("Password-Protected PDF", t));
                ui.add_space(SP_4);
                ui.label(theme::type_caption(
                    format!("'{}' is encrypted. Enter its password to unlock a temporary copy, or switch to Unlock PDF.", fname),
                    t,
                ));
                ui.add_space(SP_12);
                let resp = ui_kit::password_input(
                    ui,
                    "PDF Password",
                    &mut self.password_prompt_input,
                    &mut self.password_prompt_show,
                    "Enter PDF password…",
                    self.password_prompt_error.as_deref(),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    try_unlock = true;
                }
                ui.add_space(SP_16);
                ui.horizontal(|ui| {
                    if ui_kit::primary_button(
                        ui,
                        "Unlock & Open",
                        !self.password_prompt_input.is_empty(),
                        false,
                    )
                    .clicked()
                    {
                        try_unlock = true;
                    }
                    if ui_kit::secondary_button(ui, "Unlock PDF Tool", true).clicked() {
                        go_unlock = true;
                    }
                    if ui_kit::ghost_button(ui, "Cancel", false, true).clicked() {
                        close_prompt = true;
                    }
                });
            });

            if try_unlock {
                let tmp_out = std::env::temp_dir().join(format!(
                    "rustpdf_unlocked_{}_{}.pdf",
                    std::process::id(),
                    self.next_request_id
                ));
                match pdf_engine::unlock_pdf(&enc_path, &tmp_out, &self.password_prompt_input) {
                    Ok(()) => {
                        self.password_prompt_path = None;
                        self.password_prompt_input.clear();
                        self.password_prompt_error = None;
                        self.load_single_pdf(tmp_out);
                        self.status = StatusMessage::Info(
                            "PDF unlocked to a temporary copy for editing.".into(),
                        );
                    }
                    Err(e) => {
                        self.password_prompt_error = Some(format!("Could not unlock: {}", e));
                    }
                }
            } else if go_unlock {
                self.password_prompt_path = None;
                self.password_prompt_error = None;
                self.navigate_to(Tool::Unlock);
            } else if close_prompt {
                self.password_prompt_path = None;
                self.password_prompt_error = None;
            }
        }

        // 7. File Overwrite Confirmation
        if let Some(res) = self.pending_overwrite.take() {
            let path = match &res {
                DialogResult::File(_, Some(path)) => path.clone(),
                _ => PathBuf::new(),
            };
            if path.as_os_str().is_empty() {
                self.pending_overwrite = Some(res);
            } else {
                let fname = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file.pdf")
                    .to_string();
                let is_original =
                    matches!(&res, DialogResult::File(DialogTarget::SaveOriginal(_), _));
                let title = if is_original {
                    "Replace original PDF?"
                } else {
                    "Overwrite existing file?"
                };
                let detail = if is_original {
                    format!(
                        "'{}' already exists. Organize will overwrite it with the current page order and rotations.",
                        fname
                    )
                } else {
                    format!("'{}' already exists. Continue and replace it?", fname)
                };
                let action = if is_original {
                    "Replace original"
                } else {
                    "Overwrite"
                };
                match ui_kit::confirm_dialog(
                    ctx,
                    "confirm_overwrite_modal",
                    title,
                    &detail,
                    action,
                    true,
                ) {
                    ui_kit::ConfirmOutcome::Confirmed => {
                        self.execute_dialog_result(res);
                    }
                    ui_kit::ConfirmOutcome::Cancelled => {}
                    ui_kit::ConfirmOutcome::None => {
                        self.pending_overwrite = Some(res);
                    }
                }
            }
        }

        // 8. Clear Queue Confirmation Dialog
        if let Some(kind) = self.pending_clear_queue.take() {
            let label = match kind {
                ClearQueueKind::Merge => "Merge queue",
                ClearQueueKind::Batch => "Batch queue",
                ClearQueueKind::ImagesToPdf => "Images list",
            };
            match ui_kit::confirm_dialog(
                ctx,
                "confirm_clear_queue_modal",
                &format!("Clear {}?", label),
                "This removes all queued items from the list. Your files on disk are never deleted.",
                "Clear all",
                true,
            ) {
                ui_kit::ConfirmOutcome::Confirmed => match kind {
                    ClearQueueKind::Merge => {
                        self.merge_files.clear();
                        self.merge_ranges.clear();
                        self.merge_drag_idx = None;
                        self.thumb_cache.clear();
                    }
                    ClearQueueKind::Batch => {
                        self.batch_files.clear();
                        self.batch_statuses.clear();
                    }
                    ClearQueueKind::ImagesToPdf => {
                        self.img2pdf_files.clear();
                        self.thumb_cache.clear();
                    }
                },
                ui_kit::ConfirmOutcome::Cancelled => {}
                ui_kit::ConfirmOutcome::None => {
                    self.pending_clear_queue = Some(kind);
                }
            }
        }

        // 9. Keyboard Shortcuts Modal (?)
        if self.show_shortcuts {
            let mut close = false;
            ui_kit::modal_card(ctx, "shortcuts_modal", 420.0, |ui| {
                ui.horizontal(|ui| {
                    ui.label(theme::type_section_title("Keyboard Shortcuts", t));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui_kit::icon_button(
                            ui,
                            28.0,
                            false,
                            true,
                            false,
                            "Close (Esc)",
                            |p, r, c| {
                                icons::paint_ui_icon(p, r, UiIcon::X, c);
                            },
                        )
                        .clicked()
                        {
                            close = true;
                        }
                    });
                });
                ui.add_space(SP_12);
                egui::Grid::new("shortcuts_grid")
                    .num_columns(2)
                    .spacing([24.0, 10.0])
                    .show(ui, |ui| {
                        for (k, v) in [
                            ("Ctrl + K", "Search tools"),
                            ("Ctrl + O", "Open a PDF file"),
                            ("Ctrl + S", "Save / apply current tool"),
                            ("Ctrl + Z / Y", "Undo / Redo (Organize PDFs)"),
                            ("Space", "Preview selected page (Organize)"),
                            ("Esc", "Close dialog / Return Home"),
                            ("Alt + Left / Right", "Navigate back / forward"),
                            ("?", "Toggle this shortcuts sheet"),
                            ("Viewer: + / -", "Zoom in / out"),
                            ("Viewer: 0", "Fit page to width"),
                            ("Viewer: F", "Toggle fit width / fit page"),
                            ("Viewer: Home / End", "Jump to first / last page"),
                            ("Alt+Space", "Quick-open PDF Viewer"),
                            ("Viewer: F11", "Toggle full screen (Esc exits)"),
                        ] {
                            ui.label(RichText::new(k).monospace().strong().color(t.text_primary));
                            ui.label(theme::type_caption(v, t));
                            ui.end_row();
                        }
                    });
            });
            if close {
                self.show_shortcuts = false;
            }
        }

        // 10. Calm Studio Drag & Drop Overlay (theme-aware)
        if is_hovering_files {
            let screen_rect = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop_overlay"),
            ));
            painter.rect_filled(screen_rect, 0.0, t.backdrop);
            let card = Rect::from_center_size(screen_rect.center(), Vec2::new(460.0, 180.0));
            painter.rect(
                card,
                CornerRadius::same(theme::RADIUS_CARD),
                t.surface,
                t.selection_ring(),
                StrokeKind::Middle,
            );
            let badge = Rect::from_center_size(
                Pos2::new(card.center().x, card.top() + 54.0),
                Vec2::splat(44.0),
            );
            painter.rect_filled(
                badge,
                CornerRadius::same(theme::RADIUS_CONTROL + 2),
                t.accent_soft,
            );
            icons::paint_ui_icon(&painter, badge.shrink(10.0), UiIcon::Upload, t.accent);
            painter.text(
                Pos2::new(card.center().x, card.center().y + 18.0),
                egui::Align2::CENTER_CENTER,
                "Release to drop PDF or image files",
                theme::font_section(),
                t.text_primary,
            );
            painter.text(
                Pos2::new(card.center().x, card.center().y + 42.0),
                egui::Align2::CENTER_CENTER,
                "Processed locally — never uploaded",
                theme::font_caption(),
                t.text_secondary,
            );
        }

        // 11. Floating dismissible status notification (save completion, errors, info)
        self.ui_status_overlay(ctx);
    }
}

impl RustPdfApp {
    fn tool_content(&mut self, ui: &mut egui::Ui) {
        match self.active_tool {
            Tool::Home => self.ui_home(ui),
            Tool::View => self.ui_view(ui),
            Tool::Organize => self.ui_organize(ui),
            Tool::Merge => self.ui_merge(ui),
            Tool::Split => self.ui_split(ui),
            Tool::Compress => self.ui_compress(ui),
            Tool::Protect => self.ui_protect(ui),
            Tool::Unlock => self.ui_unlock(ui),
            Tool::Rotate => self.ui_rotate(ui),
            Tool::RemovePages => self.ui_remove_pages(ui),
            Tool::ExtractPages => self.ui_extract_pages(ui),
            Tool::SortPages => self.ui_sort_pages(ui),
            Tool::ImagesToPdf => self.ui_images_to_pdf(ui),
            Tool::ExtractImages => self.ui_extract_images(ui),
            Tool::Watermark => self.ui_watermark(ui),
            Tool::PageNumbers => self.ui_page_numbers(ui),
            Tool::Overlay => self.ui_overlay(ui),
            Tool::Sign => self.ui_sign(ui),
            Tool::Crop => self.ui_crop(ui),
            Tool::PagesPerSheet => self.ui_pages_per_sheet(ui),
            Tool::PageSize => self.ui_page_size(ui),
            Tool::Flatten => self.ui_flatten(ui),
            Tool::RemoveMetadata => self.ui_remove_metadata(ui),
            Tool::EditMetadata => self.ui_edit_metadata(ui),
            Tool::Bookmarks => self.ui_bookmarks(ui),
            Tool::Repair => self.ui_repair(ui),
            Tool::Compare => self.ui_compare(ui),
            Tool::WebOptimize => self.ui_web_optimize(ui),
            Tool::PdfToImages => self.ui_pdf_to_images(ui),
            Tool::PdfToText => self.ui_pdf_to_text(ui),
            Tool::Redact => self.ui_redact(ui),
            Tool::Batch => self.ui_batch_workspace(ui),
            Tool::Settings => self.ui_settings(ui),
        }
    }

    fn framed_panel(ui: &mut egui::Ui, width: f32, add_contents: impl FnOnce(&mut egui::Ui)) {
        let t = crate::theme::tokens(ui.ctx());
        Frame::new()
            .fill(t.surface)
            .stroke(t.hairline())
            .corner_radius(CornerRadius::same(crate::theme::RADIUS_CARD))
            .inner_margin(Margin::same(crate::theme::SP_16 as i8))
            .shadow(t.shadow_soft())
            .show(ui, |ui| {
                ui.set_width((width - crate::theme::SP_32 - 2.0).max(160.0));
                ui.vertical(add_contents);
            });
    }

    /// Responsive 2-column studio layout inside every tool (Left = big Dropzone/Files, Right = Options + Action)
    fn studio_split(
        &mut self,
        ui: &mut egui::Ui,
        left_fn: impl FnOnce(&mut Self, &mut egui::Ui, f32),
        right_fn: impl FnOnce(&mut Self, &mut egui::Ui, f32),
    ) {
        let avail_w = ui.available_width();
        if avail_w >= 740.0 {
            let gap = SP_16;
            let right_w = ((avail_w - gap) * 0.43).clamp(370.0, 460.0);
            let left_w = avail_w - right_w - gap;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.x = SP_8;
                    ui.set_width(left_w);
                    left_fn(self, ui, left_w);
                });
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.x = SP_8;
                    ui.set_width(right_w);
                    right_fn(self, ui, right_w);
                });
            });
        } else {
            left_fn(self, ui, avail_w);
            ui.add_space(SP_12);
            right_fn(self, ui, avail_w);
        }
    }

    /// Crisp square vector-icon button delegating to ui_kit::icon_button.
    fn action_icon_button(
        ui: &mut egui::Ui,
        icon: UiIcon,
        enabled: bool,
        danger: bool,
        tooltip: &str,
    ) -> bool {
        ui_kit::icon_button(ui, 30.0, false, enabled, danger, tooltip, |p, r, c| {
            icons::paint_ui_icon(p, r, icon, c);
        })
        .clicked()
    }

    /// Clean bordered radio option card with a calm rust selected state.
    fn option_tile(ui: &mut egui::Ui, selected: bool, title: &str, subtitle: &str) -> bool {
        let t = crate::theme::tokens(ui.ctx());
        let w = ui.available_width();
        let title = ui.painter().layout(
            title.to_owned(),
            theme::font_body(),
            t.text_primary,
            (w - 48.0).max(1.0),
        );
        let detail = ui.painter().layout(
            subtitle.to_owned(),
            theme::font_caption(),
            t.text_secondary,
            (w - 48.0).max(1.0),
        );
        let h = 20.0 + title.size().y + detail.size().y;
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
        let hovered = resp.hovered();
        let hover_t = ui.ctx().animate_bool_with_time(
            resp.id.with("opt_hov"),
            hovered,
            crate::theme::ANIM_FAST_S,
        );
        let k = crate::theme::ease_out_cubic(hover_t);
        let (fill, stroke) = if selected {
            (t.accent_soft, Stroke::new(1.0_f32, t.accent_border))
        } else {
            (
                ui_kit::lerp_color(t.surface_elevated, t.card_hover_bg, k),
                Stroke::new(1.0_f32, ui_kit::lerp_color(t.border, t.accent_border, k)),
            )
        };
        let radius = CornerRadius::same(crate::theme::RADIUS_CONTROL + 2);
        ui.painter()
            .rect(rect, radius, fill, stroke, StrokeKind::Middle);
        if resp.has_focus() {
            ui.painter()
                .rect_stroke(rect, radius, t.focus_ring(), StrokeKind::Middle);
        }
        let dot_c = Pos2::new(rect.left() + 16.0, rect.center().y);
        ui.painter().circle_stroke(
            dot_c,
            6.5,
            Stroke::new(1.5_f32, if selected { t.accent } else { t.border_strong }),
        );
        if selected {
            ui.painter().circle_filled(dot_c, 3.5, t.accent);
        }
        let start = rect.min + Vec2::new(34.0, 8.0);
        let detail_pos = start + Vec2::new(0.0, title.size().y + 4.0);
        ui.painter().galley(start, title, t.text_primary);
        ui.painter().galley(detail_pos, detail, t.text_secondary);
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        resp.clicked()
    }

    /// Shared file picker for secondary inputs.
    fn clickable_drop_box(
        ui: &mut egui::Ui,
        width: f32,
        height: f32,
        _icon: IconKind,
        title: &str,
        subtitle: &str,
    ) -> bool {
        ui_kit::drop_zone(ui, width, height, title, subtitle)
    }

    fn single_pdf_panel(&mut self, ui: &mut egui::Ui, width: f32) {
        let box_h = ui.available_height().clamp(260.0, 380.0);
        if let Some(p) = self.single_pdf.clone() {
            let fname = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("document.pdf");
            let meta_line = if self.pending_inspect.is_some() {
                "Inspecting…".to_string()
            } else if let Some(info) = &self.single_info {
                let enc = if info.is_encrypted {
                    " · Encrypted"
                } else {
                    ""
                };
                format!(
                    "{} page{} · {} · v{}{}",
                    info.page_count,
                    if info.page_count == 1 { "" } else { "s" },
                    pdf_engine::format_bytes(info.file_size_bytes),
                    info.version,
                    enc
                )
            } else {
                String::new()
            };
            let (change, clear) = ui_kit::file_header(ui, fname, &meta_line);
            if change {
                self.pick_single_pdf_async();
            } else if clear {
                self.clear_single_pdf();
                return;
            }
            ui.add_space(SP_12);
            self.render_live_preview_card(ui, width);
        } else if ui_kit::drop_zone(
            ui,
            width,
            box_h,
            "Drop your PDF here",
            "Your file stays on this device",
        ) {
            self.pick_single_pdf_async();
        }
    }

    #[allow(dead_code)]
    fn request_thumb_pdf(&mut self, path: &PathBuf) {
        let key = (path.clone(), Self::file_mtime(path));
        if self.thumb_cache.contains_key(&key) || self.thumb_pending.contains(&key) {
            return;
        }
        self.thumb_cache.retain(|(p, _), _| p != path);
        self.thumb_pending.insert(key.clone());
        let p = path.clone();
        let tx = self.thumb_tx.clone();
        Self::thumb_pool().spawn(move || {
            let page = crate::pdf_preview::render_pdf_pages(&p, 160, 1)
                .ok()
                .and_then(|mut v| {
                    if v.is_empty() {
                        None
                    } else {
                        Some(v.remove(0))
                    }
                });
            let _ = tx.send((key, page));
        });
    }

    fn request_thumb_image(&mut self, path: &PathBuf) {
        let key = (path.clone(), Self::file_mtime(path));
        if self.thumb_cache.contains_key(&key) || self.thumb_pending.contains(&key) {
            return;
        }
        self.thumb_cache.retain(|(p, _), _| p != path);
        self.thumb_pending.insert(key.clone());
        let p = path.clone();
        let tx = self.thumb_tx.clone();
        Self::thumb_pool().spawn(move || {
            let page = image::ImageReader::open(&p)
                .ok()
                .and_then(|r| r.with_guessed_format().ok())
                .and_then(|r| r.decode().ok())
                .map(|img| {
                    let thumb = img.thumbnail(140, 140).to_rgba8();
                    let (w, h) = thumb.dimensions();
                    crate::pdf_preview::RenderedPage {
                        width: w as usize,
                        height: h as usize,
                        rgba: thumb.into_raw(),
                    }
                });
            let _ = tx.send((key, page));
        });
    }

    fn render_live_preview_card(&mut self, ui: &mut egui::Ui, width: f32) {
        let t = theme::tokens(ui.ctx());
        let doc_page_count = self
            .single_info
            .as_ref()
            .map(|i| i.page_count)
            .filter(|&n| n > 0)
            .unwrap_or_else(|| self.preview_total_pages.max(self.preview_textures.len()));
        let range_bound = doc_page_count as u32;
        let is_organize = self.active_tool == Tool::Organize && !self.organize_pages.is_empty();

        // Build page range filter set (only for range-based tools / Split mode 0)
        let range_set: HashSet<u32> = if range_bound > 0 {
            match self.active_tool {
                Tool::ExtractPages => {
                    if self.page_ranges.trim().is_empty() {
                        HashSet::new()
                    } else {
                        pdf_engine::validate_extract_ranges(&self.page_ranges, range_bound)
                            .unwrap_or_default()
                            .into_iter()
                            .collect()
                    }
                }
                Tool::Split if self.split_mode_idx == 0 => {
                    if self.page_ranges.trim().is_empty() {
                        HashSet::new()
                    } else {
                        pdf_engine::parse_page_ranges(&self.page_ranges, range_bound)
                            .unwrap_or_default()
                            .into_iter()
                            .collect()
                    }
                }
                Tool::RemovePages | Tool::Rotate => {
                    if self.page_ranges.trim().is_empty() {
                        if self.active_tool == Tool::Rotate {
                            (1..=range_bound).collect()
                        } else {
                            HashSet::new()
                        }
                    } else {
                        pdf_engine::parse_page_ranges(&self.page_ranges, range_bound)
                            .unwrap_or_default()
                            .into_iter()
                            .collect()
                    }
                }
                _ => HashSet::new(),
            }
        } else {
            HashSet::new()
        };

        let wm_range_set: Option<HashSet<u32>> = if self.active_tool == Tool::Watermark
            && !self.wm_range.trim().is_empty()
            && range_bound > 0
        {
            Some(
                pdf_engine::parse_page_ranges(&self.wm_range, range_bound)
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
            )
        } else {
            None
        };
        let pn_range_set: Option<HashSet<u32>> = if self.active_tool == Tool::PageNumbers
            && !self.pn_range.trim().is_empty()
            && range_bound > 0
        {
            Some(
                pdf_engine::parse_page_ranges(&self.pn_range, range_bound)
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
            )
        } else {
            None
        };

        let display_pages: Vec<(usize, i32, Option<(String, ToastKind)>, bool)> = if is_organize {
            self.organize_pages
                .iter()
                .map(|pt| {
                    let badge = if pt.rotation_delta.rem_euclid(360) != 0 {
                        Some((
                            format!("{}°", pt.rotation_delta.rem_euclid(360)),
                            ToastKind::Info,
                        ))
                    } else {
                        None
                    };
                    (pt.original_page as usize, pt.rotation_delta, badge, false)
                })
                .collect()
        } else if self.active_tool == Tool::SortPages && doc_page_count > 0 {
            let order: Vec<usize> = match self.sort_mode {
                SortMode::Reverse => (1..=doc_page_count).rev().collect(),
                SortMode::OddFirst => (1..=doc_page_count)
                    .filter(|p| p % 2 == 1)
                    .chain((1..=doc_page_count).filter(|p| p % 2 == 0))
                    .collect(),
                SortMode::EvenFirst => (1..=doc_page_count)
                    .filter(|p| p % 2 == 0)
                    .chain((1..=doc_page_count).filter(|p| p % 2 == 1))
                    .collect(),
            };
            order
                .into_iter()
                .map(|p| (p, 0, Some(("Sorted".to_owned(), ToastKind::Info)), false))
                .collect()
        } else {
            (1..=doc_page_count)
                .map(|p| {
                    let p32 = p as u32;
                    match self.active_tool {
                        Tool::Rotate if range_set.contains(&p32) => (
                            p,
                            self.bulk_rotate_deg,
                            Some((format!("+{}°", self.bulk_rotate_deg), ToastKind::Info)),
                            false,
                        ),
                        Tool::RemovePages if range_set.contains(&p32) => {
                            (p, 0, Some(("Remove".to_owned(), ToastKind::Error)), true)
                        }
                        Tool::ExtractPages => {
                            if range_set.contains(&p32) {
                                (p, 0, Some(("Keep".to_owned(), ToastKind::Success)), false)
                            } else {
                                (p, 0, Some(("Skip".to_owned(), ToastKind::Info)), true)
                            }
                        }
                        Tool::Split => match self.split_mode_idx {
                            0 => {
                                if range_set.contains(&p32) {
                                    (p, 0, Some(("Keep".to_owned(), ToastKind::Success)), false)
                                } else {
                                    (p, 0, Some(("Skip".to_owned(), ToastKind::Info)), true)
                                }
                            }
                            1 => (p, 0, Some((format!("File {}", p), ToastKind::Info)), false),
                            2 => {
                                let n = self.split_every_n.max(1) as usize;
                                let chunk = (p - 1) / n + 1;
                                (
                                    p,
                                    0,
                                    Some((format!("Part {}", chunk), ToastKind::Info)),
                                    false,
                                )
                            }
                            3 => (p, 0, Some(("By Size".to_owned(), ToastKind::Info)), false),
                            4 => (p, 0, Some(("Bookmark".to_owned(), ToastKind::Info)), false),
                            _ => (p, 0, None, false),
                        },
                        _ => (p, 0, None, false),
                    }
                })
                .collect()
        };

        let total_display = display_pages.len();
        let max_px_cap = self.current_preview_max_width();
        let dpi = ui.ctx().pixels_per_point();
        let mut to_request: Vec<(usize, u32)> = Vec::new();

        Self::framed_panel(ui, width, |ui| {
            ui_kit::page_strip_header(ui, "Preview", total_display, &mut self.preview_zoom);
            ui.add_space(SP_8);

            if self.pending_inspect.is_some() && total_display == 0 {
                ui.vertical_centered(|ui| {
                    ui.add_space(SP_32);
                    ui.label(theme::type_caption("Inspecting PDF pages…", t));
                    ui.add_space(SP_32);
                });
                return;
            }
            if let Some(err) = &self.preview_error {
                ui.label(theme::type_caption(
                    format!("Preview unavailable: {}", err),
                    t,
                ));
                return;
            }
            if total_display == 0 {
                ui.label(theme::type_muted("No pages to preview.", t));
                return;
            }

            let base_w = (width - SP_32 - SP_24).clamp(180.0, 620.0);
            let max_w = (base_w * self.preview_zoom).clamp(160.0, 960.0);
            let max_h = (460.0 * self.preview_zoom).clamp(240.0, 920.0);
            let scroll_h = (ui.available_height() - SP_24).clamp(240.0, 760.0);
            let avail_page_sizes = self
                .single_info
                .as_ref()
                .map(|i| i.page_sizes_pt.clone())
                .unwrap_or_default();
            let active_tool = self.active_tool;
            let wm_text = self.wm_text.clone();
            let wm_has_img = self.wm_image.is_some();
            let wm_color = self.wm_color;
            let wm_opacity = self.wm_opacity;
            let wm_font_size = self.wm_font_size;
            let wm_angle = self.wm_angle;
            let wm_pos = self.wm_position;
            let pn_pos = self.pn_position;
            let pn_fmt = self.pn_format;
            let pn_start = self.pn_start;
            let pn_font_size = self.pn_font_size;
            let pn_margin = self.pn_margin;
            let crop_l = self.crop_left;
            let crop_r = self.crop_right;
            let crop_t = self.crop_top;
            let crop_b = self.crop_bottom;
            let sig_page = self.sig_page;
            let sig_w_pt = self.sig_width_pt;
            let sig_aspect = self.sig_aspect;
            let sig_x = self.sig_x_pct;
            let sig_y = self.sig_y_pct;
            let mut clicked_display_idx: Option<usize> = None;

            egui::ScrollArea::both()
                .id_salt((
                    "pdf_live_scroll_preview_v2",
                    &self.single_pdf,
                    self.active_tool,
                ))
                .drag_to_scroll(false)
                .max_height(scroll_h)
                .min_scrolled_height(280.0)
                .auto_shrink([true, true])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                .show(ui, |ui| {
                    for (display_idx, (orig_page_1based, rotation_deg, badge, dimmed)) in
                        display_pages.iter().enumerate()
                    {
                        let tex_idx = orig_page_1based.saturating_sub(1);
                        let is_selected = is_organize && self.preview_page_idx == display_idx;

                        // Subtle header line above page
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("Page {}", orig_page_1based))
                                    .font(theme::font_caption())
                                    .strong()
                                    .color(if is_selected {
                                        t.accent
                                    } else {
                                        t.text_secondary
                                    }),
                            );
                            if let Some((ref tag, kind)) = badge {
                                let (fg, bg, bd) = match kind {
                                    ToastKind::Success => {
                                        (t.success, t.success_bg, t.success_border)
                                    }
                                    ToastKind::Error => (t.error, t.error_bg, t.error_border),
                                    ToastKind::Warning => {
                                        (t.warning, t.warning_bg, t.warning_border)
                                    }
                                    ToastKind::Info => {
                                        (t.text_secondary, t.surface_subtle, t.border)
                                    }
                                };
                                ui_kit::badge_pill(ui, tag, fg, bg, bd);
                            }
                        });
                        ui.add_space(SP_4);

                        let (pw, ph) = avail_page_sizes
                            .get(tex_idx)
                            .copied()
                            .unwrap_or((595.28, 841.89));
                        let cached_tex = self.lazy_page_tex(tex_idx, {
                            let approx_w = (max_w * dpi).round() as u32;
                            (((approx_w + 127) / 128) * 128).clamp(384, max_px_cap)
                        });
                        let (raw_w, raw_h) = if let Some(tex) = cached_tex {
                            let [tw, th] = tex.size();
                            if rotation_deg % 180 != 0 {
                                (th as f32, tw as f32)
                            } else {
                                (tw as f32, th as f32)
                            }
                        } else if rotation_deg % 180 != 0 {
                            (ph, pw)
                        } else {
                            (pw, ph)
                        };
                        let scale = (max_w / raw_w.max(1.0)).min(max_h / raw_h.max(1.0));
                        let draw_size = Vec2::new(raw_w * scale, raw_h * scale);

                        let (outer_rect, resp) = ui.allocate_exact_size(
                            Vec2::new(
                                ui.available_width().max(draw_size.x + 8.0),
                                draw_size.y + 8.0,
                            ),
                            Sense::click(),
                        );
                        if resp.clicked() && is_organize {
                            clicked_display_idx = Some(display_idx);
                        }
                        let page_rect = Rect::from_center_size(outer_rect.center(), draw_size);

                        let desired_px = (draw_size.x * dpi).round() as u32;
                        let bucket_px = (((desired_px + 127) / 128) * 128).clamp(384, max_px_cap);
                        if ui.is_rect_visible(outer_rect) {
                            let have_exact = self.lazy_preview_cache.contains_key(&(
                                self.active_doc_request_id,
                                tex_idx,
                                bucket_px,
                            ));
                            if !have_exact {
                                to_request.push((tex_idx, bucket_px));
                            }
                        }

                        // Paper surface background (always white for PDF ink readability)
                        ui.painter().rect_filled(page_rect, 2.0, Color32::WHITE);
                        if let Some(tex) = cached_tex {
                            let uv_tl = Pos2::new(0.0, 0.0);
                            let uv_tr = Pos2::new(1.0, 0.0);
                            let uv_br = Pos2::new(1.0, 1.0);
                            let uv_bl = Pos2::new(0.0, 1.0);
                            let [u0, u1, u2, u3] = match rotation_deg.rem_euclid(360) {
                                90 => [uv_bl, uv_tl, uv_tr, uv_br],
                                180 => [uv_br, uv_bl, uv_tl, uv_tr],
                                270 => [uv_tr, uv_br, uv_bl, uv_tl],
                                _ => [uv_tl, uv_tr, uv_br, uv_bl],
                            };
                            let tint = if *dimmed {
                                Color32::from_rgba_unmultiplied(255, 255, 255, 110)
                            } else {
                                Color32::WHITE
                            };
                            let mut mesh = egui::Mesh::with_texture(tex.id());
                            mesh.vertices.push(egui::epaint::Vertex {
                                pos: page_rect.left_top(),
                                uv: u0,
                                color: tint,
                            });
                            mesh.vertices.push(egui::epaint::Vertex {
                                pos: page_rect.right_top(),
                                uv: u1,
                                color: tint,
                            });
                            mesh.vertices.push(egui::epaint::Vertex {
                                pos: page_rect.right_bottom(),
                                uv: u2,
                                color: tint,
                            });
                            mesh.vertices.push(egui::epaint::Vertex {
                                pos: page_rect.left_bottom(),
                                uv: u3,
                                color: tint,
                            });
                            mesh.add_triangle(0, 1, 2);
                            mesh.add_triangle(0, 2, 3);
                            ui.painter().add(egui::Shape::mesh(mesh));
                        } else if let Some(err) =
                            self.lazy_errors
                                .get(&(self.active_doc_request_id, tex_idx, bucket_px))
                        {
                            ui.scope_builder(
                                egui::UiBuilder::new().max_rect(page_rect.shrink(8.0)),
                                |ui| {
                                    ui.set_clip_rect(ui.clip_rect().intersect(page_rect));
                                    ui.label(egui::RichText::new(err).color(Color32::BLACK));
                                },
                            );
                        } else {
                            // Calm skeleton placeholder while page renders lazily
                            ui.painter()
                                .rect_filled(page_rect.shrink(2.0), 2.0, t.surface_subtle);
                            let lw = page_rect.width() * 0.6;
                            let x0 = page_rect.left() + page_rect.width() * 0.2;
                            for (k, frac) in [0.85, 0.95, 0.7, 0.9].iter().enumerate() {
                                let y = page_rect.top() + SP_32 + (k as f32) * SP_16;
                                if y + 8.0 < page_rect.bottom() {
                                    ui.painter().rect_filled(
                                        Rect::from_min_size(
                                            Pos2::new(x0, y),
                                            Vec2::new(lw * frac, 6.0),
                                        ),
                                        CornerRadius::same(3),
                                        t.border,
                                    );
                                }
                            }
                        }

                        let border_col = if is_selected {
                            t.accent
                        } else if *dimmed {
                            t.border
                        } else {
                            t.border_strong
                        };
                        ui.painter().rect_stroke(
                            page_rect,
                            2.0,
                            Stroke::new(if is_selected { 2.0_f32 } else { 1.0_f32 }, border_col),
                            StrokeKind::Middle,
                        );

                        // Live Tool-Specific Overlays
                        match active_tool {
                            Tool::Watermark => {
                                let in_range = wm_range_set
                                    .as_ref()
                                    .map(|s| s.contains(&(*orig_page_1based as u32)))
                                    .unwrap_or(true);
                                if in_range {
                                    let alpha = (wm_opacity.clamp(0.05, 1.0) * 230.0) as u8;
                                    let col = Color32::from_rgba_unmultiplied(
                                        (wm_color[0].clamp(0.0, 1.0) * 255.0) as u8,
                                        (wm_color[1].clamp(0.0, 1.0) * 255.0) as u8,
                                        (wm_color[2].clamp(0.0, 1.0) * 255.0) as u8,
                                        alpha,
                                    );
                                    if !wm_text.trim().is_empty() {
                                        let fsize = (wm_font_size
                                            * (page_rect.width() / pw.max(1.0))
                                            * 0.72)
                                            .clamp(10.0, 44.0);
                                        let angle_rad = -wm_angle.to_radians();
                                        let positions: Vec<Pos2> = match wm_pos {
                                            pdf_engine::WatermarkPosition::Center => {
                                                vec![page_rect.center()]
                                            }
                                            pdf_engine::WatermarkPosition::TopLeft => {
                                                vec![Pos2::new(
                                                    page_rect.left() + page_rect.width() * 0.24,
                                                    page_rect.top() + page_rect.height() * 0.16,
                                                )]
                                            }
                                            pdf_engine::WatermarkPosition::TopRight => {
                                                vec![Pos2::new(
                                                    page_rect.right() - page_rect.width() * 0.24,
                                                    page_rect.top() + page_rect.height() * 0.16,
                                                )]
                                            }
                                            pdf_engine::WatermarkPosition::BottomLeft => {
                                                vec![Pos2::new(
                                                    page_rect.left() + page_rect.width() * 0.24,
                                                    page_rect.bottom() - page_rect.height() * 0.16,
                                                )]
                                            }
                                            pdf_engine::WatermarkPosition::BottomRight => {
                                                vec![Pos2::new(
                                                    page_rect.right() - page_rect.width() * 0.24,
                                                    page_rect.bottom() - page_rect.height() * 0.16,
                                                )]
                                            }
                                            pdf_engine::WatermarkPosition::Tile => {
                                                let mut pts = Vec::new();
                                                for gy in [0.2, 0.5, 0.8] {
                                                    for gx in [0.25, 0.75] {
                                                        pts.push(Pos2::new(
                                                            page_rect.left()
                                                                + page_rect.width() * gx,
                                                            page_rect.top()
                                                                + page_rect.height() * gy,
                                                        ));
                                                    }
                                                }
                                                pts
                                            }
                                        };
                                        let painter = ui.painter().with_clip_rect(page_rect);
                                        for c in positions {
                                            let galley = ui.fonts(|f| {
                                                f.layout_no_wrap(
                                                    wm_text.trim().to_string(),
                                                    egui::FontId::proportional(fsize),
                                                    col,
                                                )
                                            });
                                            let gw = galley.size().x;
                                            let gh = galley.size().y;
                                            let cos_a = angle_rad.cos();
                                            let sin_a = angle_rad.sin();
                                            let pos = Pos2::new(
                                                c.x - ((gw * 0.5) * cos_a - (gh * 0.5) * sin_a),
                                                c.y - ((gw * 0.5) * sin_a + (gh * 0.5) * cos_a),
                                            );
                                            painter.add(
                                                egui::epaint::TextShape::new(pos, galley, col)
                                                    .with_angle(angle_rad),
                                            );
                                        }
                                    }
                                    if wm_has_img {
                                        let ir = Rect::from_center_size(
                                            page_rect.center(),
                                            Vec2::new(66.0, 22.0),
                                        );
                                        ui.painter().rect_filled(
                                            ir,
                                            CornerRadius::same(4),
                                            t.accent_soft.linear_multiply(0.9),
                                        );
                                        ui.painter().rect_stroke(
                                            ir,
                                            CornerRadius::same(4),
                                            Stroke::new(1.0_f32, t.accent),
                                            StrokeKind::Middle,
                                        );
                                        ui.painter().text(
                                            ir.center(),
                                            egui::Align2::CENTER_CENTER,
                                            "IMG STAMP",
                                            theme::font_micro(),
                                            t.accent,
                                        );
                                    }
                                }
                            }
                            Tool::PageNumbers => {
                                let in_range = pn_range_set
                                    .as_ref()
                                    .map(|s| s.contains(&(*orig_page_1based as u32)))
                                    .unwrap_or(true);
                                if in_range {
                                    let num =
                                        pn_start + (*orig_page_1based as u32).saturating_sub(1);
                                    let label = match pn_fmt {
                                        pdf_engine::PageNumberFormat::NumberOnly => {
                                            format!("{}", num)
                                        }
                                        pdf_engine::PageNumberFormat::PageN => {
                                            format!("Page {}", num)
                                        }
                                        pdf_engine::PageNumberFormat::OfTotal => {
                                            format!("{} / {}", num, doc_page_count.max(1))
                                        }
                                    };
                                    let m_px = (pn_margin * (page_rect.height() / ph.max(1.0)))
                                        .clamp(8.0, 48.0);
                                    let f_px =
                                        (pn_font_size * (page_rect.height() / ph.max(1.0)) * 1.1)
                                            .clamp(8.5, 22.0);
                                    let pos = match pn_pos {
                                        pdf_engine::PageNumberPosition::BottomLeft => Pos2::new(
                                            page_rect.left() + m_px + 12.0,
                                            page_rect.bottom() - m_px,
                                        ),
                                        pdf_engine::PageNumberPosition::BottomCenter => Pos2::new(
                                            page_rect.center().x,
                                            page_rect.bottom() - m_px,
                                        ),
                                        pdf_engine::PageNumberPosition::BottomRight => Pos2::new(
                                            page_rect.right() - m_px - 12.0,
                                            page_rect.bottom() - m_px,
                                        ),
                                        pdf_engine::PageNumberPosition::TopLeft => Pos2::new(
                                            page_rect.left() + m_px + 12.0,
                                            page_rect.top() + m_px,
                                        ),
                                        pdf_engine::PageNumberPosition::TopCenter => {
                                            Pos2::new(page_rect.center().x, page_rect.top() + m_px)
                                        }
                                        pdf_engine::PageNumberPosition::TopRight => Pos2::new(
                                            page_rect.right() - m_px - 12.0,
                                            page_rect.top() + m_px,
                                        ),
                                    };
                                    ui.painter().text(
                                        pos,
                                        egui::Align2::CENTER_CENTER,
                                        label,
                                        egui::FontId::proportional(f_px),
                                        Color32::from_rgb(30, 36, 46),
                                    );
                                }
                            }
                            Tool::Crop => {
                                let px_per_pt_x = page_rect.width() / pw.max(1.0);
                                let px_per_pt_y = page_rect.height() / ph.max(1.0);
                                let l = page_rect.left()
                                    + (crop_l.max(0.0) * px_per_pt_x).min(page_rect.width() - 4.0);
                                let r = page_rect.right()
                                    - (crop_r.max(0.0) * px_per_pt_x).min(page_rect.width() - 4.0);
                                let top = page_rect.top()
                                    + (crop_t.max(0.0) * px_per_pt_y).min(page_rect.height() - 4.0);
                                let b = page_rect.bottom()
                                    - (crop_b.max(0.0) * px_per_pt_y).min(page_rect.height() - 4.0);
                                let crop_rect = Rect::from_min_max(
                                    Pos2::new(l.min(r - 4.0), top.min(b - 4.0)),
                                    Pos2::new(r.max(l + 4.0), b.max(top + 4.0)),
                                );
                                ui.painter().rect_stroke(
                                    crop_rect,
                                    0.0,
                                    Stroke::new(1.8_f32, t.error),
                                    StrokeKind::Middle,
                                );
                            }
                            Tool::Sign if sig_page as usize == *orig_page_1based => {
                                let px_per_pt = page_rect.width() / pw.max(1.0);
                                let sw = (sig_w_pt * px_per_pt).clamp(24.0, page_rect.width());
                                let aspect = sig_aspect.unwrap_or(0.35);
                                let sh = (sw * aspect).clamp(12.0, page_rect.height());
                                let sx = page_rect.left()
                                    + (page_rect.width() - sw) * sig_x.clamp(0.0, 1.0);
                                let sy = page_rect.bottom()
                                    - sh
                                    - (page_rect.height() - sh) * sig_y.clamp(0.0, 1.0);
                                let srect =
                                    Rect::from_min_size(Pos2::new(sx, sy), Vec2::new(sw, sh));
                                ui.painter().rect(
                                    srect,
                                    3.0,
                                    t.accent_soft.linear_multiply(0.9),
                                    Stroke::new(1.5_f32, t.accent),
                                    StrokeKind::Middle,
                                );
                                ui.painter().text(
                                    srect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "SIGNATURE",
                                    theme::font_micro(),
                                    t.accent,
                                );
                            }
                            _ => {}
                        }
                        ui.add_space(SP_12);
                    }
                });

            if let Some(d_idx) = clicked_display_idx {
                self.preview_page_idx = d_idx;
            }
        });

        for (pidx, bpx) in to_request {
            self.request_lazy_page(pidx, bpx);
        }
    }

    fn ui_status_overlay(&mut self, ctx: &egui::Context) {
        let status = self.status.clone();
        if matches!(status, StatusMessage::Idle) {
            return;
        }
        let t = theme::tokens(ctx);
        let screen = ctx.screen_rect();
        let width = (screen.width() * 0.36).clamp(310.0, 440.0);
        let out_path = self.last_output_path.clone();
        let mut clear_status = false;
        let mut jump_repair = false;

        if let StatusMessage::Error(err) = &self.status {
            if self.last_error_raw.as_deref() != Some(err.as_str()) {
                crate::config::append_log(self.config.enable_local_log, "ERROR", err);
                self.last_error_raw = Some(err.clone());
            }
        }

        egui::Area::new(egui::Id::new("status_notification_overlay"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-20.0, -20.0))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(t.surface)
                    .stroke(t.hairline())
                    .corner_radius(CornerRadius::same(theme::RADIUS_CARD))
                    .shadow(t.shadow_modal())
                    .inner_margin(Margin::same(SP_8 as i8))
                    .show(ui, |ui| {
                        ui.set_width(width);
                        match &status {
                            StatusMessage::Idle => {}
                            StatusMessage::Info(msg) => {
                                ui_kit::status_banner(ui, ToastKind::Info, msg, "", |ui| {
                                    if ui_kit::ghost_button(ui, "Dismiss", false, true).clicked() {
                                        clear_status = true;
                                    }
                                });
                            }
                            StatusMessage::Success(msg) => {
                                ui_kit::status_banner(ui, ToastKind::Success, "Done", msg, |ui| {
                                    if ui_kit::ghost_button(ui, "Dismiss", false, true).clicked() {
                                        clear_status = true;
                                    }
                                    if let Some(ref p) = out_path {
                                        if ui_kit::secondary_button(ui, "Open Folder", true)
                                            .clicked()
                                        {
                                            #[cfg(windows)]
                                            {
                                                if p.is_dir() {
                                                    let _ = std::process::Command::new(
                                                        "explorer.exe",
                                                    )
                                                    .arg(p)
                                                    .spawn();
                                                } else {
                                                    let _ = std::process::Command::new(
                                                        "explorer.exe",
                                                    )
                                                    .arg(format!("/select,{}", p.display()))
                                                    .spawn();
                                                }
                                            }
                                            #[cfg(not(windows))]
                                            {
                                                let dir = if p.is_dir() {
                                                    p.as_path()
                                                } else {
                                                    p.parent().unwrap_or(p.as_path())
                                                };
                                                let _ = std::process::Command::new("xdg-open")
                                                    .arg(dir)
                                                    .spawn();
                                            }
                                        }
                                        if !p.is_dir()
                                            && ui_kit::primary_button(ui, "Open File", true, false)
                                                .clicked()
                                        {
                                            #[cfg(windows)]
                                            {
                                                let _ = std::process::Command::new("cmd")
                                                    .args([
                                                        "/C",
                                                        "start",
                                                        "",
                                                        &p.to_string_lossy(),
                                                    ])
                                                    .spawn();
                                            }
                                            #[cfg(not(windows))]
                                            {
                                                let _ = std::process::Command::new("xdg-open")
                                                    .arg(p)
                                                    .spawn();
                                            }
                                        }
                                    }
                                });
                            }
                            StatusMessage::Error(err) => {
                                let friendly = crate::config::friendly_error_message(err);
                                let is_corrupt = {
                                    let l = err.to_ascii_lowercase();
                                    l.contains("corrupt")
                                        || l.contains("xref")
                                        || l.contains("trailer")
                                        || l.contains("malformed")
                                        || l.contains("eof")
                                };
                                ui_kit::status_banner(
                                    ui,
                                    ToastKind::Error,
                                    "Something went wrong",
                                    &friendly,
                                    |ui| {
                                        if ui_kit::ghost_button(ui, "Dismiss", false, true)
                                            .clicked()
                                        {
                                            clear_status = true;
                                        }
                                        if ui_kit::secondary_button(ui, "Copy details", true)
                                            .clicked()
                                        {
                                            ui.ctx().copy_text(err.clone());
                                        }
                                        if is_corrupt
                                            && ui_kit::primary_button(
                                                ui,
                                                "Open Repair PDF",
                                                true,
                                                false,
                                            )
                                            .clicked()
                                        {
                                            jump_repair = true;
                                        }
                                    },
                                );
                            }
                        }
                    });
            });

        if jump_repair {
            self.navigate_to(Tool::Repair);
        }
        if clear_status {
            self.status = StatusMessage::Idle;
            self.last_output_path = None;
            self.last_error_raw = None;
        }
    }

    fn paint_category_panel(
        &mut self,
        ui: &mut egui::Ui,
        cat: Category,
        items: &[&ToolCardMeta],
        panel_w: f32,
    ) {
        let t = theme::tokens(ui.ctx());
        let (icon, color) = cat.style(t.dark);
        ui_kit::card(ui, 10, |ui| {
            let inner_w = panel_w - 22.0;
            ui.set_width(inner_w);
            ui.spacing_mut().item_spacing.y = 2.0;
            let (header, _) = ui.allocate_exact_size(Vec2::new(inner_w, 50.0), Sense::hover());
            let p = ui.painter();
            let center = header.left_center() + Vec2::new(22.0, 0.0);
            let soft = ui_kit::lerp_color(t.surface, color, if t.dark { 0.18 } else { 0.10 });
            p.rect_filled(Rect::from_center_size(center, Vec2::splat(36.0)), 10, soft);
            icons::paint_library(p, center, icon, 21.0, color);
            p.text(
                header.left_center() + Vec2::new(51.0, 0.0),
                egui::Align2::LEFT_CENTER,
                cat.title(),
                theme::font_card_title(),
                t.text_primary,
            );
            p.text(
                header.right_center() - Vec2::new(16.0, 0.0),
                egui::Align2::CENTER_CENTER,
                items.len().to_string(),
                theme::font_caption(),
                color,
            );
            ui.add_space(SP_4);
            let (line, _) = ui.allocate_exact_size(Vec2::new(inner_w, 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0.0, t.border_soft);
            ui.add_space(SP_4);

            for meta in items {
                let is_fav = self.favorites.contains(&meta.tool);
                let (row_clicked, star_clicked) = ui_kit::tool_row(
                    ui,
                    ("home_fav", meta.title),
                    inner_w,
                    meta.icon,
                    meta.title,
                    meta.desc,
                    is_fav,
                    color,
                );
                if star_clicked {
                    if is_fav {
                        self.favorites.remove(&meta.tool);
                    } else {
                        self.favorites.insert(meta.tool);
                    }
                    self.sync_config_collections();
                    self.config.save();
                } else if row_clicked {
                    self.navigate_to(meta.tool);
                }
            }
        });
    }

    fn ui_home(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        let avail_w = ui.available_width();

        let q = self.search_query.trim().to_ascii_lowercase();
        let dashboard = q.is_empty() && self.home_filter == HomeFilter::All;
        if dashboard {
            if ui_kit::drop_zone_hero(ui, avail_w) {
                self.pick_single_pdf_async();
            }
            ui.add_space(SP_12);
        }

        // Active PDF preview entry point
        if let Some(active) = self.single_pdf.clone() {
            let fname = active
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("document.pdf");
            let meta_line = if let Some(info) = &self.single_info {
                format!(
                    "{} page{}  \u{2022}  {}",
                    info.page_count,
                    if info.page_count == 1 { "" } else { "s" },
                    pdf_engine::format_bytes(info.file_size_bytes)
                )
            } else {
                "Inspecting\u{2026}".to_string()
            };
            ui_kit::elevated_card(ui, SP_12 as i8, |ui| {
                ui.set_width((avail_w - SP_24 - 2.0).max(200.0));
                ui.horizontal(|ui| {
                    let (ir, _) =
                        ui.allocate_exact_size(Vec2::splat(theme::ICON_CAT), Sense::hover());
                    ui.painter().rect_filled(
                        ir,
                        CornerRadius::same(theme::RADIUS_CONTROL),
                        t.accent_soft,
                    );
                    icons::paint_ui_icon(ui.painter(), ir.shrink(1.0), UiIcon::File, t.accent);
                    ui.add_space(SP_4);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(theme::type_card_title("Active PDF", t));
                        ui.label(theme::type_caption(
                            format!("{fname}  \u{2022}  {meta_line}"),
                            t,
                        ));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui_kit::primary_button_with_icon(
                            ui,
                            Some(UiIcon::Eye),
                            "Preview",
                            true,
                            false,
                        )
                        .on_hover_text("Open the active PDF in View PDF")
                        .clicked()
                        {
                            self.navigate_to(Tool::View);
                        }
                    });
                });
            });
            ui.add_space(SP_24);
        }

        if dashboard {
            ui.label(theme::type_section_title("Quick actions", t));
            ui.add_space(SP_4);
            let actions = [
                (IconKind::Organize, "Organize pages", "Reorder, rotate or delete", Tool::Organize),
                (IconKind::Merge, "Merge PDFs", "Combine files into one", Tool::Merge),
                (IconKind::Compress, "Compress PDF", "Reduce file size", Tool::Compress),
                (IconKind::PdfToImages, "PDF to images", "Export pages as images", Tool::PdfToImages),
            ];
            let cols = if avail_w >= 860.0 { 4 } else { 2 };
            let gap = SP_16;
            let width = ((avail_w + gap) / cols as f32).floor() - gap;
            for row in actions.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for &(icon, title, detail, tool) in row {
                        if ui_kit::quick_action_tile(ui, width, icon, title, detail) {
                            self.navigate_to(tool);
                        }
                    }
                });
            }
            ui.add_space(SP_16);

            // 4. Recent Files (one elevated card, aligned baseline header, grid rows)
            if !self.config.recent_files.is_empty() {
                let recents: Vec<PathBuf> =
                    self.config.recent_files.iter().take(5).cloned().collect();
                for p in &recents {
                    self.request_file_meta(p, true);
                }
                ui_kit::elevated_card(ui, SP_16 as i8, |ui| {
                    ui.set_width((avail_w - SP_32 - 2.0).max(200.0));
                    ui.horizontal(|ui| {
                        ui.label(theme::type_card_title("Recent files", t));
                        ui.label(theme::type_muted(format!("{}", recents.len()), t));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui_kit::ghost_button(ui, "Clear history", false, true).clicked() {
                                self.config.recent_files.clear();
                                self.config.save();
                            }
                        });
                    });
                    ui.add_space(SP_12);
                    let mut open_file: Option<PathBuf> = None;
                    let mut remove_file: Option<PathBuf> = None;
                    for (i, p) in recents.iter().enumerate() {
                        let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("file.pdf");
                        let (meta_txt, badge) = match self.file_meta_cache.get(p) {
                            Some(m) if !m.exists => (
                                "File not found".to_string(),
                                Some(("Missing", ToastKind::Error)),
                            ),
                            Some(m) => {
                                let pages = m
                                    .page_count
                                    .map(|n| format!("{} pp · ", n))
                                    .unwrap_or_default();
                                (
                                    format!("{}{}", pages, pdf_engine::format_bytes(m.size_bytes)),
                                    Some(("Local", ToastKind::Success)),
                                )
                            }
                            None => ("Checking…".to_string(), Some(("Checking", ToastKind::Info))),
                        };
                        let out = ui_kit::file_row(
                            ui,
                            i,
                            recents.len(),
                            fname,
                            &p.display().to_string(),
                            &meta_txt,
                            badge,
                            false,
                        );
                        if out.clicked {
                            if self.file_meta_cache.get(p).is_some_and(|m| m.exists) {
                                open_file = Some(p.clone());
                            } else {
                                self.status = StatusMessage::Error(format!(
                                    "File no longer exists: {}",
                                    p.display()
                                ));
                            }
                        }
                        if out.remove {
                            remove_file = Some(p.clone());
                        }
                        if i + 1 < recents.len() {
                            ui.add_space(SP_8);
                        }
                    }
                    if let Some(p) = remove_file {
                        self.config.recent_files.retain(|x| x != &p);
                        self.config.save();
                    }
                    if let Some(p) = open_file {
                        self.navigate_to(Tool::View);
                        self.load_single_pdf(p);
                    }
                });
                ui.add_space(SP_24);
            }
        }

        // 4. All Tools Section (4-col wide, 2-col medium, 1-col narrow — zero right-edge clip!)
        let header_title = match self.home_filter {
            HomeFilter::All if q.is_empty() => "All tools".to_string(),
            HomeFilter::All => format!("Search results for \"{}\"", self.search_query.trim()),
            HomeFilter::Favorites => "Favorites".to_string(),
            HomeFilter::Recent => "Recent Tools".to_string(),
            HomeFilter::Category(c) => c.title().to_string(),
        };
        ui.label(theme::type_section_title(header_title, t));
        ui.add_space(SP_4);

        let home_filter = self.home_filter;
        let favorites_snapshot = self.favorites.clone();
        let recent_snapshot = self.recent_tools.clone();
        let matches_filter = |m: &&ToolCardMeta| {
            let in_tab = match home_filter {
                HomeFilter::All => true,
                HomeFilter::Favorites => favorites_snapshot.contains(&m.tool),
                HomeFilter::Recent => recent_snapshot.contains(&m.tool),
                HomeFilter::Category(c) => m.cat == c,
            };
            let in_search = q.is_empty()
                || m.title.to_ascii_lowercase().contains(&q)
                || m.desc.to_ascii_lowercase().contains(&q);
            in_tab && in_search
        };

        let show_four_cols = matches!(home_filter, HomeFilter::All) && q.is_empty();
        let col_gap = SP_16;
        if show_four_cols && avail_w >= 1040.0 {
            let cw = ((avail_w - col_gap * 3.0) / 4.0).floor().max(180.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = col_gap;
                for cat in [
                    Category::Organize,
                    Category::Convert,
                    Category::Optimize,
                    Category::Security,
                ] {
                    let items: Vec<&ToolCardMeta> =
                        ALL_TOOLS.iter().filter(|m| m.cat == cat).collect();
                    self.paint_category_panel(ui, cat, &items, cw);
                }
            });
        } else if show_four_cols && avail_w >= 520.0 {
            let cw = ((avail_w - col_gap) * 0.5).floor().max(220.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = col_gap;
                let org: Vec<&ToolCardMeta> = ALL_TOOLS
                    .iter()
                    .filter(|m| m.cat == Category::Organize)
                    .collect();
                let conv: Vec<&ToolCardMeta> = ALL_TOOLS
                    .iter()
                    .filter(|m| m.cat == Category::Convert)
                    .collect();
                self.paint_category_panel(ui, Category::Organize, &org, cw);
                self.paint_category_panel(ui, Category::Convert, &conv, cw);
            });
            ui.add_space(col_gap);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = col_gap;
                let opt: Vec<&ToolCardMeta> = ALL_TOOLS
                    .iter()
                    .filter(|m| m.cat == Category::Optimize)
                    .collect();
                let sec: Vec<&ToolCardMeta> = ALL_TOOLS
                    .iter()
                    .filter(|m| m.cat == Category::Security)
                    .collect();
                self.paint_category_panel(ui, Category::Optimize, &opt, cw);
                self.paint_category_panel(ui, Category::Security, &sec, cw);
            });
        } else {
            let mut any_rendered = false;
            for cat in [
                Category::Organize,
                Category::Convert,
                Category::Optimize,
                Category::Security,
            ] {
                let items: Vec<&ToolCardMeta> = ALL_TOOLS
                    .iter()
                    .filter(|m| m.cat == cat)
                    .filter(matches_filter)
                    .collect();
                if items.is_empty() {
                    continue;
                }
                any_rendered = true;
                self.paint_category_panel(ui, cat, &items, avail_w);
                ui.add_space(col_gap);
            }
            if !any_rendered {
                let (icon, title, desc) = match home_filter {
                    HomeFilter::Favorites => (
                        UiIcon::Star,
                        "No favorite tools yet",
                        "Click the star on any tool to pin it here.",
                    ),
                    HomeFilter::Recent => (
                        UiIcon::Clock,
                        "No recent tools yet",
                        "Tools you open will appear here automatically.",
                    ),
                    _ => (
                        UiIcon::Search,
                        "No matching tools found",
                        "Try a different keyword or clear the search field.",
                    ),
                };
                if ui_kit::empty_state(ui, icon, title, desc, Some("Show all tools")) {
                    self.home_filter = HomeFilter::All;
                    self.search_query.clear();
                }
            }
        }
    }

    fn ui_merge(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Merge,
            "Merge PDF",
            "Combine multiple PDFs into one document.",
        );
        ui.add_space(SP_16);

        let files_snapshot = self.merge_files.clone();
        for p in &files_snapshot {
            self.request_file_meta(p, true);
        }
        while self.merge_ranges.len() < self.merge_files.len() {
            self.merge_ranges.push(String::new());
        }

        // Validate per-file page ranges inline
        let mut invalid_reason: Option<String> = None;
        let mut total_pages = 0usize;
        for (i, p) in self.merge_files.iter().enumerate() {
            let max_p = self.merge_page_counts.get(p).copied().unwrap_or(0);
            let rng = self.merge_ranges.get(i).map(|s| s.trim()).unwrap_or("");
            if rng.is_empty() {
                total_pages += max_p;
            } else if max_p > 0 {
                match pdf_engine::parse_page_ranges(rng, max_p as u32) {
                    Ok(v) => total_pages += v.len(),
                    Err(e) => {
                        if invalid_reason.is_none() {
                            invalid_reason = Some(format!("File {}: {}", i + 1, e));
                        }
                    }
                }
            }
        }
        let can_merge = !self.merge_files.is_empty() && invalid_reason.is_none();

        let file_count = self.merge_files.len();
        let mut merge_err_copy = invalid_reason.clone();
        let mut trigger_save = false;

        ui_kit::tool_workspace(
            ui,
            "Merge Summary",
            |ui| {
                if self.merge_files.is_empty() {
                    let h = ui.available_height().clamp(260.0, 380.0);
                    if ui_kit::drop_zone(
                        ui,
                        ui.available_width(),
                        h,
                        "Drop PDFs here",
                        "Choose two or more PDFs to combine",
                    ) {
                        self.pick_merge_pdfs_async();
                    }
                    } else {
                    ui_kit::toolbar(ui, |ui| {
                        if ui_kit::ghost_button_with_icon(
                            ui,
                            Some(UiIcon::Plus),
                            "Add PDFs",
                            false,
                            true,
                        )
                        .clicked()
                        {
                            self.pick_merge_pdfs_async();
                        }
                        if ui_kit::ghost_button_with_icon(
                            ui,
                            Some(UiIcon::Trash),
                            "Clear all",
                            false,
                            true,
                        )
                        .clicked()
                        {
                            self.pending_clear_queue = Some(ClearQueueKind::Merge);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(theme::type_muted("Drag rows or use arrows to reorder", t));
                        });
                    });
                    ui.add_space(SP_8);

                    let mut swap: Option<(usize, usize)> = None;
                    let mut move_pair: Option<(usize, usize)> = None;
                    let mut remove_idx: Option<usize> = None;
                    let len = self.merge_files.len();

                    let list_height =
                        (ui.ctx().screen_rect().height() - theme::TOPBAR_H - 190.0).max(320.0);
                    egui::ScrollArea::vertical()
                        .id_salt("merge_files_scroll")
                        .max_height(list_height)
                        .min_scrolled_height(list_height)
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show(ui, |ui| {
                            for i in 0..len {
                                let path = self.merge_files[i].clone();
                                let fname = path
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("file.pdf");
                                let meta = self.file_meta_cache.get(&path);
                                let page_cnt =
                                    self.merge_page_counts.get(&path).copied().unwrap_or(0);
                                let size_txt = meta
                                    .map(|m| pdf_engine::format_bytes(m.size_bytes))
                                    .unwrap_or_default();
                                let meta_line = match (page_cnt, size_txt.is_empty()) {
                                    (0, true) => "Inspecting…".to_string(),
                                    (0, false) => size_txt,
                                    (n, true) => format!("{} pp", n),
                                    (n, false) => format!("{} pp · {}", n, size_txt),
                                };
                                let rng_err = {
                                    let r = self.merge_ranges[i].trim();
                                    if !r.is_empty() && page_cnt > 0 {
                                        pdf_engine::parse_page_ranges(r, page_cnt as u32)
                                            .err()
                                            .map(|e| e.to_string())
                                    } else {
                                        None
                                    }
                                };
                                let badge = if meta.is_some_and(|m| !m.exists) {
                                    Some(("Missing", ToastKind::Error))
                                } else {
                                    None
                                };
                                let row_out = ui_kit::file_row(
                                    ui,
                                    i,
                                    len,
                                    fname,
                                    &path.display().to_string(),
                                    &meta_line,
                                    badge,
                                    true,
                                );
                                if row_out.remove {
                                    remove_idx = Some(i);
                                }
                                if row_out.move_up {
                                    swap = Some((i, i - 1));
                                }
                                if row_out.move_down {
                                    swap = Some((i, i + 1));
                                }

                                let row_rect = row_out.rect;
                                let item_rect = row_rect;
                                // Restrict reordering to the file row; the range editor must retain text focus.
                                let drag_resp = ui.interact(
                                    row_rect,
                                    ui.id().with(("merge_drag", i)),
                                    Sense::drag(),
                                );
                                // Keep the range override available through a subtle inline editor.
                                ui.horizontal(|ui| {
                                    ui.add_space(SP_24);
                                    ui.label(theme::type_muted("Pages", t));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.merge_ranges[i])
                                            .hint_text("All pages, e.g. 1-3, 5")
                                            .desired_width(220.0),
                                    );
                                    if let Some(err) = rng_err {
                                        ui.label(theme::type_error(err, t));
                                    }
                                });
                                if drag_resp.drag_started() {
                                    self.merge_drag_idx = Some(i);
                                }
                                if let Some(src) = self.merge_drag_idx {
                                    if src != i && ui.rect_contains_pointer(item_rect) {
                                        ui.painter().line_segment(
                                            [
                                                Pos2::new(item_rect.left(), item_rect.top()),
                                                Pos2::new(item_rect.right(), item_rect.top()),
                                            ],
                                            Stroke::new(2.0_f32, t.accent),
                                        );
                                        if ui.input(|inp| inp.pointer.any_released()) {
                                            move_pair = Some((src, i));
                                        }
                                    }
                                }
                                ui.add_space(SP_8);
                            }
                        });
                    if ui.input(|inp| inp.pointer.any_released()) && move_pair.is_none() {
                        self.merge_drag_idx = None;
                    }
                    if let Some((src, dst)) = move_pair {
                        if src < self.merge_files.len() && dst < self.merge_files.len() {
                            let item = self.merge_files.remove(src);
                            let rng = self.merge_ranges.remove(src);
                            self.merge_files.insert(dst, item);
                            self.merge_ranges.insert(dst, rng);
                        }
                        self.merge_drag_idx = None;
                    }
                    if let Some((a, b)) = swap {
                        self.merge_files.swap(a, b);
                        self.merge_ranges.swap(a, b);
                    }
                    if let Some(r) = remove_idx {
                        self.merge_files.remove(r);
                        self.merge_ranges.remove(r);
                    }
                }
            },
            |ui| {
                ui.label(theme::type_body(
                    format!(
                        "{} file{} queued",
                        file_count,
                        if file_count == 1 { "" } else { "s" }
                    ),
                    t,
                ));
                ui.label(theme::type_body_strong(
                    format!("Total pages: {}", total_pages),
                    t,
                ));
                ui.add_space(SP_12);
                ui.label(theme::type_muted(
                    "Files stay on your device. Drag rows to change order, or enter optional per-file page ranges.",
                    t,
                ));
                if let Some(err) = merge_err_copy.take() {
                    ui.add_space(SP_8);
                    ui.label(theme::type_error(err, t));
                }
            },
            |ui| {
                if ui_kit::primary_button(ui, "Merge & Save PDF", can_merge, true).clicked() {
                    trigger_save = true;
                }
            },
        );

        if trigger_save {
            if let Err(err) = self.validate_for_save(Tool::Merge) {
                self.status = StatusMessage::Error(err);
            } else {
                self.save_pdf_dialog(DialogTarget::SaveMerge, "merged.pdf");
            }
        }
    }

    fn ui_split(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Split,
            "Split PDF",
            "Split by page range, burst every page, every N pages, file size, or bookmarks.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_section_title("Split Mode", t));
                    ui.add_space(SP_8);
                    let modes = [
                        (0, "Page Ranges", "Extract specific pages (e.g. 1-3, 5)"),
                        (
                            1,
                            "Burst All Pages",
                            "Export every page as an individual PDF",
                        ),
                        (2, "Every N Pages", "Split into fixed-size page chunks"),
                        (
                            3,
                            "By File Size",
                            "Approximate target max size per file (KB)",
                        ),
                        (4, "By Bookmarks", "Split at top-level PDF outline chapters"),
                    ];
                    for (idx, title, desc) in modes {
                        if Self::option_tile(ui, this.split_mode_idx == idx, title, desc) {
                            this.split_mode_idx = idx;
                            this.split_burst_all = idx == 1;
                        }
                        ui.add_space(SP_4);
                    }
                    ui.add_space(SP_12);
                    match this.split_mode_idx {
                        0 => {
                            let err = this.single_info.as_ref().and_then(|info| {
                                if this.page_ranges.trim().is_empty() {
                                    None
                                } else {
                                    pdf_engine::parse_page_ranges(
                                        &this.page_ranges,
                                        info.page_count as u32,
                                    )
                                    .err()
                                    .map(|e| e.to_string())
                                }
                            });
                            ui_kit::text_input(
                                ui,
                                "Page ranges",
                                &mut this.page_ranges,
                                "e.g. 1-3, 5, 7-9",
                                Some("Only selected pages will be saved."),
                                err.as_deref(),
                            );
                        }
                        2 => {
                            ui.add(
                                egui::DragValue::new(&mut this.split_every_n)
                                    .range(1..=500)
                                    .prefix("Pages per file: "),
                            );
                        }
                        3 => {
                            ui.add(
                                egui::DragValue::new(&mut this.split_size_kb)
                                    .range(64..=100_000)
                                    .prefix("Max KB per file: "),
                            );
                        }
                        4 => {
                            let bm_cnt = this
                                .single_info
                                .as_ref()
                                .map(|i| i.bookmarks.len())
                                .unwrap_or(0);
                            if bm_cnt > 0 {
                                ui.label(theme::type_caption(
                                    format!("{} bookmark(s) detected.", bm_cnt),
                                    t,
                                ));
                            } else {
                                ui.label(theme::type_error("No bookmarks found in this PDF.", t));
                            }
                        }
                        _ => {}
                    }
                    ui.add_space(SP_16);
                    let lbl = if this.split_mode_idx == 0 {
                        "Split & Save PDF"
                    } else {
                        "Choose Folder & Split"
                    };
                    let can_go = this.single_pdf.is_some()
                        && (this.split_mode_idx != 0
                            || this.validate_for_save(Tool::Split).is_ok());
                    if ui_kit::primary_button(ui, lbl, can_go, true).clicked() {
                        if this.split_mode_idx == 0 {
                            if let Err(err) = this.validate_for_save(Tool::Split) {
                                this.status = StatusMessage::Error(err);
                            } else {
                                this.save_pdf_dialog(DialogTarget::SaveSplit, "split.pdf");
                            }
                        } else if let Err(err) = this.require_single_pdf() {
                            this.status = StatusMessage::Error(err);
                        } else if this.split_mode_idx == 1 {
                            this.pick_folder_dialog(DialogTarget::BurstDir);
                        } else {
                            this.pick_folder_dialog(DialogTarget::SplitOutDir);
                        }
                    }
                });
            },
        );
    }

    fn ui_compress(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Compress,
            "Compress PDF",
            "Shrink PDFs offline with quality slider and target file size.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_section_title("Compression Level", t));
                    ui.add_space(SP_8);
                    if Self::option_tile(
                        ui,
                        !this.compress_use_custom && this.compress_level == CompressionLevel::Low,
                        "Low Compression",
                        "Lossless stream cleanup only",
                    ) {
                        this.compress_use_custom = false;
                        this.compress_level = CompressionLevel::Low;
                        this.compress_quality = 90;
                    }
                    ui.add_space(SP_4);
                    if Self::option_tile(
                        ui,
                        !this.compress_use_custom
                            && this.compress_level == CompressionLevel::Medium,
                        "Medium (Recommended)",
                        "Prunes unused objects & optimizes images",
                    ) {
                        this.compress_use_custom = false;
                        this.compress_level = CompressionLevel::Medium;
                        this.compress_quality = 78;
                    }
                    ui.add_space(SP_4);
                    if Self::option_tile(
                        ui,
                        !this.compress_use_custom && this.compress_level == CompressionLevel::High,
                        "High Compression",
                        "Maximum compression + strips metadata",
                    ) {
                        this.compress_use_custom = false;
                        this.compress_level = CompressionLevel::High;
                        this.compress_quality = 58;
                    }
                    ui.add_space(SP_12);
                    ui.horizontal(|ui| {
                        ui.label(theme::type_body("Custom quality & downsampling", t));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui_kit::toggle_switch(ui, &mut this.compress_use_custom, true);
                        });
                    });
                    if this.compress_use_custom {
                        ui.add_space(SP_4);
                        ui.add(
                            egui::Slider::new(&mut this.compress_quality, 20..=95)
                                .text("JPEG quality"),
                        );
                        ui.add(
                            egui::Slider::new(&mut this.compress_max_dim, 600..=2400)
                                .text("Max image px"),
                        );
                        ui.checkbox(&mut this.compress_strip_meta, "Strip metadata");
                    }
                    ui.add_space(SP_8);
                    ui.horizontal(|ui| {
                        ui.label(theme::type_body("Target max file size (KB)", t));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui_kit::toggle_switch(ui, &mut this.compress_target_kb_enabled, true);
                        });
                    });
                    if this.compress_target_kb_enabled {
                        ui.add(
                            egui::DragValue::new(&mut this.compress_target_kb)
                                .range(50..=50_000)
                                .suffix(" KB"),
                        );
                    }
                    if let Some(ref path) = this.single_pdf {
                        let orig = this
                            .single_info
                            .as_ref()
                            .map(|i| i.file_size_bytes)
                            .unwrap_or(0);
                        let est = match &this.compress_est_cache {
                            Some((cp, cq, val)) if cp == path && *cq == this.compress_quality => {
                                *val
                            }
                            _ => {
                                let v = pdf_engine::estimate_compressed_size_bytes(
                                    path,
                                    this.compress_quality,
                                );
                                this.compress_est_cache =
                                    Some((path.clone(), this.compress_quality, v));
                                v
                            }
                        };
                        if orig > 0 {
                            ui.add_space(SP_8);
                            ui.label(theme::type_muted(
                                format!(
                                    "Estimated: {} → ~{} (rough preview)",
                                    pdf_engine::format_bytes(orig),
                                    pdf_engine::format_bytes(est)
                                ),
                                t,
                            ));
                        }
                    }
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(
                        ui,
                        "Compress & Save",
                        this.single_pdf.is_some(),
                        true,
                    )
                    .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::Compress) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveCompress, "compressed.pdf");
                        }
                    }
                });
            },
        );
    }

    fn push_organize_undo(&mut self) {
        self.organize_undo.push(self.organize_pages.clone());
        if self.organize_undo.len() > 50 {
            self.organize_undo.remove(0);
        }
        self.organize_redo.clear();
    }

    fn organize_preview(&mut self, ui: &mut egui::Ui, width: f32, height: f32) {
        let t = theme::tokens(ui.ctx());
        let count = self.organize_pages.len();
        self.preview_page_idx = self.preview_page_idx.min(count.saturating_sub(1));
        let Some(page) = self.organize_pages.get(self.preview_page_idx).cloned() else {
            ui.spinner();
            return;
        };
        let index = page.original_page as usize - 1;
        let zoom_id = ui.id().with("organize_zoom");
        let mut zoom = ui
            .data(|data| data.get_temp::<bool>(zoom_id))
            .unwrap_or(false);
        ui.horizontal(|ui| {
            ui.label(theme::type_card_title(
                format!("Page {} of {count}", self.preview_page_idx + 1),
                t,
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui_kit::secondary_button(ui, if zoom { "Fit page" } else { "Zoom in" }, true)
                    .clicked()
                {
                    zoom = !zoom;
                    ui.data_mut(|data| data.insert_temp(zoom_id, zoom));
                }
            });
        });
        let viewport = Vec2::new(width, (height - 112.0).max(150.0));
        let resolution = self.current_preview_max_width() * if zoom { 2 } else { 1 };
        self.request_lazy_page(index, resolution);
        let (rect, _) = ui.allocate_exact_size(viewport, Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), t.surface_subtle);
        let error = self
            .lazy_errors
            .get(&(self.active_doc_request_id, index, resolution));
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect.shrink(8.0)), |ui| {
            if let Some(err) = error {
                ui.label(err);
            } else if let Some(tex) = self.lazy_page_tex(index, resolution) {
                let bounds = ui.available_rect_before_wrap();
                let fitted = ui_kit::pdf_page_rect(bounds, tex.size_vec2(), page.rotation_delta);
                let size = if zoom {
                    (fitted.size() * 2.0).max(bounds.size())
                } else {
                    bounds.size()
                };
                egui::ScrollArea::both()
                    .id_salt((self.active_doc_request_id, index, zoom))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let (canvas, _) = ui.allocate_exact_size(size, Sense::hover());
                        ui_kit::paint_pdf_page(ui.painter(), canvas, tex, page.rotation_delta);
                    });
            } else {
                ui.centered_and_justified(|ui| {
                    ui.spinner();
                });
            }
        });
        ui.horizontal(|ui| {
            let ready = self.processing.is_none() && self.pending_overwrite.is_none();
            if ui_kit::primary_button(ui, "Save", ready, false).clicked() {
                self.trigger_active_tool_save();
            }
            if ui_kit::secondary_button(ui, "Save as copy", ready).clicked() {
                if let Err(err) = self.validate_for_save(Tool::Organize) {
                    self.status = StatusMessage::Error(err);
                } else {
                    self.save_pdf_dialog(
                        DialogTarget::SaveOrganize(self.active_doc_request_id),
                        "organized.pdf",
                    );
                }
            }
            if width > 430.0 {
                ui.label(theme::type_caption(
                    format!("Original page {}", page.original_page),
                    t,
                ));
            }
            if width > 720.0 {
                let removed = self.preview_total_pages.saturating_sub(count);
                let rotated = self
                    .organize_pages
                    .iter()
                    .filter(|p| p.rotation_delta.rem_euclid(360) != 0)
                    .count();
                ui.label(theme::type_caption(
                    format!("{rotated} rotated · {removed} removed"),
                    t,
                ));
            }
        });
    }

    fn ui_organize(&mut self, ui: &mut egui::Ui) {
        let t = crate::theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Organize,
            "Organize PDFs",
            "Drag thumbnails to reorder, click to select, or press Space to preview.",
        );
        ui.add_space(crate::theme::SP_16);

        // Keyboard Undo / Redo (Ctrl+Z / Ctrl+Y)
        if !ui.ctx().wants_keyboard_input() {
            let (undo_k, redo_k) = ui.ctx().input(|i| {
                (
                    i.modifiers.ctrl && !i.modifiers.shift && i.key_pressed(egui::Key::Z),
                    i.modifiers.ctrl
                        && (i.key_pressed(egui::Key::Y)
                            || (i.modifiers.shift && i.key_pressed(egui::Key::Z))),
                )
            });
            if undo_k {
                if let Some(prev) = self.organize_undo.pop() {
                    self.organize_redo.push(self.organize_pages.clone());
                    self.organize_pages = prev;
                    self.organize_selected.clear();
                }
            } else if redo_k {
                if let Some(next) = self.organize_redo.pop() {
                    self.organize_undo.push(self.organize_pages.clone());
                    self.organize_pages = next;
                    self.organize_selected.clear();
                }
            }
        }

        if self.single_pdf.is_none() {
            let dz_h = ui.available_height().clamp(260.0, 420.0);
            if crate::ui_kit::drop_zone(
                ui,
                ui.available_width(),
                dz_h,
                "Drop a PDF here",
                "Reorder, rotate or remove pages",
            ) {
                self.pick_single_pdf_async();
            }
            return;
        }

        // Boxed file summary header with icon tile and quick replace action
        let (fname, fmeta) = match (&self.single_pdf, &self.single_info) {
            (Some(p), Some(info)) => (
                p.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("document.pdf")
                    .to_string(),
                format!(
                    "{} pages  ·  {}  ·  v{}",
                    info.page_count,
                    pdf_engine::format_bytes(info.file_size_bytes),
                    info.version
                ),
            ),
            (Some(p), None) => (
                p.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("document.pdf")
                    .to_string(),
                "Inspecting document...".to_string(),
            ),
            _ => (String::new(), String::new()),
        };
        let (change_clicked, clear_clicked) = crate::ui_kit::file_header(ui, &fname, &fmeta);
        if change_clicked {
            self.pick_single_pdf_async();
        } else if clear_clicked {
            self.clear_single_pdf();
            return;
        }
        ui.add_space(crate::theme::SP_12);

        // Spacebar large preview modal for selected page
        let space_pressed =
            !ui.ctx().wants_keyboard_input() && ui.ctx().input(|i| i.key_pressed(egui::Key::Space));
        if space_pressed && !self.organize_selected.is_empty() {
            let modal_id = egui::Id::new("org_space_preview_open");
            let cur = ui
                .ctx()
                .data(|d| d.get_temp::<bool>(modal_id))
                .unwrap_or(false);
            ui.ctx().data_mut(|d| d.insert_temp(modal_id, !cur));
        }

        // Two-column page editor: let the canvas keep most of the workspace and
        // prevent minimum column sizes from forcing content off-screen.
        let avail_w = ui.available_width();
        let column_gap = crate::theme::SP_16;
        let left_w = (avail_w * 0.4).clamp(368.0, 620.0).min(avail_w * 0.54);
        let right_w = avail_w - left_w - column_gap;
        let body_h = ui.available_height().max(340.0);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = column_gap;
            // Prioritize the active page before filling the worker queue with thumbnails.
            if let Some(page) = self.organize_pages.get(self.preview_page_idx) {
                self.request_lazy_page(page.original_page as usize - 1, self.current_preview_max_width());
            }
            // LEFT COLUMN: Toolbar + Responsive Thumbnail Grid
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, body_h),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.spacing_mut().item_spacing.x = SP_8;
                    let sel_count = self.organize_selected.len();
                    let can_undo = !self.organize_undo.is_empty();
                    let can_redo = !self.organize_redo.is_empty();
                    let mut bulk_rot: Option<i32> = None;
                    let mut bulk_del = false;
                    let mut do_undo = false;
                    let mut do_redo = false;
                    let mut export_action: Option<SelectedExportAction> = None;

                    crate::ui_kit::toolbar(ui, |ui| {
                        let all = sel_count > 0 && sel_count == self.organize_pages.len();
                        let compact = left_w < 690.0;
                        ui.spacing_mut().item_spacing.x = SP_4;
                        if ui_kit::ghost_button_with_icon(
                            ui,
                            Some(UiIcon::Check),
                            if all { "Deselect all" } else { "Select all" },
                            all,
                            !self.organize_pages.is_empty(),
                        )
                        .clicked()
                        {
                            if all {
                                self.organize_selected.clear();
                            } else {
                                self.organize_selected = (0..self.organize_pages.len()).collect();
                            }
                        }
                        let action = |ui: &mut egui::Ui, icon, label, hint, enabled, danger| {
                            if compact {
                                ui_kit::icon_button(
                                    ui,
                                    32.0,
                                    false,
                                    enabled,
                                    danger,
                                    hint,
                                    |p, r, c| icons::paint_ui_icon(p, r, icon, c),
                                )
                                .clicked()
                            } else if danger {
                                ui_kit::danger_button(ui, label, enabled)
                                    .on_hover_text(hint)
                                    .clicked()
                            } else {
                                ui_kit::ghost_button_with_icon(
                                    ui,
                                    Some(icon),
                                    label,
                                    false,
                                    enabled,
                                )
                                .on_hover_text(hint)
                                .clicked()
                            }
                        };
                        if sel_count > 0 {
                            if !all
                                && action(ui, UiIcon::X, "Clear", "Clear selection", true, false)
                            {
                                self.organize_selected.clear();
                            }
                            if action(
                                ui,
                                UiIcon::RotateLeft,
                                "Rotate",
                                "Rotate selected pages left",
                                true,
                                false,
                            ) {
                                bulk_rot = Some(270);
                            }
                            bulk_del = action(
                                ui,
                                UiIcon::Trash,
                                "Delete",
                                "Delete selected pages",
                                true,
                                true,
                            );
                            ui.menu_button("Export", |ui| {
                                if ui
                                    .button("Export Selected Pages as PDF")
                                    .on_hover_text("Save the selected pages in their current order as a new PDF")
                                    .clicked()
                                {
                                    export_action = Some(SelectedExportAction::Pdf);
                                    ui.close_menu();
                                }
                                ui.separator();
                                ui.menu_button("Other formats", |ui| {
                                    if ui.button("Images (PNG)").clicked() {
                                        export_action = Some(SelectedExportAction::PngImages);
                                        ui.close_menu();
                                    }
                                    if ui.button("Images (JPG)").clicked() {
                                        export_action = Some(SelectedExportAction::JpgImages);
                                        ui.close_menu();
                                    }
                                    if ui.button("Text (.txt)").clicked() {
                                        export_action = Some(SelectedExportAction::Text);
                                        ui.close_menu();
                                    }
                                });
                            })
                            .response
                            .on_hover_text("Export selected pages");
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            do_redo =
                                action(ui, UiIcon::Redo, "Redo", "Redo (Ctrl+Y)", can_redo, false);
                            do_undo =
                                action(ui, UiIcon::Undo, "Undo", "Undo (Ctrl+Z)", can_undo, false);
                        });
                    });

                    if let Some(act) = export_action {
                        self.start_selected_export(act);
                    } else if do_undo {
                        if let Some(prev) = self.organize_undo.pop() {
                            self.organize_redo.push(self.organize_pages.clone());
                            self.organize_pages = prev;
                            self.organize_selected.clear();
                        }
                    } else if do_redo {
                        if let Some(next) = self.organize_redo.pop() {
                            self.organize_undo.push(self.organize_pages.clone());
                            self.organize_pages = next;
                            self.organize_selected.clear();
                        }
                    } else if let Some(deg) = bulk_rot {
                        self.push_organize_undo();
                        for &idx in &self.organize_selected {
                            if let Some(pt) = self.organize_pages.get_mut(idx) {
                                pt.rotation_delta = (pt.rotation_delta + deg) % 360;
                            }
                        }
                    } else if bulk_del {
                        let mut idxs: Vec<usize> = self.organize_selected.iter().copied().collect();
                        idxs.sort_unstable_by(|a, b| b.cmp(a));
                        if idxs.len() < self.organize_pages.len() {
                            self.push_organize_undo();
                            for idx in idxs {
                                if idx < self.organize_pages.len() {
                                    self.organize_pages.remove(idx);
                                }
                            }
                            self.organize_selected.clear();
                            self.organize_last_anchor = None;
                        } else {
                            self.status = StatusMessage::Error(
                                "Cannot delete every page — keep at least one page.".into(),
                            );
                        }
                    }

                    ui.add_space(crate::theme::SP_12);

                    // Responsive Thumbnail Grid inside shared card container
                    let tile_gap = crate::theme::SP_12;
                    let grid_inner_w = (left_w - crate::theme::SP_32 - 2.0).max(200.0);
                    let cols = ((grid_inner_w + tile_gap) / (140.0 + tile_gap))
                        .floor()
                        .max(1.0) as usize;
                    let tile_w = ((grid_inner_w - tile_gap * (cols as f32 - 1.0) - SP_8)
                        / cols as f32)
                        .clamp(112.0, 168.0);
                    let pointer_pos = ui.input(|i| i.pointer.interact_pos());
                    let pointer_released = ui.input(|i| i.pointer.any_released());
                    let mods = ui.input(|i| i.modifiers);

                    let mut drag_move: Option<(usize, usize)> = None;
                    let mut rot_delta: Option<(usize, i32)> = None;
                    let mut del_idx: Option<usize> = None;
                    let mut clicked_idx: Option<usize> = None;
                    let thumb_px = self.current_thumb_width();
                    let mut visible_to_request: Vec<usize> = Vec::new();
                    let org_total = self.organize_pages.len();
                    let org_snapshot = self.organize_pages.clone();
                    let grid_inner_h = (ui.available_height() - SP_32 - 2.0).max(180.0);

                    ui_kit::card(ui, crate::theme::SP_16 as i8, |ui| {
                        ui.set_width(grid_inner_w);
                        ui.set_min_height(grid_inner_h);
                        egui::ScrollArea::vertical()
                            .id_salt(("organize_grid_scroll_v2", &self.single_pdf))
                            .drag_to_scroll(false)
                            .max_height(grid_inner_h)
                            .auto_shrink([false, true])
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                            )
                            .show(ui, |ui| {
                                let mut i = 0usize;
                                while i < org_total {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = tile_gap;
                                        for _col in 0..cols {
                                            if i >= org_total {
                                                break;
                                            }
                                            let pt = &org_snapshot[i];
                                            let tex_idx =
                                                pt.original_page.saturating_sub(1) as usize;
                                            let tex = self.lazy_page_tex(tex_idx, thumb_px);
                                            let selected = self.organize_selected.contains(&i)
                                                || (self.organize_selected.is_empty() && self.preview_page_idx == i);
                                            let is_dragging = self.organize_drag_idx == Some(i)
                                                || (self.organize_selected.contains(&i)
                                                    && self
                                                        .organize_drag_idx
                                                        .is_some_and(|d| self.organize_selected.contains(&d)));

                                            let out = ui_kit::thumbnail_tile(
                                                ui,
                                                ("org_tile", i, pt.original_page),
                                                tile_w,
                                                tex,
                                                pt.original_page,
                                                pt.rotation_delta,
                                                selected,
                                                is_dragging,
                                            );
                                            if ui.is_rect_visible(out.resp.rect) && tex.is_none() {
                                                visible_to_request.push(tex_idx);
                                            }

                                            if out.resp.drag_started() {
                                                self.organize_drag_idx = Some(i);
                                            }
                                            if let Some(from) = self.organize_drag_idx {
                                                if let Some(pp) = pointer_pos {
                                                    if out.resp.rect.contains(pp) && from != i {
                                                        ui.painter().line_segment(
                                                            [
                                                                out.resp.rect.left_top(),
                                                                out.resp.rect.left_bottom(),
                                                            ],
                                                            Stroke::new(2.5_f32, t.accent),
                                                        );
                                                        if pointer_released {
                                                            drag_move = Some((from, i));
                                                        }
                                                    }
                                                }
                                            }
                                            if out.clicked {
                                                clicked_idx = Some(i);
                                            }
                                            if out.rotate_left {
                                                rot_delta = Some((i, 270));
                                            }
                                            if out.rotate_right {
                                                rot_delta = Some((i, 90));
                                            }
                                            if out.delete {
                                                del_idx = Some(i);
                                            }
                                            i += 1;
                                        }
                                    });
                                    ui.add_space(SP_12);
                                }
                            });
                    });

                    for pidx in visible_to_request {
                        self.request_lazy_page(pidx, thumb_px);
                    }

                    if pointer_released {
                        self.organize_drag_idx = None;
                    }
                    if let Some(ci) = clicked_idx {
                        if mods.shift {
                            if let Some(anchor) = self.organize_last_anchor {
                                let lo = anchor.min(ci);
                                let hi = anchor.max(ci);
                                for k in lo..=hi {
                                    self.organize_selected.insert(k);
                                }
                            } else {
                                self.organize_selected.insert(ci);
                                self.organize_last_anchor = Some(ci);
                            }
                        } else if mods.ctrl || mods.command {
                            if !self.organize_selected.remove(&ci) {
                                self.organize_selected.insert(ci);
                            }
                            self.organize_last_anchor = Some(ci);
                        } else {
                            self.organize_selected.clear();
                            self.organize_selected.insert(ci);
                            self.organize_last_anchor = Some(ci);
                        }
                        self.preview_page_idx = ci;
                    }
                    if let Some((from, to)) = drag_move {
                        let before = self.organize_pages.clone();
                        if let Some(insert_at) = reorder_organize_pages(
                            &mut self.organize_pages,
                            &mut self.organize_selected,
                            from,
                            to,
                        ) {
                            self.organize_undo.push(before);
                            if self.organize_undo.len() > 50 {
                                self.organize_undo.remove(0);
                            }
                            self.organize_redo.clear();
                            self.preview_page_idx = insert_at;
                            self.organize_last_anchor = Some(insert_at);
                        }
                    } else if let Some((i, d)) = rot_delta {
                        self.push_organize_undo();
                        self.preview_page_idx = i;
                        self.organize_pages[i].rotation_delta =
                            (self.organize_pages[i].rotation_delta + d) % 360;
                    } else if let Some(d) = del_idx {
                        if self.organize_pages.len() > 1 {
                            self.push_organize_undo();
                            self.organize_pages.remove(d);
                            self.organize_selected.clear();
                            self.organize_last_anchor = None;
                            if d < self.preview_page_idx {
                                self.preview_page_idx -= 1;
                            }
                        } else {
                            self.status = StatusMessage::Error(
                                "Cannot delete the last remaining page.".into(),
                            );
                        }
                    }
                },
            );

            ui.allocate_ui_with_layout(
                Vec2::new(right_w, body_h),
                Layout::top_down(Align::LEFT),
                |ui| self.organize_preview(ui, right_w, body_h),
            );
        });

        // Spacebar large preview modal (lazy hi-res render for ANY page, including 41+)
        let modal_id = egui::Id::new("org_space_preview_open");
        let show_modal = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(modal_id))
            .unwrap_or(false);
        if show_modal {
            if let Some(&sel_idx) = self.organize_selected.iter().min() {
                if let Some(pt) = self.organize_pages.get(sel_idx).cloned() {
                    let hi_w = self.current_preview_max_width();
                    let tex_idx = pt.original_page.saturating_sub(1) as usize;
                    let mut close_modal = false;
                    let texture = self.lazy_page_tex(tex_idx, hi_w);
                    ui_kit::modal_card(ui.ctx(), "org_space_preview_modal", 520.0, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(theme::type_section_title(
                                format!("Page {}", pt.original_page),
                                t,
                            ));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui_kit::icon_button(
                                    ui,
                                    28.0,
                                    false,
                                    true,
                                    false,
                                    "Close (Esc / Space)",
                                    |p, r, c| {
                                        icons::paint_ui_icon(p, r, UiIcon::X, c);
                                    },
                                )
                                .clicked()
                                {
                                    close_modal = true;
                                }
                            });
                        });
                        ui.add_space(SP_12);
                        if let Some(tex) = texture {
                            let size = Vec2::new(
                                ui.available_width(),
                                (ui.ctx().screen_rect().height() * 0.7).min(720.0),
                            );
                            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                            ui_kit::paint_pdf_page(ui.painter(), rect, tex, pt.rotation_delta);
                        } else if let Some(err) =
                            self.lazy_errors
                                .get(&(self.active_doc_request_id, tex_idx, hi_w))
                        {
                            ui.label(err);
                        } else {
                            ui.label(theme::type_caption("Rendering high-resolution preview…", t));
                        }
                    });
                    if texture.is_none() {
                        self.request_lazy_page(tex_idx, hi_w);
                    }
                    if close_modal {
                        ui.ctx().data_mut(|d| d.insert_temp(modal_id, false));
                    }
                }
            }
        }
    }

    fn ui_rotate(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Rotate,
            "Rotate PDF Pages",
            "Rotate all or selected pages by 90, 180, or 270 degrees.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    let err = this.single_info.as_ref().and_then(|info| {
                        if this.page_ranges.trim().is_empty() {
                            None
                        } else {
                            pdf_engine::parse_page_ranges(&this.page_ranges, info.page_count as u32)
                                .err()
                                .map(|e| e.to_string())
                        }
                    });
                    ui_kit::text_input(
                        ui,
                        "Pages (blank = all)",
                        &mut this.page_ranges,
                        "All pages",
                        None,
                        err.as_deref(),
                    );
                    ui.add_space(SP_12);
                    ui.label(theme::type_section_title("Rotation Angle", t));
                    ui.add_space(SP_8);
                    if Self::option_tile(
                        ui,
                        this.bulk_rotate_deg == 90,
                        "90° Clockwise",
                        "Quarter turn right",
                    ) {
                        this.bulk_rotate_deg = 90;
                    }
                    ui.add_space(SP_4);
                    if Self::option_tile(
                        ui,
                        this.bulk_rotate_deg == 180,
                        "180° Flip",
                        "Upside down",
                    ) {
                        this.bulk_rotate_deg = 180;
                    }
                    ui.add_space(SP_4);
                    if Self::option_tile(
                        ui,
                        this.bulk_rotate_deg == 270,
                        "270° (90° Counter-Clockwise)",
                        "Quarter turn left",
                    ) {
                        this.bulk_rotate_deg = 270;
                    }
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(
                        ui,
                        "Rotate & Save",
                        this.single_pdf.is_some() && err.is_none(),
                        true,
                    )
                    .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::Rotate) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveRotate, "rotated.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_remove_pages(&mut self, ui: &mut egui::Ui) {
        ui_kit::tool_header(
            ui,
            IconKind::Remove,
            "Remove PDF Pages",
            "Delete specific page ranges from a PDF.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    let err = this.single_info.as_ref().and_then(|info| {
                        pdf_engine::validate_remove_ranges(
                            &this.page_ranges,
                            info.page_count as u32,
                        )
                        .err()
                        .map(|e| e.to_string())
                    });
                    ui_kit::text_input(
                        ui,
                        "Pages to remove",
                        &mut this.page_ranges,
                        "e.g. 2, 4-6",
                        Some("At least one page must remain."),
                        err.as_deref(),
                    );
                    ui.add_space(SP_16);
                    let can_go = this.single_pdf.is_some()
                        && err.is_none()
                        && !this.page_ranges.trim().is_empty();
                    if ui_kit::primary_button(ui, "Remove & Save", can_go, true).clicked() {
                        if let Err(err) = this.validate_for_save(Tool::RemovePages) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveRemove, "trimmed.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_extract_pages(&mut self, ui: &mut egui::Ui) {
        ui_kit::tool_header(
            ui,
            IconKind::Extract,
            "Extract PDF Pages",
            "Save only the selected page ranges into a new PDF.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    let err = this.single_info.as_ref().and_then(|info| {
                        pdf_engine::validate_extract_ranges(
                            &this.page_ranges,
                            info.page_count as u32,
                        )
                        .err()
                        .map(|e| e.to_string())
                    });
                    ui_kit::text_input(
                        ui,
                        "Pages to extract",
                        &mut this.page_ranges,
                        "e.g. 1-3, 7",
                        None,
                        err.as_deref(),
                    );
                    ui.add_space(SP_16);
                    let can_go = this.single_pdf.is_some()
                        && err.is_none()
                        && !this.page_ranges.trim().is_empty();
                    if ui_kit::primary_button(ui, "Extract & Save", can_go, true).clicked() {
                        if let Err(err) = this.validate_for_save(Tool::ExtractPages) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveExtract, "extracted.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_sort_pages(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Sort,
            "Sort PDF Pages",
            "Reverse page order or group odd/even pages.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_section_title("Sort Order", t));
                    ui.add_space(SP_8);
                    if Self::option_tile(
                        ui,
                        this.sort_mode == SortMode::Reverse,
                        "Reverse Order",
                        "Flip last page to first",
                    ) {
                        this.sort_mode = SortMode::Reverse;
                    }
                    ui.add_space(SP_4);
                    if Self::option_tile(
                        ui,
                        this.sort_mode == SortMode::OddFirst,
                        "Odd Pages First",
                        "Pages 1, 3, 5... followed by 2, 4, 6...",
                    ) {
                        this.sort_mode = SortMode::OddFirst;
                    }
                    ui.add_space(SP_4);
                    if Self::option_tile(
                        ui,
                        this.sort_mode == SortMode::EvenFirst,
                        "Even Pages First",
                        "Pages 2, 4, 6... followed by 1, 3, 5...",
                    ) {
                        this.sort_mode = SortMode::EvenFirst;
                    }
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(ui, "Sort & Save", this.single_pdf.is_some(), true)
                        .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::SortPages) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveSort, "sorted.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_images_to_pdf(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::ImagesToPdf,
            "Images to PDF",
            "Drop PNG, JPG, WebP, or BMP files to bundle them into a PDF.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| {
                if this.img2pdf_files.is_empty() {
                    let h = ui.available_height().clamp(260.0, 380.0);
                    if ui_kit::drop_zone(
                        ui,
                        w,
                        h,
                        "Drop images here",
                        "PNG, JPG or WebP",
                    ) {
                        this.pick_images_async();
                    }
                } else {
                    Self::framed_panel(ui, w, |ui| {
                        ui_kit::toolbar(ui, |ui| {
                            if ui_kit::ghost_button_with_icon(
                                ui,
                                Some(UiIcon::Plus),
                                "Add images",
                                false,
                                true,
                            )
                            .clicked()
                            {
                                this.pick_images_async();
                            }
                            if ui_kit::ghost_button_with_icon(
                                ui,
                                Some(UiIcon::Trash),
                                "Clear all",
                                false,
                                true,
                            )
                            .clicked()
                            {
                                this.pending_clear_queue = Some(ClearQueueKind::ImagesToPdf);
                            }
                        });
                        ui.add_space(SP_8);
                        let mut remove_idx = None;
                        let mut swap = None;
                        let len = this.img2pdf_files.len();
                        let imgs_snapshot = this.img2pdf_files.clone();
                        for path in &imgs_snapshot {
                            this.request_file_meta(path, false);
                            this.request_thumb_image(path);
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("img2pdf_files_scroll")
                            .max_height(400.0)
                            .show(ui, |ui| {
                                for (i, path) in this.img2pdf_files.iter().enumerate() {
                                    let name = path
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("image");
                                    let meta = this.file_meta_cache.get(path);
                                    let meta_line = meta
                                        .map(|m| {
                                            if m.exists {
                                                pdf_engine::format_bytes(m.size_bytes)
                                            } else {
                                                "Missing".into()
                                            }
                                        })
                                        .unwrap_or_default();
                                    let badge = if meta.is_some_and(|m| !m.exists) {
                                        Some(("Missing", ToastKind::Error))
                                    } else {
                                        None
                                    };
                                    let out = ui_kit::file_row(
                                        ui,
                                        i,
                                        len,
                                        name,
                                        &path.display().to_string(),
                                        &meta_line,
                                        badge,
                                        true,
                                    );
                                    if out.remove {
                                        remove_idx = Some(i);
                                    }
                                    if out.move_up {
                                        swap = Some((i, i - 1));
                                    }
                                    if out.move_down {
                                        swap = Some((i, i + 1));
                                    }
                                    ui.add_space(SP_4);
                                }
                            });
                        if let Some((a, b)) = swap {
                            this.img2pdf_files.swap(a, b);
                        }
                        if let Some(r) = remove_idx {
                            this.img2pdf_files.remove(r);
                        }
                    });
                }
            },
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_section_title("Layout Options", t));
                    ui.add_space(SP_8);
                    if Self::option_tile(
                        ui,
                        this.img2pdf_preset == PageSizePreset::A4,
                        "A4 Sheet",
                        "Standard 595 x 842 pt",
                    ) {
                        this.img2pdf_preset = PageSizePreset::A4;
                    }
                    ui.add_space(SP_4);
                    if Self::option_tile(
                        ui,
                        this.img2pdf_preset == PageSizePreset::Letter,
                        "US Letter",
                        "Standard 612 x 792 pt",
                    ) {
                        this.img2pdf_preset = PageSizePreset::Letter;
                    }
                    ui.add_space(SP_4);
                    if Self::option_tile(
                        ui,
                        this.img2pdf_preset == PageSizePreset::FitToImage,
                        "Fit to Image",
                        "Exact image dimensions",
                    ) {
                        this.img2pdf_preset = PageSizePreset::FitToImage;
                    }
                    ui.add_space(SP_8);
                    ui.add(
                        egui::Slider::new(&mut this.img2pdf_margin, 0.0..=72.0).text("Margin (pt)"),
                    );
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(
                        ui,
                        "Create PDF",
                        !this.img2pdf_files.is_empty(),
                        true,
                    )
                    .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::ImagesToPdf) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveImagesToPdf, "images.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_extract_images(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::ExtractImages,
            "Extract PDF Images",
            "Export all embedded raster images from a PDF.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_body_secondary(
                        "Extracts all JPEG, RGB, and grayscale image streams into a destination folder.",
                        t,
                    ));
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(
                        ui,
                        "Choose Folder & Extract",
                        this.single_pdf.is_some(),
                        true,
                    )
                    .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::ExtractImages) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.pick_folder_dialog(DialogTarget::ExtractImagesDir);
                        }
                    }
                });
            },
        );
    }

    fn ui_watermark(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Watermark,
            "Add Watermark",
            "Stamp text or image watermarks with color, position, tiling, and page range.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui_kit::text_input(
                        ui,
                        "Watermark text",
                        &mut this.wm_text,
                        "e.g. CONFIDENTIAL",
                        None,
                        None,
                    );
                    ui.add_space(SP_8);
                    ui.horizontal(|ui| {
                        if ui_kit::secondary_button(ui, "Choose Image…", true).clicked() {
                            this.pick_watermark_image_async();
                        }
                        if this.wm_image.is_some()
                            && ui_kit::ghost_button(ui, "Clear Image", false, true).clicked()
                        {
                            this.wm_image = None;
                        }
                    });
                    if let Some(ref img) = this.wm_image {
                        let name = img.file_name().and_then(|s| s.to_str()).unwrap_or("image");
                        ui.label(theme::type_caption(format!("Image: {}", name), t));
                        ui.add(
                            egui::Slider::new(&mut this.wm_image_scale, 0.08..=0.8)
                                .text("Image scale"),
                        );
                    }
                    ui.add_space(SP_8);
                    ui.horizontal(|ui| {
                        ui.label(theme::type_caption("Color:", t));
                        ui.color_edit_button_rgb(&mut this.wm_color);
                    });
                    ui.add_space(SP_4);
                    let pos_labels = [
                        "Center",
                        "Top Left",
                        "Top Right",
                        "Bottom Left",
                        "Bottom Right",
                        "Tile",
                    ];
                    let pos_vals = [
                        pdf_engine::WatermarkPosition::Center,
                        pdf_engine::WatermarkPosition::TopLeft,
                        pdf_engine::WatermarkPosition::TopRight,
                        pdf_engine::WatermarkPosition::BottomLeft,
                        pdf_engine::WatermarkPosition::BottomRight,
                        pdf_engine::WatermarkPosition::Tile,
                    ];
                    let mut pos_idx = pos_vals
                        .iter()
                        .position(|&p| p == this.wm_position)
                        .unwrap_or(0);
                    if ui_kit::select_input(
                        ui,
                        "wm_pos_combo",
                        "Position",
                        &pos_labels,
                        &mut pos_idx,
                        180.0,
                    ) {
                        this.wm_position = pos_vals[pos_idx];
                    }
                    ui.add_space(SP_8);
                    ui.add(
                        egui::Slider::new(&mut this.wm_font_size, 14.0..=96.0).text("Font size"),
                    );
                    ui.add(egui::Slider::new(&mut this.wm_angle, 0.0..=90.0).text("Angle (deg)"));
                    ui.add(egui::Slider::new(&mut this.wm_opacity, 0.05..=1.0).text("Opacity"));
                    ui.add_space(SP_4);
                    ui_kit::text_input(
                        ui,
                        "Page range (blank = all)",
                        &mut this.wm_range,
                        "All pages",
                        None,
                        None,
                    );
                    ui.add_space(SP_16);
                    let can_go = this.single_pdf.is_some()
                        && (!this.wm_text.trim().is_empty() || this.wm_image.is_some());
                    if ui_kit::primary_button(ui, "Apply Watermark", can_go, true).clicked() {
                        if let Err(err) = this.validate_for_save(Tool::Watermark) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveWatermark, "watermarked.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_page_numbers(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::PageNumbers,
            "Add Page Numbers",
            "Customize position, format, starting number, font size, margin, and page range.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    let pos_vals = [
                        pdf_engine::PageNumberPosition::BottomCenter,
                        pdf_engine::PageNumberPosition::BottomLeft,
                        pdf_engine::PageNumberPosition::BottomRight,
                        pdf_engine::PageNumberPosition::TopCenter,
                        pdf_engine::PageNumberPosition::TopLeft,
                        pdf_engine::PageNumberPosition::TopRight,
                    ];
                    let pos_labels: Vec<&str> = pos_vals.iter().map(|p| p.label()).collect();
                    let mut pos_idx = pos_vals
                        .iter()
                        .position(|&p| p == this.pn_position)
                        .unwrap_or(0);
                    if ui_kit::select_input(
                        ui,
                        "pn_pos_combo",
                        "Position",
                        &pos_labels,
                        &mut pos_idx,
                        200.0,
                    ) {
                        this.pn_position = pos_vals[pos_idx];
                    }
                    ui.add_space(SP_8);
                    ui.label(theme::type_caption("Format", t));
                    ui.add_space(SP_4);
                    let fmt_vals = [
                        pdf_engine::PageNumberFormat::NumberOnly,
                        pdf_engine::PageNumberFormat::PageN,
                        pdf_engine::PageNumberFormat::OfTotal,
                    ];
                    let fmt_labels: Vec<&str> = fmt_vals.iter().map(|f| f.label()).collect();
                    let mut fmt_idx = fmt_vals
                        .iter()
                        .position(|&f| f == this.pn_format)
                        .unwrap_or(0);
                    if ui_kit::segmented_control(ui, "pn_format_seg", &fmt_labels, &mut fmt_idx) {
                        this.pn_format = fmt_vals[fmt_idx];
                    }
                    ui.add_space(SP_8);
                    ui.horizontal(|ui| {
                        ui.label(theme::type_caption("Start at:", t));
                        ui.add(egui::DragValue::new(&mut this.pn_start).range(1..=9999));
                    });
                    ui.add_space(SP_4);
                    ui.add(egui::Slider::new(&mut this.pn_font_size, 7.0..=32.0).text("Font size"));
                    ui.add(egui::Slider::new(&mut this.pn_margin, 8.0..=96.0).text("Margin (pt)"));
                    ui.add_space(SP_8);
                    ui_kit::text_input(
                        ui,
                        "Page range (blank = all)",
                        &mut this.pn_range,
                        "All pages",
                        None,
                        None,
                    );
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(
                        ui,
                        "Add Numbers & Save",
                        this.single_pdf.is_some(),
                        true,
                    )
                    .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::PageNumbers) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SavePageNumbers, "numbered.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_overlay(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Overlay,
            "PDF Overlay",
            "Stamp page 1 of an overlay PDF (letterhead/template) onto every page.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_section_title("Overlay PDF", t));
                    ui.add_space(SP_8);
                    if let Some(p) = &this.second_pdf {
                        ui.label(theme::type_body_strong(
                            p.file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("overlay.pdf"),
                            t,
                        ));
                        ui.label(theme::type_caption(p.display().to_string(), t));
                        ui.add_space(SP_8);
                        ui.horizontal(|ui| {
                            if ui_kit::secondary_button(ui, "Change", true).clicked() {
                                this.pick_second_pdf_async();
                            }
                            if ui_kit::ghost_button(ui, "Clear", false, true).clicked() {
                                this.second_pdf = None;
                            }
                        });
                    } else if ui_kit::drop_zone(
                        ui,
                        ui.available_width(),
                        136.0,
                        "Select Overlay PDF",
                        "Click to choose letterhead or stamp PDF",
                    ) {
                        this.pick_second_pdf_async();
                    }
                    ui.add_space(SP_16);
                    let can_go = this.single_pdf.is_some() && this.second_pdf.is_some();
                    if ui_kit::primary_button(ui, "Overlay & Save", can_go, true).clicked() {
                        if let Err(err) = this.validate_for_save(Tool::Overlay) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveOverlay, "overlaid.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_sign(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Sign,
            "Sign PDF",
            "Stamp a signature image onto a chosen page.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                if this.sig_image.is_none() {
                    if Self::clickable_drop_box(
                        ui,
                        w,
                        130.0,
                        IconKind::Sign,
                        "Select Signature Image",
                        "Click here to browse PNG / JPG signature",
                    ) {
                        this.pick_sign_image_async();
                    }
                    ui.add_space(SP_12);
                }
                Self::framed_panel(ui, w, |ui| {
                    if let Some(p) = this.sig_image.clone() {
                        ui.horizontal(|ui| {
                            ui.label(theme::type_body_strong(
                                p.file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("signature"),
                                t,
                            ));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui_kit::ghost_button(ui, "Clear", false, true).clicked() {
                                    this.sig_image = None;
                                    this.sig_aspect = None;
                                }
                                if ui_kit::secondary_button(ui, "Change", true).clicked() {
                                    this.pick_sign_image_async();
                                }
                            });
                        });
                        ui.add_space(SP_8);
                    }
                    let max_sig_page = this
                        .single_info
                        .as_ref()
                        .map(|i| i.page_count.max(1) as u32)
                        .unwrap_or(1);
                    this.sig_page = this.sig_page.clamp(1, max_sig_page);
                    ui.add(
                        egui::Slider::new(&mut this.sig_page, 1..=max_sig_page).text("Target Page"),
                    );
                    ui.add(
                        egui::Slider::new(&mut this.sig_x_pct, 0.0..=1.0).text("Horizontal Pos"),
                    );
                    ui.add(egui::Slider::new(&mut this.sig_y_pct, 0.0..=1.0).text("Vertical Pos"));
                    ui.add(
                        egui::Slider::new(&mut this.sig_width_pt, 40.0..=320.0).text("Width (pt)"),
                    );
                    ui.add_space(SP_16);
                    let can_go = this.single_pdf.is_some() && this.sig_image.is_some();
                    if ui_kit::primary_button(ui, "Sign & Save PDF", can_go, true).clicked() {
                        if let Err(err) = this.validate_for_save(Tool::Sign) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveSign, "signed.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_crop(&mut self, ui: &mut egui::Ui) {
        ui_kit::tool_header(
            ui,
            IconKind::Crop,
            "Crop PDF",
            "Trim margins (in points) from every page.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.add(egui::Slider::new(&mut this.crop_top, 0.0..=200.0).text("Top (pt)"));
                    ui.add(egui::Slider::new(&mut this.crop_right, 0.0..=200.0).text("Right (pt)"));
                    ui.add(
                        egui::Slider::new(&mut this.crop_bottom, 0.0..=200.0).text("Bottom (pt)"),
                    );
                    ui.add(egui::Slider::new(&mut this.crop_left, 0.0..=200.0).text("Left (pt)"));
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(ui, "Crop & Save", this.single_pdf.is_some(), true)
                        .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::Crop) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveCrop, "cropped.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_pages_per_sheet(&mut self, ui: &mut egui::Ui) {
        ui_kit::tool_header(
            ui,
            IconKind::PagesPerSheet,
            "Pages per Sheet (N-up)",
            "Combine 2 or 4 pages onto each sheet.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    let t = theme::tokens(ui.ctx());
                    ui.label(theme::type_section_title("Sheet Grid", t));
                    ui.add_space(SP_8);
                    if Self::option_tile(
                        ui,
                        this.n_up == 2,
                        "2 Pages per Sheet",
                        "Side-by-side landscape sheet",
                    ) {
                        this.n_up = 2;
                    }
                    ui.add_space(SP_4);
                    if Self::option_tile(
                        ui,
                        this.n_up == 4,
                        "4 Pages per Sheet",
                        "2x2 grid portrait sheet",
                    ) {
                        this.n_up = 4;
                    }
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(
                        ui,
                        "Generate N-up PDF",
                        this.single_pdf.is_some(),
                        true,
                    )
                    .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::PagesPerSheet) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveNup, "nup.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_page_size(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::PageSize,
            "Change PDF Page Size",
            "Scale and center every page to A4 or US Letter.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_section_title("Target Page Size", t));
                    ui.add_space(SP_8);
                    if Self::option_tile(
                        ui,
                        this.target_page_size == PageSizePreset::A4,
                        "A4",
                        "595 x 842 pt",
                    ) {
                        this.target_page_size = PageSizePreset::A4;
                    }
                    ui.add_space(SP_4);
                    if Self::option_tile(
                        ui,
                        this.target_page_size == PageSizePreset::Letter,
                        "US Letter",
                        "612 x 792 pt",
                    ) {
                        this.target_page_size = PageSizePreset::Letter;
                    }
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(ui, "Resize & Save", this.single_pdf.is_some(), true)
                        .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::PageSize) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SavePageSize, "resized.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_flatten(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Flatten,
            "Flatten PDF",
            "Strip interactive AcroForm fields & annotations cleanly.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_body_secondary(
                        "Bakes form/annotation appearances into page content and removes interactive widgets.",
                        t,
                    ));
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(
                        ui,
                        "Flatten & Save",
                        this.single_pdf.is_some(),
                        true,
                    )
                    .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::Flatten) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveFlatten, "flattened.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_remove_metadata(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::RemoveMeta,
            "Remove PDF Metadata",
            "Wipe /Info and XMP metadata tags for privacy.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_body_secondary(
                        "Strips Title, Author, Subject, Creator, Producer, PieceInfo, and XMP streams.",
                        t,
                    ));
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(ui, "Strip Metadata & Save", this.single_pdf.is_some(), true).clicked() {
                        if let Err(err) = this.validate_for_save(Tool::RemoveMetadata) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveRemoveMeta, "clean.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_edit_metadata(&mut self, ui: &mut egui::Ui) {
        ui_kit::tool_header(
            ui,
            IconKind::EditMeta,
            "Edit PDF Metadata",
            "Inspect document stats and update Title, Author, Keywords.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui_kit::text_input(
                        ui,
                        "Title",
                        &mut this.meta_edit.title,
                        "Document title",
                        None,
                        None,
                    );
                    ui.add_space(SP_8);
                    ui_kit::text_input(
                        ui,
                        "Author",
                        &mut this.meta_edit.author,
                        "Author name",
                        None,
                        None,
                    );
                    ui.add_space(SP_8);
                    ui_kit::text_input(
                        ui,
                        "Subject",
                        &mut this.meta_edit.subject,
                        "Subject",
                        None,
                        None,
                    );
                    ui.add_space(SP_8);
                    ui_kit::text_input(
                        ui,
                        "Keywords",
                        &mut this.meta_edit.keywords,
                        "Comma-separated keywords",
                        None,
                        None,
                    );
                    ui.add_space(SP_8);
                    ui_kit::text_input(
                        ui,
                        "Creator",
                        &mut this.meta_edit.creator,
                        "Creator application",
                        None,
                        None,
                    );
                    ui.add_space(SP_8);
                    ui_kit::text_input(
                        ui,
                        "Producer",
                        &mut this.meta_edit.producer,
                        "PDF producer",
                        None,
                        None,
                    );
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(ui, "Save Metadata", this.single_pdf.is_some(), true)
                        .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::EditMetadata) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveEditMeta, "updated.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_bookmarks(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Bookmarks,
            "Edit PDF Bookmarks",
            "Define outline bookmarks pointing to target pages.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    let max_bm_page = this
                        .single_info
                        .as_ref()
                        .map(|i| i.page_count.max(1) as u32)
                        .unwrap_or(9999);
                    this.new_bm_page = this.new_bm_page.clamp(1, max_bm_page);
                    ui_kit::text_input(
                        ui,
                        "Bookmark title",
                        &mut this.new_bm_title,
                        "e.g. Chapter 1",
                        None,
                        None,
                    );
                    ui.add_space(SP_8);
                    ui.horizontal(|ui| {
                        ui.label(theme::type_caption("Target page:", t));
                        ui.add(egui::DragValue::new(&mut this.new_bm_page).range(1..=max_bm_page));
                        let can_add = !this.new_bm_title.trim().is_empty()
                            && this.new_bm_page >= 1
                            && this.new_bm_page <= max_bm_page;
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui_kit::secondary_button(ui, "+ Add", can_add).clicked() {
                                this.bookmarks
                                    .push((this.new_bm_title.trim().to_string(), this.new_bm_page));
                                this.new_bm_title.clear();
                            }
                        });
                    });
                    ui.add_space(SP_8);
                    let mut rem = None;
                    if this.bookmarks.is_empty() {
                        ui.label(theme::type_muted(
                            "No bookmarks defined. Add entries above or save to clear existing outlines.",
                            t,
                        ));
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("bookmarks_list_scroll")
                            .max_height(260.0)
                            .show(ui, |ui| {
                                for (i, (title, p)) in this.bookmarks.iter().enumerate() {
                                    Frame::new()
                                        .fill(t.surface_subtle)
                                        .stroke(t.hairline())
                                        .corner_radius(CornerRadius::same(theme::RADIUS_CONTROL))
                                        .inner_margin(Margin::symmetric(10, 6))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui_kit::badge_pill(ui, &format!("p.{}", p), t.accent, t.accent_soft, t.accent_border);
                                                ui.add_space(SP_4);
                                                ui.label(theme::type_body_strong(title, t));
                                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                    if Self::action_icon_button(ui, UiIcon::Trash, true, true, "Remove bookmark") {
                                                        rem = Some(i);
                                                    }
                                                });
                                            });
                                        });
                                    ui.add_space(SP_4);
                                }
                            });
                    }
                    if let Some(r) = rem { this.bookmarks.remove(r); }
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(ui, "Save Bookmarks", this.single_pdf.is_some(), true).clicked() {
                        if let Err(err) = this.validate_for_save(Tool::Bookmarks) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveBookmarks, "bookmarked.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_protect(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Protect,
            "Protect PDF",
            "Encrypt a PDF with AES-256 and granular access permissions.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui_kit::password_input(
                        ui,
                        "User password",
                        &mut this.sec_user_pw,
                        &mut this.sec_show_pw,
                        "Required to open PDF",
                        None,
                    );
                    ui.add_space(SP_8);
                    let mismatch = !this.sec_user_pw.is_empty()
                        && !this.sec_user_pw_confirm.is_empty()
                        && this.sec_user_pw != this.sec_user_pw_confirm;
                    ui_kit::password_input(
                        ui,
                        "Confirm user password",
                        &mut this.sec_user_pw_confirm,
                        &mut this.sec_show_pw,
                        "Repeat user password",
                        if mismatch {
                            Some("Passwords do not match.")
                        } else {
                            None
                        },
                    );
                    ui.add_space(SP_8);
                    ui_kit::password_input(
                        ui,
                        "Owner password (optional)",
                        &mut this.sec_owner_pw,
                        &mut this.sec_show_pw,
                        "Required to change permissions",
                        None,
                    );
                    ui.add_space(SP_12);
                    ui.label(theme::type_body_strong("Permissions", t));
                    ui.add_space(SP_4);
                    ui.checkbox(&mut this.sec_allow_print, "Allow printing");
                    ui.checkbox(&mut this.sec_allow_copy, "Allow copying text & images");
                    ui.checkbox(&mut this.sec_allow_edit, "Allow editing & annotations");
                    ui.add_space(SP_16);
                    let can_go = this.single_pdf.is_some()
                        && !mismatch
                        && (!this.sec_user_pw.is_empty() || !this.sec_owner_pw.is_empty());
                    if ui_kit::primary_button(ui, "Encrypt (AES-256) & Save", can_go, true)
                        .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::Protect) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveProtect, "protected.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_unlock(&mut self, ui: &mut egui::Ui) {
        ui_kit::tool_header(
            ui,
            IconKind::Unlock,
            "Unlock PDF",
            "Remove password protection from an encrypted PDF.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui_kit::password_input(
                        ui,
                        "PDF Password",
                        &mut this.sec_unlock_pw,
                        &mut this.sec_show_pw,
                        "Enter current password",
                        None,
                    );
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(ui, "Unlock & Save", this.single_pdf.is_some(), true)
                        .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::Unlock) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveUnlock, "unlocked.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_repair(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Repair,
            "Repair PDF",
            "Rebuild xref tables, prune broken objects & re-serialize.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_body_secondary(
                        "Rebuilds object cross-references and removes orphaned/broken streams.",
                        t,
                    ));
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(ui, "Repair & Save", this.single_pdf.is_some(), true)
                        .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::Repair) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveRepair, "repaired.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_compare(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::Compare,
            "Compare PDFs",
            "Inspect structural, metadata & per-page content differences.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_section_title("Second PDF", t));
                    ui.add_space(SP_8);
                    if let Some(p) = &this.second_pdf {
                        ui.label(theme::type_body_strong(
                            p.file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("second.pdf"),
                            t,
                        ));
                        ui.label(theme::type_caption(p.display().to_string(), t));
                        ui.add_space(SP_8);
                        ui.horizontal(|ui| {
                            if ui_kit::secondary_button(ui, "Change", true).clicked() {
                                this.pick_second_pdf_async();
                            }
                            if ui_kit::ghost_button(ui, "Clear", false, true).clicked() {
                                this.second_pdf = None;
                                this.compare_report = None;
                            }
                        });
                    } else if ui_kit::drop_zone(
                        ui,
                        ui.available_width(),
                        136.0,
                        "Select Second PDF",
                        "Click to choose the PDF to compare against",
                    ) {
                        this.pick_second_pdf_async();
                    }
                    ui.add_space(SP_16);
                    let can_go = this.single_pdf.is_some() && this.second_pdf.is_some();
                    if ui_kit::primary_button(ui, "Compare Now", can_go, true).clicked() {
                        if let Err(err) = this.validate_for_save(Tool::Compare) {
                            this.status = StatusMessage::Error(err);
                        } else if let (Some(a), Some(b)) =
                            (this.single_pdf.clone(), this.second_pdf.clone())
                        {
                            this.run_compare_async(a, b);
                        }
                    }
                });
                if let Some(rep) = &this.compare_report {
                    ui.add_space(SP_12);
                    Self::framed_panel(ui, w, |ui| {
                        ui.label(theme::type_body_strong(
                            format!(
                                "A: {} pages, {} (v{})  ·  B: {} pages, {} (v{})",
                                rep.pages_a,
                                pdf_engine::format_bytes(rep.size_a),
                                rep.version_a,
                                rep.pages_b,
                                pdf_engine::format_bytes(rep.size_b),
                                rep.version_b,
                            ),
                            t,
                        ));
                        ui.add_space(SP_8);
                        for diff in &rep.differences {
                            ui.label(theme::type_caption(format!("• {}", diff), t));
                        }
                    });
                }
            },
        );
    }

    fn ui_web_optimize(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::WebOptimize,
            "Web Optimize PDF",
            "Compress streams and object tables for fast web loading.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_body_secondary(
                        "Compresses PDF content streams and object tables for smaller downloads.",
                        t,
                    ));
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(
                        ui,
                        "Optimize & Save",
                        this.single_pdf.is_some(),
                        true,
                    )
                    .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::WebOptimize) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveWebOpt, "web_optimized.pdf");
                        }
                    }
                });
            },
        );
    }

    // -----------------------------------------------------------------------
    // Phase 2: PDF to Images, PDF to Text, Redact PDF, Batch Mode
    // -----------------------------------------------------------------------

    fn pick_watermark_image_async(&mut self) {
        let initial = self.last_used_dir.clone();
        self.open_dialog(move || {
            let mut d = rfd::FileDialog::new()
                .set_title("Select Watermark Image")
                .add_filter("Images", &["png", "jpg", "jpeg", "webp"]);
            if let Some(dir) = initial {
                d = d.set_directory(dir);
            }
            DialogResult::File(DialogTarget::WatermarkImage, d.pick_file())
        });
    }

    fn pick_batch_pdfs_async(&mut self) {
        let initial = self.last_used_dir.clone();
        self.open_dialog(move || {
            let mut d = rfd::FileDialog::new()
                .set_title("Add PDFs to Batch Queue")
                .add_filter("PDF", &["pdf"]);
            if let Some(dir) = initial {
                d = d.set_directory(dir);
            }
            DialogResult::Files(DialogTarget::BatchAdd, d.pick_files())
        });
    }

    fn ui_batch_workspace(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::PagesPerSheet,
            "Batch processing",
            "Run the same PDF task on multiple files at once.",
        );
        ui.add_space(SP_16);

        // Tool selector bar matching reference
        let batch_tools = [
            (
                Tool::Compress,
                "Compress PDF",
                "Shrink file size offline while keeping good quality.",
            ),
            (
                Tool::Rotate,
                "Rotate PDF Pages",
                "Rotate every page of each queued PDF.",
            ),
            (
                Tool::Unlock,
                "Unlock PDF",
                "Remove password protection using a shared password.",
            ),
            (
                Tool::RemoveMetadata,
                "Remove Metadata",
                "Wipe Author, Info, and XMP tags from each PDF.",
            ),
            (
                Tool::Watermark,
                "Add Watermark",
                "Stamp the same text or image watermark onto each PDF.",
            ),
        ];
        let mut tool_idx = batch_tools
            .iter()
            .position(|(tl, _, _)| *tl == self.batch_tool)
            .unwrap_or(0);
        let labels: Vec<&str> = batch_tools.iter().map(|(_, l, _)| *l).collect();

        ui.horizontal(|ui| {
            ui.label(theme::type_body_strong("Tool", t));
            if ui_kit::select_input(ui, "batch_tool_select", "", &labels, &mut tool_idx, 200.0) {
                self.batch_tool = batch_tools[tool_idx].0;
            }
            ui.add_space(SP_8);
            ui.label(theme::type_caption(batch_tools[tool_idx].2, t));
        });

        // Inline tool-specific batch options
        match self.batch_tool {
            Tool::Rotate => {
                ui.add_space(SP_8);
                let degs = ["90° CW", "180°", "270° CCW"];
                let mut di = match self.bulk_rotate_deg {
                    180 => 1,
                    270 => 2,
                    _ => 0,
                };
                ui.horizontal(|ui| {
                    ui.label(theme::type_caption("Rotation:", t));
                    if ui_kit::segmented_control(ui, "batch_rot_seg", &degs, &mut di) {
                        self.bulk_rotate_deg = match di {
                            1 => 180,
                            2 => 270,
                            _ => 90,
                        };
                    }
                });
            }
            Tool::Unlock => {
                ui.add_space(SP_8);
                ui.horizontal(|ui| {
                    ui.set_max_width(360.0);
                    ui_kit::password_input(
                        ui,
                        "Shared password",
                        &mut self.sec_unlock_pw,
                        &mut self.sec_show_pw,
                        "Password for encrypted PDFs",
                        None,
                    );
                });
            }
            Tool::Compress => {
                ui.add_space(SP_8);
                ui.horizontal(|ui| {
                    ui.label(theme::type_caption("JPEG quality:", t));
                    ui.add(egui::Slider::new(&mut self.compress_quality, 20..=95));
                    ui.checkbox(&mut self.compress_strip_meta, "Strip metadata");
                });
            }
            Tool::Watermark => {
                ui.add_space(SP_8);
                ui.horizontal(|ui| {
                    ui.label(theme::type_caption("Text:", t));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.wm_text)
                            .hint_text("CONFIDENTIAL")
                            .desired_width(220.0),
                    );
                });
            }
            _ => {}
        }

        ui.add_space(SP_16);
        let avail_w = ui.available_width();
        if ui_kit::drop_zone(
            ui,
            avail_w,
            150.0,
            "Drop files here",
            "Click to browse for PDF files",
        ) {
            self.pick_batch_pdfs_async();
        }

        ui.add_space(SP_16);
        let queue_snapshot = self.batch_files.clone();
        for p in &queue_snapshot {
            self.request_file_meta(p, true);
        }

        let mut remove_idx: Option<usize> = None;
        ui_kit::card(ui, SP_16 as i8, |ui| {
            ui.set_width((avail_w - SP_32 - 2.0).max(240.0));
            ui.horizontal(|ui| {
                ui.label(theme::type_section_title(
                    format!(
                        "{} file{} queued",
                        self.batch_files.len(),
                        if self.batch_files.len() == 1 { "" } else { "s" }
                    ),
                    t,
                ));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !self.batch_files.is_empty() && !self.batch_running {
                        if ui_kit::ghost_button_with_icon(
                            ui,
                            Some(UiIcon::Trash),
                            "Clear queue",
                            false,
                            true,
                        )
                        .clicked()
                        {
                            self.pending_clear_queue = Some(ClearQueueKind::Batch);
                        }
                    }
                    if ui_kit::secondary_button_with_icon(
                        ui,
                        Some(UiIcon::Plus),
                        "Add PDFs",
                        !self.batch_running,
                        false,
                    )
                    .clicked()
                    {
                        self.pick_batch_pdfs_async();
                    }
                });
            });
            ui.add_space(SP_12);

            if self.batch_files.is_empty() {
                ui.label(theme::type_muted(
                    "No files queued yet. Drop PDFs above or click Add PDFs.",
                    t,
                ));
            } else {
                // Table header row
                let tbl_w = ui.available_width();
                let header_rect = ui
                    .allocate_exact_size(Vec2::new(tbl_w, 28.0), Sense::hover())
                    .0;
                ui.painter().rect_filled(
                    header_rect,
                    CornerRadius::same(theme::RADIUS_CONTROL),
                    t.surface_subtle,
                );
                let col_idx = header_rect.left() + 10.0;
                let col_name = header_rect.left() + 36.0;
                let col_pages = header_rect.left() + (tbl_w * 0.44).max(180.0);
                let col_size = col_pages + 66.0;
                let col_status = col_size + 78.0;
                let col_prog = col_status + 114.0;
                for (x, lbl) in [
                    (col_idx, "#"),
                    (col_name, "File name"),
                    (col_pages, "Pages"),
                    (col_size, "Size"),
                    (col_status, "Status"),
                    (col_prog, "Progress"),
                ] {
                    ui.painter().text(
                        Pos2::new(x, header_rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        lbl,
                        theme::font_caption(),
                        t.text_secondary,
                    );
                }
                ui.add_space(SP_4);

                egui::ScrollArea::vertical()
                    .id_salt("batch_queue_scroll")
                    .max_height(280.0)
                    .show(ui, |ui| {
                        for (i, path) in self.batch_files.iter().enumerate() {
                            let fname = path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("file.pdf");
                            let meta = self.file_meta_cache.get(path);
                            let pages_txt = meta
                                .and_then(|m| m.page_count)
                                .map(|n| format!("{} pp", n))
                                .unwrap_or_else(|| "—".to_string());
                            let size_txt = meta
                                .map(|m| {
                                    if m.exists {
                                        pdf_engine::format_bytes(m.size_bytes)
                                    } else {
                                        "Missing".into()
                                    }
                                })
                                .unwrap_or_else(|| "—".to_string());
                            let (status_lbl, status_kind, status_tip, pct, bar_col) =
                                match self.batch_statuses.get(i) {
                                    Some(pdf_engine::BatchStatus::Running) => (
                                        "Processing",
                                        ToastKind::Info,
                                        String::new(),
                                        0.55_f32,
                                        t.accent,
                                    ),
                                    Some(pdf_engine::BatchStatus::Done(msg)) => (
                                        "Complete",
                                        ToastKind::Success,
                                        msg.clone(),
                                        1.0_f32,
                                        t.success,
                                    ),
                                    Some(pdf_engine::BatchStatus::Failed(e)) => {
                                        let l = if e == "Cancelled" {
                                            "Cancelled"
                                        } else {
                                            "Failed"
                                        };
                                        (l, ToastKind::Error, e.clone(), 0.0_f32, t.error)
                                    }
                                    _ => (
                                        "Pending",
                                        ToastKind::Warning,
                                        String::new(),
                                        0.0_f32,
                                        t.border_strong,
                                    ),
                                };
                            let row_h = 38.0;
                            let (rr, _) =
                                ui.allocate_exact_size(Vec2::new(tbl_w, row_h), Sense::hover());
                            ui.painter().text(
                                Pos2::new(rr.left() + 10.0, rr.center().y),
                                egui::Align2::LEFT_CENTER,
                                format!("{}", i + 1),
                                theme::font_caption(),
                                t.text_muted,
                            );
                            let max_nw = (col_pages - col_name - 12.0).max(80.0);
                            let shown =
                                ui_kit::ellipsize_px(ui, fname, &theme::font_body(), max_nw);
                            ui.painter().text(
                                Pos2::new(rr.left() + 36.0, rr.center().y),
                                egui::Align2::LEFT_CENTER,
                                shown,
                                theme::font_body(),
                                t.text_primary,
                            );
                            ui.painter().text(
                                Pos2::new(col_pages, rr.center().y),
                                egui::Align2::LEFT_CENTER,
                                pages_txt,
                                theme::font_caption(),
                                t.text_secondary,
                            );
                            ui.painter().text(
                                Pos2::new(col_size, rr.center().y),
                                egui::Align2::LEFT_CENTER,
                                size_txt,
                                theme::font_caption(),
                                t.text_secondary,
                            );

                            let (sfg, sbg, sbd) = match status_kind {
                                ToastKind::Success => (t.success, t.success_bg, t.success_border),
                                ToastKind::Error => (t.error, t.error_bg, t.error_border),
                                ToastKind::Info => (t.info, t.info_bg, t.info_border),
                                ToastKind::Warning => {
                                    (t.text_secondary, t.surface_subtle, t.border)
                                }
                            };
                            let pill_r = Rect::from_min_size(
                                Pos2::new(col_status, rr.center().y - 10.0),
                                Vec2::new(82.0, 20.0),
                            );
                            ui.painter().rect(
                                pill_r,
                                CornerRadius::same(10),
                                sbg,
                                Stroke::new(1.0_f32, sbd),
                                StrokeKind::Middle,
                            );
                            ui.painter().text(
                                pill_r.center(),
                                egui::Align2::CENTER_CENTER,
                                status_lbl,
                                theme::font_micro(),
                                sfg,
                            );
                            if !status_tip.is_empty() {
                                ui.interact(
                                    pill_r,
                                    ui.id().with(("batch_st_tip", i)),
                                    Sense::hover(),
                                )
                                .on_hover_text(status_tip);
                            }

                            let bar_w = (rr.right() - col_prog - 78.0).clamp(40.0, 140.0);
                            let pct_txt = format!("{}%", (pct * 100.0).round() as u32);
                            ui.painter().text(
                                Pos2::new(col_prog, rr.center().y),
                                egui::Align2::LEFT_CENTER,
                                pct_txt,
                                theme::font_micro(),
                                t.text_secondary,
                            );
                            let track_r = Rect::from_min_size(
                                Pos2::new(col_prog + 36.0, rr.center().y - 3.0),
                                Vec2::new(bar_w, 6.0),
                            );
                            ui.painter().rect_filled(
                                track_r,
                                CornerRadius::same(3),
                                t.surface_subtle,
                            );
                            if pct > 0.01 {
                                ui.painter().rect_filled(
                                    Rect::from_min_size(
                                        track_r.min,
                                        Vec2::new(track_r.width() * pct, 6.0),
                                    ),
                                    CornerRadius::same(3),
                                    bar_col,
                                );
                            }

                            let rem_r = Rect::from_center_size(
                                Pos2::new(rr.right() - 16.0, rr.center().y),
                                Vec2::splat(26.0),
                            );
                            let rem_resp = ui
                                .interact(
                                    rem_r,
                                    ui.id().with(("batch_rem", i)),
                                    if self.batch_running {
                                        Sense::hover()
                                    } else {
                                        Sense::click()
                                    },
                                )
                                .on_hover_text("Remove from queue");
                            if rem_resp.hovered() && !self.batch_running {
                                ui.painter().rect_filled(
                                    rem_r,
                                    CornerRadius::same(theme::RADIUS_CONTROL),
                                    t.error_bg,
                                );
                            }
                            icons::paint_ui_icon(
                                ui.painter(),
                                rem_r.shrink(6.0),
                                UiIcon::X,
                                if self.batch_running {
                                    t.text_muted
                                } else if rem_resp.hovered() {
                                    t.error
                                } else {
                                    t.text_secondary
                                },
                            );
                            if rem_resp.clicked() && !self.batch_running {
                                remove_idx = Some(i);
                            }

                            let line_r = Rect::from_min_size(
                                Pos2::new(rr.left(), rr.bottom() - 1.0),
                                Vec2::new(tbl_w, 1.0),
                            );
                            ui.painter().rect_filled(line_r, 0.0, t.border);
                        }
                    });
            }
        });
        if let Some(ri) = remove_idx {
            self.batch_files.remove(ri);
            if ri < self.batch_statuses.len() {
                self.batch_statuses.remove(ri);
            }
        }

        // Bottom output folder & Start / Cancel controls
        ui.add_space(SP_16);
        ui.horizontal(|ui| {
            ui.label(theme::type_body_strong("Output folder", t));
            let dir_txt = self
                .batch_out_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "Select output folder…".to_string());
            Frame::new()
                .fill(t.surface)
                .stroke(t.hairline())
                .corner_radius(CornerRadius::same(theme::RADIUS_CONTROL))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    let mw = (ui.available_width() - 280.0).clamp(160.0, 460.0);
                    let shown = ui_kit::ellipsize_px(ui, &dir_txt, &theme::font_caption(), mw);
                    ui.label(theme::type_caption(shown, t))
                        .on_hover_text(&dir_txt);
                });
            if ui_kit::icon_button(
                ui,
                theme::CONTROL_H,
                false,
                !self.batch_running,
                false,
                "Browse output folder",
                |p, r, c| {
                    icons::paint_ui_icon(p, r, UiIcon::Folder, c);
                },
            )
            .clicked()
            {
                self.pick_folder_dialog(DialogTarget::BatchOutDir);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can_start = !self.batch_files.is_empty() && !self.batch_running;
                if ui_kit::primary_button_with_icon(
                    ui,
                    Some(UiIcon::Play),
                    "Start batch",
                    can_start,
                    false,
                )
                .clicked()
                {
                    if let Some(dir) = self.batch_out_dir.clone() {
                        self.start_batch_job(dir);
                    } else {
                        self.pick_folder_dialog(DialogTarget::BatchOutDir);
                    }
                }
                if ui_kit::secondary_button(
                    ui,
                    "Cancel",
                    self.batch_running && !self.batch_cancelling,
                )
                .clicked()
                {
                    if let Some(flag) = &self.batch_cancel {
                        flag.store(true, Ordering::Relaxed);
                        self.batch_cancelling = true;
                    }
                }
            });
        });
    }

    fn start_batch_job(&mut self, out_dir: PathBuf) {
        if self.batch_files.is_empty() || self.batch_running {
            return;
        }
        let files = self.batch_files.clone();
        self.batch_statuses = vec![pdf_engine::BatchStatus::Pending; files.len()];
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.batch_rx = Some(rx);
        self.batch_cancel = Some(Arc::clone(&cancel));
        self.batch_cancelling = false;
        self.batch_running = true;
        self.status = StatusMessage::Idle;

        let tool = self.batch_tool;
        let quality = self.compress_quality;
        let max_dim = if self.compress_max_dim > 0 {
            Some(self.compress_max_dim)
        } else {
            None
        };
        let strip_meta = self.compress_strip_meta;
        let deg = self.bulk_rotate_deg;
        let unlock_pw = self.sec_unlock_pw.clone();
        let wm_cfg = pdf_engine::WatermarkConfig {
            text: self.wm_text.clone(),
            image_path: self.wm_image.clone(),
            font_size: self.wm_font_size,
            angle_deg: self.wm_angle,
            opacity: self.wm_opacity,
            color_rgb: self.wm_color,
            position: self.wm_position,
            page_range: self.wm_range.clone(),
            image_scale: self.wm_image_scale,
        };

        std::thread::spawn(move || {
            pdf_engine::run_batch_parallel_cancellable(
                &files,
                cancel,
                move |path| {
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("output");
                    let out = out_dir.join(format!("{}_batch.pdf", stem));
                    match tool {
                        Tool::Compress => {
                            let (b, a) = pdf_engine::compress_pdf_advanced_cancellable(
                                path, &out, quality, max_dim, None, strip_meta, None,
                            )?;
                            Ok(format!(
                                "{} -> {}",
                                pdf_engine::format_bytes(b),
                                pdf_engine::format_bytes(a)
                            ))
                        }
                        Tool::Rotate => {
                            let n = pdf_engine::rotate_pages_bulk_cancellable(
                                path, &out, "", deg, None,
                            )?;
                            Ok(format!("Rotated {} pages", n))
                        }
                        Tool::Unlock => {
                            pdf_engine::unlock_pdf_cancellable(path, &out, &unlock_pw, None)?;
                            Ok("Unlocked".to_string())
                        }
                        Tool::RemoveMetadata => {
                            pdf_engine::remove_metadata_cancellable(path, &out, None)?;
                            Ok("Metadata removed".to_string())
                        }
                        Tool::Watermark => {
                            let n = pdf_engine::add_watermark_advanced_cancellable(
                                path, &out, &wm_cfg, None,
                            )?;
                            Ok(format!("Watermarked {} pages", n))
                        }
                        _ => Err(anyhow::anyhow!("Batch mode not supported for this tool.")),
                    }
                },
                move |idx, status| {
                    let _ = tx.send((idx, status));
                },
            );
        });
    }

    fn ui_pdf_to_images(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::PdfToImages,
            "PDF to Images",
            "Render every page to PNG or JPG at your chosen DPI.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_section_title("Export Format", t));
                    ui.add_space(SP_8);
                    let mut fmt_i = if this.pdf2img_format == pdf_engine::ImageExportFormat::Png {
                        0
                    } else {
                        1
                    };
                    if ui_kit::segmented_control(
                        ui,
                        "pdf2img_fmt",
                        &["PNG (Lossless)", "JPG (Compact)"],
                        &mut fmt_i,
                    ) {
                        this.pdf2img_format = if fmt_i == 0 {
                            pdf_engine::ImageExportFormat::Png
                        } else {
                            pdf_engine::ImageExportFormat::Jpg
                        };
                    }
                    ui.add_space(SP_12);
                    ui.add(egui::Slider::new(&mut this.pdf2img_dpi, 72..=300).text("DPI"));
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(
                        ui,
                        "Choose Folder & Export",
                        this.single_pdf.is_some(),
                        true,
                    )
                    .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::PdfToImages) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.pick_folder_dialog(DialogTarget::PdfToImagesDir);
                        }
                    }
                });
            },
        );
    }

    pub(crate) fn sync_viewer_with_active_pdf(&mut self) {
        let active_pdf = self.single_pdf.clone();
        let needs_reload = self.viewer_synced_request_id != self.active_doc_request_id
            || self.viewer.path() != active_pdf.as_deref();
        if needs_reload {
            self.viewer_synced_request_id = self.active_doc_request_id;
            match active_pdf {
                Some(path) => self.viewer.open(path),
                None => self.viewer.clear(),
            }
        }
        if let Some(info) = &self.single_info {
            self.viewer.set_bookmarks(info.bookmarks.clone());
        }
    }

    fn ui_view(&mut self, ui: &mut egui::Ui) {
        if self.single_pdf.is_none() && self.viewer.path().is_none() {
            ui_kit::tool_header(
                ui,
                IconKind::View,
                "View PDF",
                "Read, zoom and navigate your document.",
            );
            ui.add_space(SP_12);
            if ui_kit::drop_zone(
                ui,
                ui.available_width(),
                ui.available_height().clamp(260.0, 420.0),
                "Drop a PDF here",
                "Open a document to start reading",
            ) {
                self.pick_single_pdf_async();
            }
            return;
        }
        self.sync_viewer_with_active_pdf();
        if !self.viewer.is_fullscreen() {
            ui_kit::tool_header(
                ui,
                IconKind::View,
                "View PDF",
                "Read the active PDF with continuous scrolling, zoom, rotation, and table of contents.",
            );
            ui.add_space(SP_12);
            let path = self
                .single_pdf
                .clone()
                .or_else(|| self.viewer.path().map(|p| p.to_path_buf()));
            if let Some(path) = path {
                let fname = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("document.pdf");
                let meta_line = if self.pending_inspect.is_some() {
                    "Inspecting...".to_string()
                } else if let Some(info) = &self.single_info {
                    let enc = if info.is_encrypted {
                        " \u{2022} Encrypted"
                    } else {
                        ""
                    };
                    format!(
                        "{} page{} \u{2022} {} \u{2022} v{}{}",
                        info.page_count,
                        if info.page_count == 1 { "" } else { "s" },
                        pdf_engine::format_bytes(info.file_size_bytes),
                        info.version,
                        enc
                    )
                } else {
                    String::new()
                };
                let (change, clear) = ui_kit::file_header(ui, fname, &meta_line);
                if change {
                    self.pick_single_pdf_async();
                    return;
                }
                if clear {
                    self.clear_single_pdf();
                    return;
                }
                ui.add_space(SP_12);
            }
        }
        let allow_shortcuts = !self.show_shortcuts
            && !self.is_busy()
            && self.pending_overwrite.is_none()
            && self.pending_clear_queue.is_none()
            && self.password_prompt_path.is_none();
        self.viewer.ui(ui, allow_shortcuts);
    }

    fn ui_pdf_to_text(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::PdfToText,
            "PDF to Text",
            "Extract readable text from all pages into a clean .txt file.",
        );
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| this.single_pdf_panel(ui, w),
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_body_secondary(
                        "Extracts text page-by-page using offline pure-Rust parsing.",
                        t,
                    ));
                    ui.add_space(SP_16);
                    if ui_kit::primary_button(
                        ui,
                        "Extract & Save .txt",
                        this.single_pdf.is_some(),
                        true,
                    )
                    .clicked()
                    {
                        if let Err(err) = this.validate_for_save(Tool::PdfToText) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            let default_name = this
                                .single_pdf
                                .as_ref()
                                .and_then(|p| p.file_stem())
                                .and_then(|s| s.to_str())
                                .map(|s| format!("{}_text.txt", s))
                                .unwrap_or_else(|| "extracted.txt".to_string());
                            let initial = this.last_used_dir.clone();
                            this.open_dialog(move || {
                                let mut d = rfd::FileDialog::new()
                                    .set_title("Save Extracted Text")
                                    .set_file_name(&default_name)
                                    .add_filter("Text File", &["txt"]);
                                if let Some(dir) = initial {
                                    d = d.set_directory(dir);
                                }
                                DialogResult::File(DialogTarget::SavePdfToText, d.save_file())
                            });
                        }
                    }
                });
            },
        );
    }

    fn ui_redact(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(ui, IconKind::Redact, "Redact PDF", "Drag on any page below to draw redaction boxes. Underlying content is permanently removed.");
        ui.add_space(SP_12);
        self.studio_split(
            ui,
            |this, ui, w| {
                if this.single_pdf.is_none() {
                    this.single_pdf_panel(ui, w);
                    return;
                }
                let doc_pages = this
                    .single_info
                    .as_ref()
                    .map(|i| i.page_count)
                    .unwrap_or(this.preview_total_pages);
                let page_sizes = this.single_info.as_ref().map(|i| i.page_sizes_pt.clone()).unwrap_or_default();
                let preview_w_px = this.current_preview_max_width().min(960);
                let mut to_req: Vec<usize> = Vec::new();
                Self::framed_panel(ui, w, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::type_section_title("Draw Redaction Boxes", t));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if !this.redact_rects.is_empty() && ui_kit::ghost_button(ui, "Clear all", false, true).clicked() {
                                this.redact_rects.clear();
                            }
                        });
                    });
                    ui.add_space(SP_8);
                    if doc_pages == 0 {
                        ui.label(theme::type_muted("Inspecting PDF pages…", t));
                        return;
                    }
                    egui::ScrollArea::vertical()
                        .id_salt(("redact_preview_scroll_v2", &this.single_pdf))
                        .drag_to_scroll(false)
                        .max_height(520.0)
                        .show(ui, |ui| {
                            let img_w = (w - 48.0).clamp(240.0, 620.0);
                            for idx in 0..doc_pages {
                                let page_num = (idx + 1) as u32;
                                let (pw, ph) = page_sizes.get(idx).copied().unwrap_or((595.28, 841.89));
                                let tex = this.lazy_page_tex(idx, preview_w_px);
                                let aspect = if let Some(tx) = tex {
                                    let sz = tx.size_vec2();
                                    if sz.x > 0.0 { sz.y / sz.x } else { ph / pw.max(1.0) }
                                } else {
                                    ph / pw.max(1.0)
                                };
                                let draw_sz = Vec2::new(img_w, img_w * aspect);
                                ui.label(theme::type_caption(format!("Page {}", page_num), t));
                                let (rect, resp) = ui.allocate_exact_size(draw_sz, Sense::drag());
                                if ui.is_rect_visible(rect) && tex.is_none() {
                                    to_req.push(idx);
                                }
                                ui.painter().rect_filled(rect, 0.0, Color32::WHITE);
                                if let Some(tx) = tex {
                                    ui.painter().image(
                                        tx.id(),
                                        rect,
                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                        Color32::WHITE,
                                    );
                                } else {
                                    ui.painter().rect_filled(rect.shrink(2.0), 0.0, t.surface_subtle);
                                }
                                ui.painter().rect_stroke(rect, 0.0, t.hairline(), StrokeKind::Middle);

                                for r in &this.redact_rects {
                                    if r.page == page_num {
                                        let nr = r.normalized();
                                        let br = Rect::from_min_max(
                                            Pos2::new(rect.left() + nr.x0 * rect.width(), rect.top() + nr.y0 * rect.height()),
                                            Pos2::new(rect.left() + nr.x1 * rect.width(), rect.top() + nr.y1 * rect.height()),
                                        );
                                        ui.painter().rect_filled(br, 0.0, Color32::from_rgba_unmultiplied(20, 20, 20, 220));
                                        ui.painter().rect_stroke(br, 0.0, Stroke::new(1.5_f32, t.error), StrokeKind::Middle);
                                    }
                                }
                                if resp.drag_started() {
                                    if let Some(pos) = resp.interact_pointer_pos() {
                                        this.redact_drag_start = Some((page_num, pos));
                                    }
                                }
                                if let Some((dp, start)) = this.redact_drag_start {
                                    if dp == page_num {
                                        if let Some(cur) = ui.ctx().pointer_interact_pos() {
                                            let preview = Rect::from_two_pos(start, cur).intersect(rect);
                                            ui.painter().rect_filled(preview, 0.0, t.error_bg.linear_multiply(0.75));
                                            ui.painter().rect_stroke(preview, 0.0, Stroke::new(1.5_f32, t.error), StrokeKind::Middle);
                                            if resp.drag_stopped() {
                                                let x0 = ((preview.left() - rect.left()) / rect.width()).clamp(0.0, 1.0);
                                                let y0 = ((preview.top() - rect.top()) / rect.height()).clamp(0.0, 1.0);
                                                let x1 = ((preview.right() - rect.left()) / rect.width()).clamp(0.0, 1.0);
                                                let y1 = ((preview.bottom() - rect.top()) / rect.height()).clamp(0.0, 1.0);
                                                if (x1 - x0) > 0.01 && (y1 - y0) > 0.01 {
                                                    this.redact_rects.push(pdf_engine::RedactionRect { page: page_num, x0, y0, x1, y1 });
                                                }
                                                this.redact_drag_start = None;
                                            }
                                        }
                                    }
                                }
                                ui.add_space(SP_12);
                            }
                        });
                });
                for pidx in to_req {
                    this.request_lazy_page(pidx, preview_w_px);
                }
            },
            |this, ui, w| {
                Self::framed_panel(ui, w, |ui| {
                    ui.label(theme::type_section_title("Redaction Regions", t));
                    ui.add_space(SP_4);
                    ui.label(theme::type_caption(format!("{} box(es) marked", this.redact_rects.len()), t));
                    let mut remove_idx = None;
                    for (i, r) in this.redact_rects.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(theme::type_caption(format!("P{} ({:.0}%, {:.0}%)", r.page, r.x0 * 100.0, r.y0 * 100.0), t));
                            if ui_kit::icon_button(ui, 24.0, false, true, true, "Remove box", |p, rect, c| {
                                icons::paint_ui_icon(p, rect, UiIcon::X, c);
                            })
                            .clicked()
                            {
                                remove_idx = Some(i);
                            }
                        });
                    }
                    if let Some(i) = remove_idx {
                        this.redact_rects.remove(i);
                    }
                    ui.add_space(SP_12);
                    ui.label(theme::type_muted(
                        "Redaction strips matching text/image operators inside the boxes and draws solid black overlays.",
                        t,
                    ));
                    ui.add_space(SP_16);
                    let can_go = this.single_pdf.is_some() && !this.redact_rects.is_empty();
                    if ui_kit::primary_button(ui, "Redact Permanently & Save", can_go, true).clicked() {
                        if let Err(err) = this.validate_for_save(Tool::Redact) {
                            this.status = StatusMessage::Error(err);
                        } else {
                            this.save_pdf_dialog(DialogTarget::SaveRedact, "redacted.pdf");
                        }
                    }
                });
            },
        );
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        let t = theme::tokens(ui.ctx());
        ui_kit::tool_header(
            ui,
            IconKind::RustPdfLogo,
            "Settings",
            "Preferences stored locally on your device — 100% offline.",
        );
        ui.add_space(SP_16);
        let w = ui.available_width().min(760.0);
        let mut dirty = false;

        ui_kit::card(ui, SP_24 as i8, |ui| {
            ui.set_width((w - SP_32 - SP_16 - 2.0).max(260.0));

            // Appearance (Light / Dark / System)
            ui_kit::settings_row(
                ui,
                "Appearance",
                "Choose Light, Dark, or follow your Windows system theme.",
                |ui| {
                    let mut mode_idx = match self.config.theme_mode {
                        crate::config::ThemeMode::Light => 0,
                        crate::config::ThemeMode::Dark => 1,
                        crate::config::ThemeMode::System => 2,
                    };
                    if ui_kit::segmented_control(
                        ui,
                        "settings_theme_seg",
                        &["Light", "Dark", "System"],
                        &mut mode_idx,
                    ) {
                        self.config.theme_mode = match mode_idx {
                            1 => crate::config::ThemeMode::Dark,
                            2 => crate::config::ThemeMode::System,
                            _ => crate::config::ThemeMode::Light,
                        };
                        let sys_dark = ui
                            .ctx()
                            .system_theme()
                            .map(|th| th == egui::Theme::Dark)
                            .unwrap_or(false);
                        theme::apply_studio_theme(
                            ui.ctx(),
                            self.config.theme_mode.resolve_dark(sys_dark),
                        );
                        dirty = true;
                    }
                },
            );

            // Preview quality (directly controls lazy render width)
            ui_kit::settings_row(
                ui,
                "Preview Quality",
                "Higher quality renders crisper PDF pages using slightly more memory.",
                |ui| {
                    let mut q_idx = match self.config.preview_quality {
                        crate::config::PreviewQuality::Low => 0,
                        crate::config::PreviewQuality::Balanced => 1,
                        crate::config::PreviewQuality::High => 2,
                    };
                    if ui_kit::segmented_control(
                        ui,
                        "settings_qual_seg",
                        &["Low", "Balanced", "High"],
                        &mut q_idx,
                    ) {
                        self.config.preview_quality = match q_idx {
                            0 => crate::config::PreviewQuality::Low,
                            2 => crate::config::PreviewQuality::High,
                            _ => crate::config::PreviewQuality::Balanced,
                        };
                        self.lazy_preview_cache.clear();
                        self.lazy_preview_order.clear();
                        dirty = true;
                    }
                },
            );

            // Default PDF Viewer (per-user Windows file association with --view)
            let assoc_desc = if let Some(msg) = &self.pdf_assoc_message {
                msg.clone()
            } else if self.pdf_assoc_registered {
                "Registered for 'Open with RustPDF' (opens directly in View PDF).".to_string()
            } else {
                "Register RustPDF in Windows Default Apps to open PDFs in View PDF mode."
                    .to_string()
            };
            ui_kit::settings_row(ui, "Default PDF Viewer", &assoc_desc, |ui| {
                if self.pdf_assoc_registered
                    && ui_kit::ghost_button(ui, "Unregister", false, true).clicked()
                {
                    match crate::windows_integration::unregister_pdf_viewer() {
                        Ok(()) => {
                            self.pdf_assoc_registered = false;
                            self.pdf_assoc_message =
                                Some("Removed RustPDF PDF viewer registration.".to_string());
                        }
                        Err(e) => {
                            self.pdf_assoc_message = Some(format!("Unregister failed: {e}"));
                        }
                    }
                }
                if ui_kit::secondary_button(ui, "Set Default", true).clicked() {
                    if let Ok(exe) = std::env::current_exe() {
                        match crate::windows_integration::register_as_pdf_viewer(&exe) {
                            Ok(()) => {
                                self.pdf_assoc_registered = true;
                                let _ = crate::windows_integration::open_windows_default_apps();
                                self.pdf_assoc_message = Some(
                                    "Registered! Choose RustPDF under .pdf in Windows Default Apps."
                                        .to_string(),
                                );
                            }
                            Err(e) => {
                                self.pdf_assoc_message = Some(format!("Registration failed: {e}"));
                            }
                        }
                    }
                }
            });

            // Quick-Open PDF Viewer global hotkey
            let hk_desc = self.hotkey_status.clone().unwrap_or_else(|| {
                "In-app Alt+Space always opens View PDF. Enable a system-wide hotkey while running."
                    .to_string()
            });
            ui_kit::settings_row(ui, "Quick-Open Hotkey", &hk_desc, |ui| {
                let mut hk_idx = match self.config.quick_open_hotkey {
                    crate::config::QuickOpenHotkey::Off => 0,
                    crate::config::QuickOpenHotkey::AltSpace => 1,
                    crate::config::QuickOpenHotkey::CtrlAltP => 2,
                };
                if ui_kit::segmented_control(
                    ui,
                    "settings_hotkey_seg",
                    &["Off", "Alt+Space", "Ctrl+Alt+P"],
                    &mut hk_idx,
                ) {
                    let chosen = match hk_idx {
                        1 => crate::config::QuickOpenHotkey::AltSpace,
                        2 => crate::config::QuickOpenHotkey::CtrlAltP,
                        _ => crate::config::QuickOpenHotkey::Off,
                    };
                    self.config.quick_open_hotkey = chosen;
                    self.apply_global_hotkey(ui.ctx(), chosen);
                    dirty = true;
                }
            });

            // Ask before overwrite
            ui_kit::settings_row(
                ui,
                "Ask before overwriting",
                "Show a confirmation dialog when saving over an existing PDF.",
                |ui| {
                    if ui_kit::toggle_switch(ui, &mut self.config.ask_before_overwrite, true)
                        .clicked()
                    {
                        dirty = true;
                    }
                },
            );

            // Local error log
            ui_kit::settings_row(
                ui,
                "Write local error log",
                "Append errors to rustpdf.log in your local app data folder.",
                |ui| {
                    if ui_kit::toggle_switch(ui, &mut self.config.enable_local_log, true).clicked()
                    {
                        dirty = true;
                    }
                },
            );

            // Default output folder with working Browse… button
            let dir_txt = self
                .config
                .default_output_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "Remember last used folder".to_string());
            ui_kit::settings_row(ui, "Default output folder", &dir_txt, |ui| {
                if self.config.default_output_dir.is_some()
                    && ui_kit::ghost_button(ui, "Clear", false, true).clicked()
                {
                    self.config.default_output_dir = None;
                    dirty = true;
                }
                if ui_kit::secondary_button_with_icon(
                    ui,
                    Some(UiIcon::Folder),
                    "Browse…",
                    true,
                    false,
                )
                .clicked()
                {
                    self.pick_folder_dialog(DialogTarget::DefaultOutputDir);
                }
            });

            // History & Config
            ui_kit::settings_row(
                ui,
                "History & Data",
                "Clear recent files and tools, or inspect local config folder.",
                |ui| {
                    if ui_kit::secondary_button(ui, "Open Folder", true).clicked() {
                        let dir = crate::config::app_data_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        #[cfg(windows)]
                        let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
                    }
                    if ui_kit::ghost_button(ui, "Clear History", false, true).clicked() {
                        self.config.recent_files.clear();
                        self.config.recent_tools.clear();
                        self.recent_tools.clear();
                        dirty = true;
                    }
                },
            );

            ui.add_space(SP_8);
            ui.label(theme::type_section_title("Privacy & About", t));
            ui.add_space(SP_4);
            ui.label(theme::type_body(
                format!(
                    "RustPDF v{} — {} offline PDF tools",
                    env!("CARGO_PKG_VERSION"),
                    ALL_TOOLS.len()
                ),
                t,
            ));
            ui.label(theme::type_caption(
                "All PDF processing stays on your device. No usage telemetry.",
                t,
            ));
            #[cfg(windows)]
            self.notices.settings(ui);
            ui.add_space(SP_4);
            ui.label(theme::type_muted(
                format!("Config file: {}", crate::config::config_path().display()),
                t,
            ));
        });

        if dirty {
            self.config.save();
        }
    }
}

#[cfg(test)]
#[test]
fn tool_layouts_fit_workspace() {
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let mut failures = Vec::new();
    for (width, height) in [
        (748.0, 524.0),
        (864.0, 524.0),
        (948.0, 648.0),
        (1244.0, 748.0),
        (3440.0, 1440.0),
    ] {
        for tool in std::iter::once(Tool::Organize)
            .chain(
                ALL_TOOLS
                    .iter()
                    .map(|m| m.tool)
                    .filter(|t| *t != Tool::Organize),
            )
            .chain([Tool::Home, Tool::Batch, Tool::Settings])
        {
            let mut app = RustPdfApp::default();
            app.active_tool = tool;
            app.config.recent_files.clear();
            for loaded in [false, true] {
                if loaded && tool != Tool::Home {
                    app.single_pdf =
                        Some(PathBuf::from(format!("{}.pdf", "long name ".repeat(14))));
                    app.organize_pages = (1..=12)
                        .map(|original_page| PageTransform {
                            original_page,
                            rotation_delta: 0,
                        })
                        .collect();
                    app.organize_selected.insert(2);
                    let path = app.single_pdf.clone().unwrap();
                    app.single_info = Some(PdfInfo {
                        page_count: 12,
                        file_size_bytes: 1200000,
                        version: "1.7".into(),
                        is_encrypted: false,
                        metadata: Default::default(),
                        bookmarks: vec![],
                        page_sizes_pt: vec![(595.0, 842.0); 12],
                    });
                    app.viewer.set_layout_fixture(path.clone(), 12);
                    app.viewer_synced_request_id = app.active_doc_request_id;
                    app.merge_files = vec![path.clone(), "second.pdf".into()];
                    app.batch_files = app.merge_files.clone();
                    app.img2pdf_files = vec![path.with_extension("png")];
                }
                theme::apply_studio_theme(&ctx, loaded);
                let size = Vec2::new(width, height);
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    ..Default::default()
                };
                let output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default()
                        .frame(Frame::NONE)
                        .show(ctx, |ui| {
                            app.tool_content(ui);
                            if ui.min_rect().width() > width + 1.0 {
                                failures.push(format!(
                                    "{tool:?} loaded={loaded}: {} > {width}",
                                    ui.min_rect().width()
                                ));
                            }
                        });
                });
                let mut labels = Vec::new();
                for shape in output.shapes {
                    if let egui::Shape::Text(text) = shape.shape {
                        for row in &text.galley.rows {
                            let rect = row
                                .rect
                                .translate(text.pos.to_vec2())
                                .intersect(shape.clip_rect);
                            if rect.width() < 4.0 || rect.height() < 5.0 {
                                continue;
                            }
                            let label = text.galley.text().to_owned();
                            for (bounds, other) in &labels {
                                if rect.shrink(1.5).intersects(*bounds) {
                                    failures.push(format!("{tool:?} {width} loaded={loaded}: {label} overlaps {other}"));
                                }
                            }
                            labels.push((rect, label));
                        }
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[cfg(test)]
#[test]
fn organize_group_drag_moves_all_selected_pages() {
    let make = |n: usize| -> Vec<PageTransform> {
        (1..=n)
            .map(|p| PageTransform {
                original_page: p as u32,
                rotation_delta: 0,
            })
            .collect()
    };
    let order = |pages: &[PageTransform]| -> Vec<u32> {
        pages.iter().map(|p| p.original_page).collect()
    };

    let mut pages = make(5);
    let mut selected: HashSet<usize> = [1, 3].into_iter().collect();
    assert_eq!(reorder_organize_pages(&mut pages, &mut selected, 1, 4), Some(3));
    assert_eq!(order(&pages), vec![1, 3, 5, 2, 4]);
    let mut sel: Vec<usize> = selected.iter().copied().collect();
    sel.sort_unstable();
    assert_eq!(sel, vec![3, 4]);

    let before = order(&pages);
    let mut inside = selected.clone();
    assert_eq!(reorder_organize_pages(&mut pages, &mut inside, 3, 4), None);
    assert_eq!(order(&pages), before);
    assert_eq!(inside, selected);

    let mut single_sel: HashSet<usize> = [0, 2].into_iter().collect();
    assert_eq!(reorder_organize_pages(&mut pages, &mut single_sel, 1, 0), Some(0));
    assert_eq!(order(&pages), vec![3, 1, 5, 2, 4]);
    assert_eq!(single_sel, HashSet::from([0]));
    assert_eq!(reorder_organize_pages(&mut pages, &mut single_sel, 0, 0), None);
}

#[cfg(test)]
#[test]
fn recent_picker_and_organize_save_paths() {
    fn finish(app: &mut RustPdfApp) {
        let ctx = egui::Context::default();
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        while app.processing.is_some() || app.pending_inspect.is_some() {
            assert!(Instant::now() < deadline);
            app.poll_background(&ctx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let dir = crate::tests::TempDirGuard::new("organize_picker");
    let input = dir.join("recent document.pdf");
    let copy = dir.join("copy.pdf");
    crate::tests::p2_make_pdf(&input, 3, "Original");
    let original = std::fs::read(&input).unwrap();
    let mut app = RustPdfApp::default();
    app.config.recent_files = vec![input.clone()];
    app.handle_dialog_result(DialogResult::File(
        DialogTarget::SinglePdf,
        Some(input.clone()),
    ));
    finish(&mut app);
    assert_eq!(app.active_tool, Tool::View);
    assert_eq!(app.organize_pages.len(), 3);
    assert_eq!(app.config.recent_files.len(), 1);
    app.navigate_to(Tool::Organize);
    app.organize_pages.swap(0, 2);
    let id = app.active_doc_request_id;
    app.handle_dialog_result(DialogResult::File(
        DialogTarget::SaveOrganize(id),
        Some(input.clone()),
    ));
    assert!(app.processing.is_none());
    app.handle_dialog_result(DialogResult::File(
        DialogTarget::SaveOrganize(id),
        Some(copy.clone()),
    ));
    finish(&mut app);
    assert!(std::fs::read(&input).unwrap() == original);
    let first_page = |path: &Path| {
        lopdf::Document::load(path)
            .unwrap()
            .extract_text(&[1])
            .unwrap()
    };
    assert!(first_page(&copy).contains("Original 3"));
    app.trigger_active_tool_save();
    let pending = app.pending_overwrite.take().unwrap();
    assert!(std::fs::read(&input).unwrap() == original);
    app.execute_dialog_result(pending);
    finish(&mut app);
    assert!(matches!(app.status, StatusMessage::Success(_)));
    assert!(std::fs::read(&input).unwrap() != original);
    assert!(first_page(&input).contains("Original 3"));
    assert_eq!(app.organize_pages[0].original_page, 1);
}

#[cfg(test)]
#[test]
fn native_save_results_do_not_add_duplicate_confirmation() {
    let dir = crate::tests::TempDirGuard::new("overwrite_guard");
    let pdf_out = dir.join("existing.pdf");
    let txt_out = dir.join("existing.txt");
    std::fs::write(&pdf_out, b"old pdf").unwrap();
    std::fs::write(&txt_out, b"old text").unwrap();

    let mut app = RustPdfApp::default();
    assert!(app.config.ask_before_overwrite);

    app.handle_dialog_result(DialogResult::File(
        DialogTarget::SaveCompress,
        Some(pdf_out.clone()),
    ));
    assert!(app.pending_overwrite.is_none());

    app.handle_dialog_result(DialogResult::File(
        DialogTarget::SaveSelectedText,
        Some(txt_out.clone()),
    ));
    assert!(app.pending_overwrite.is_none());
}

#[cfg(test)]
#[test]
fn direct_save_original_still_asks_before_overwrite() {
    let dir = crate::tests::TempDirGuard::new("save_original_guard");
    let target = dir.join("original.pdf");
    std::fs::write(&target, b"keep me").unwrap();

    let mut app = RustPdfApp::default();
    app.handle_dialog_result(DialogResult::File(
        DialogTarget::SaveOriginal(1),
        Some(target.clone()),
    ));
    assert!(
        app.pending_overwrite.is_some(),
        "the direct save has no native picker, so the app must confirm"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"keep me");

    app.pending_overwrite = None;
    app.config.ask_before_overwrite = false;
    let res = DialogResult::File(DialogTarget::SaveOriginal(2), Some(target.clone()));
    assert!(!app.needs_overwrite_confirmation(&res));
}

#[cfg(test)]
#[test]
fn organize_export_does_not_replace_source_pdf() {
    let dir = crate::tests::TempDirGuard::new("organize_source_guard");
    let input = dir.join("source.pdf");
    let mut app = organize_app_with_selection(&input);
    let original = std::fs::read(&input).unwrap();

    app.handle_dialog_result(DialogResult::File(
        DialogTarget::SaveOrganize(7),
        Some(input.clone()),
    ));
    assert_source_pdf_untouched(&app, &input, &original);
}

#[cfg(test)]
fn organize_app_with_selection(input: &Path) -> RustPdfApp {
    crate::tests::p2_make_pdf(input, 3, "Selected Source");

    let ctx = egui::Context::default();
    let mut app = RustPdfApp::default();
    app.handle_dialog_result(DialogResult::File(
        DialogTarget::SinglePdf,
        Some(input.to_path_buf()),
    ));
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    while app.processing.is_some() || app.pending_inspect.is_some() {
        assert!(Instant::now() < deadline);
        app.poll_background(&ctx);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    app.navigate_to(Tool::Organize);
    app.organize_selected.insert(0);
    app
}

#[cfg(test)]
fn assert_source_pdf_untouched(app: &RustPdfApp, input: &Path, original: &[u8]) {
    assert!(app.processing.is_none());
    assert!(app.pending_overwrite.is_none());
    assert!(
        matches!(app.status, StatusMessage::Error(ref msg)
            if msg.contains("different filename")),
        "expected a redirect to choose another filename, got {:?}",
        app.status
    );
    assert_eq!(std::fs::read(input).unwrap(), original);
}

#[cfg(test)]
#[test]
fn selected_pdf_export_does_not_replace_source_pdf() {
    let dir = crate::tests::TempDirGuard::new("selected_export_source_guard");
    let input = dir.join("source.pdf");
    let mut app = organize_app_with_selection(&input);
    let original = std::fs::read(&input).unwrap();

    app.handle_dialog_result(DialogResult::File(
        DialogTarget::SaveSelectedPdf,
        Some(input.clone()),
    ));
    assert_source_pdf_untouched(&app, &input, &original);
}

#[cfg(test)]
#[test]
fn selected_text_export_does_not_replace_source_pdf() {
    let dir = crate::tests::TempDirGuard::new("selected_text_source_guard");
    let input = dir.join("source.pdf");
    let mut app = organize_app_with_selection(&input);
    let original = std::fs::read(&input).unwrap();

    // A typed name in the text dialog can keep the source ".pdf" extension, so
    // the guard has to reject it before anything is written.
    app.handle_dialog_result(DialogResult::File(
        DialogTarget::SaveSelectedText,
        Some(input.clone()),
    ));
    assert_source_pdf_untouched(&app, &input, &original);
}
