//! Discord-inspired Clips gallery and lossless MP4 trimmer for Replay Buffer & saved clips.

use std::collections::{HashMap, HashSet};
use std::f32::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Align, Button, Color32, ColorImage, ComboBox, CornerRadius, FontId, Layout, Margin, Painter, Pos2, Rect,
    RichText, Sense, Stroke, TextureHandle, TextureOptions, pos2, vec2,
};

use crate::bg::BackgroundCache;
use crate::config::BackgroundMode;
use crate::i18n::tr;
use crate::mp4::{self, ClipInfo};
use crate::theme::{
    self, ACCENT, ACCENT_HOVER, ACCENT_SOFT, CARD_BORDER, CARD_BORDER_HOVER, CARD_RADIUS, CARD_SOLID, CARD_TINT,
    CLIP_CARD_RADIUS, CONTROL_RADIUS, GOLD, GREEN, MODAL_RADIUS, MODAL_SOLID, MODAL_TINT, PILL_BTN, PILL_BTN_HOVER,
    RED, SPECULAR_RIM, TEXT_MAIN, TEXT_SUB, WELL_BORDER, WELL_FILL, WELL_SOLID,
};

const BTN_DARK: Color32 = Color32::from_rgb(0x2A, 0x27, 0x40);

pub fn decode_frame_rgba(path: &Path, at_ms: u64, max_width: u32) -> Result<(u32, u32, Vec<u8>), String> {
    #[cfg(windows)]
    {
        crate::win::clip::decode_frame_rgba(path, at_ms, max_width)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, at_ms, max_width);
        Err("Video frame preview is only implemented on Windows".into())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SidebarFilter {
    Today,
    All,
    Favorites,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DateFilter {
    All,
    Today,
    Last7Days,
}

impl DateFilter {
    const ALL: [Self; 3] = [Self::All, Self::Today, Self::Last7Days];
    fn label(self) -> &'static str {
        match self {
            Self::All => tr!("Todas las fechas", "All Dates"),
            Self::Today => tr!("Hoy", "Today"),
            Self::Last7Days => tr!("Últimos 7 días", "Last 7 Days"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    Newest,
    Oldest,
    Largest,
}

impl SortOrder {
    const ALL: [Self; 3] = [Self::Newest, Self::Oldest, Self::Largest];
    fn label(self) -> &'static str {
        match self {
            Self::Newest => tr!("Más recientes", "Newest"),
            Self::Oldest => tr!("Más antiguos", "Oldest"),
            Self::Largest => tr!("Mayor tamaño", "Largest"),
        }
    }
}

#[derive(Clone)]
pub struct ClipEntry {
    pub path: PathBuf,
    pub stem: String,
    pub modified_secs: u64,
    pub size_bytes: u64,
    pub info: Option<ClipInfo>,
    pub is_new: bool,
}

enum ThumbSlot {
    Pending,
    Ready(TextureHandle),
    Failed,
}

enum WorkerReq {
    Thumbnail { path: PathBuf, modified_secs: u64 },
    PreviewFrame { path: PathBuf, at_ms: u64, seq: u64 },
    Trim { src: PathBuf, dst: PathBuf, start_ms: u64, end_ms: u64, replace: bool },
}

enum WorkerRes {
    Thumbnail {
        path: PathBuf,
        modified_secs: u64,
        info: Option<ClipInfo>,
        frame: Option<(u32, u32, Vec<u8>)>,
    },
    PreviewFrame {
        path: PathBuf,
        seq: u64,
        frame: Result<(u32, u32, Vec<u8>), String>,
    },
    TrimDone {
        dst: PathBuf,
        replace: bool,
        result: Result<ClipInfo, String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragTarget {
    None,
    Start,
    End,
    Playhead,
}

struct ClipEditor {
    path: PathBuf,
    title: String,
    duration_ms: u64,
    start_ms: u64,
    end_ms: u64,
    playhead_ms: u64,
    playing: bool,
    last_step: Instant,
    dragging: DragTarget,
    seq: u64,
    requested_seq: u64,
    requested_at: Option<(u64, Instant)>,
    preview_tex: Option<TextureHandle>,
    preview_error: Option<String>,
    trimming: bool,
}

pub enum ClipsAction {
    None,
    OpenReplaySettings,
    FavoritesChanged,
    ClipSaved { path: PathBuf, replaced: bool },
    ClipFailed { error: String },
}

pub struct ClipsState {
    folder: Option<PathBuf>,
    dirty: bool,
    last_scan: Option<Instant>,
    entries: Vec<ClipEntry>,
    sidebar: SidebarFilter,
    date_filter: DateFilter,
    sort: SortOrder,
    search: String,
    thumbs: HashMap<PathBuf, ThumbSlot>,
    meta_cache: HashMap<(PathBuf, u64), ClipInfo>,
    editor: Option<ClipEditor>,
    confirm_delete: Option<PathBuf>,
    worker_tx: Option<Sender<WorkerReq>>,
    worker_rx: Option<Receiver<WorkerRes>>,
}

impl Default for ClipsState {
    fn default() -> Self {
        Self {
            folder: None,
            dirty: true,
            last_scan: None,
            entries: Vec::new(),
            sidebar: SidebarFilter::All,
            date_filter: DateFilter::All,
            sort: SortOrder::Newest,
            search: String::new(),
            thumbs: HashMap::new(),
            meta_cache: HashMap::new(),
            editor: None,
            confirm_delete: None,
            worker_tx: None,
            worker_rx: None,
        }
    }
}

impl ClipsState {
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Releases cached GPU textures while in Studio view or hidden in tray so idle RAM stays low.
    pub fn release_textures(&mut self) {
        if !self.thumbs.is_empty() {
            self.thumbs.clear();
        }
        if let Some(ed) = &mut self.editor {
            ed.preview_tex = None;
            ed.playing = false;
        }
    }

    pub fn new_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_new).count()
    }

    pub fn sync_badge_count(&mut self, folder: &Path, session_saved: &HashSet<PathBuf>) {
        // Avoid periodic disk `read_dir` scans while in Studio; only rescan when flagged dirty or folder changes.
        if self.dirty || self.folder.as_deref() != Some(folder) {
            self.scan_folder(folder, session_saved);
        }
    }

    fn ensure_worker(&mut self, ctx: &egui::Context) {
        if self.worker_tx.is_some() {
            return;
        }
        let (req_tx, req_rx) = mpsc::channel::<WorkerReq>();
        let (res_tx, res_rx) = mpsc::channel::<WorkerRes>();
        let ctx = ctx.clone();
        if thread::Builder::new()
            .name("clip-worker".into())
            .spawn(move || worker_loop(req_rx, res_tx, ctx))
            .is_ok()
        {
            self.worker_tx = Some(req_tx);
            self.worker_rx = Some(res_rx);
        }
    }

    fn scan_folder(&mut self, folder: &Path, session_saved: &HashSet<PathBuf>) {
        self.folder = Some(folder.to_path_buf());
        self.dirty = false;
        self.last_scan = Some(Instant::now());
        let now_secs = now_unix_secs();
        let mut list = Vec::new();
        if let Ok(read_dir) = fs::read_dir(folder) {
            for item in read_dir.flatten() {
                let path = item.path();
                let is_mp4 = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
                if !is_mp4 {
                    continue;
                }
                let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else { continue };
                if file_name.starts_with('.') {
                    continue;
                }
                let Ok(meta) = item.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                let modified_secs = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(file_name).to_owned();
                let cached_info = self.meta_cache.get(&(path.clone(), modified_secs)).copied();
                let is_new = session_saved.contains(&path) || now_secs.saturating_sub(modified_secs) <= 15 * 60;
                list.push(ClipEntry {
                    path,
                    stem,
                    modified_secs,
                    size_bytes: meta.len(),
                    info: cached_info,
                    is_new,
                });
            }
        }
        list.sort_by(|a, b| b.modified_secs.cmp(&a.modified_secs).then_with(|| a.stem.cmp(&b.stem)));
        self.entries = list;
    }

    fn poll_worker(&mut self, ctx: &egui::Context, action: &mut ClipsAction, folder: &Path, session_saved: &HashSet<PathBuf>) {
        let mut need_rescan = false;
        if let Some(rx) = &self.worker_rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    WorkerRes::Thumbnail { path, modified_secs, info, frame } => {
                        if let Some(info) = info {
                            self.meta_cache.insert((path.clone(), modified_secs), info);
                            if let Some(entry) = self.entries.iter_mut().find(|e| e.path == path) {
                                entry.info = Some(info);
                            }
                        }
                        if let Some((w, h, rgba)) = frame {
                            let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                            let name = format!("clip_thumb_{}", path.display());
                            let tex = ctx.load_texture(name, img, TextureOptions::LINEAR);
                            self.thumbs.insert(path, ThumbSlot::Ready(tex));
                        } else {
                            self.thumbs.insert(path, ThumbSlot::Failed);
                        }
                    }
                    WorkerRes::PreviewFrame { path, seq, frame } => {
                        if let Some(ed) = &mut self.editor
                            && ed.path == path
                            && seq >= ed.requested_seq
                        {
                            ed.requested_seq = seq;
                            match frame {
                                Ok((w, h, rgba)) => {
                                    let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                                    match &mut ed.preview_tex {
                                        Some(tex) => tex.set(img, TextureOptions::LINEAR),
                                        None => ed.preview_tex = Some(ctx.load_texture("clip_editor_preview", img, TextureOptions::LINEAR)),
                                    }
                                    ed.preview_error = None;
                                }
                                Err(e) => {
                                    ed.preview_error = Some(e);
                                }
                            }
                        }
                    }
                    WorkerRes::TrimDone { dst, replace, result } => {
                        if let Some(ed) = &mut self.editor {
                            ed.trimming = false;
                        }
                        match result {
                            Ok(_info) => {
                                self.thumbs.remove(&dst);
                                self.meta_cache.retain(|(p, _), _| p != &dst);
                                self.editor = None;
                                need_rescan = true;
                                *action = ClipsAction::ClipSaved { path: dst, replaced: replace };
                            }
                            Err(e) => {
                                *action = ClipsAction::ClipFailed { error: e };
                            }
                        }
                    }
                }
            }
        }
        if need_rescan {
            self.scan_folder(folder, session_saved);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        folder: &Path,
        save_hotkey: Option<&str>,
        favorites: &mut Vec<PathBuf>,
        session_saved: &HashSet<PathBuf>,
        replay_stats: Option<(usize, usize, i64)>,
        replay_active: bool,
        replay_seconds: u32,
        replay_max_ram_mb: u32,
        bg: &BackgroundCache,
        bg_mode: BackgroundMode,
        frosted: bool,
    ) -> ClipsAction {
        let mut action = ClipsAction::None;
        self.ensure_worker(ctx);
        if self.dirty
            || self.folder.as_deref() != Some(folder)
            || self.last_scan.is_none_or(|t| t.elapsed() > Duration::from_secs(6))
        {
            self.scan_folder(folder, session_saved);
        }
        self.poll_worker(ctx, &mut action, folder, session_saved);

        let now_secs = now_unix_secs();
        let today_start = start_of_today_secs(now_secs);
        let today_count = self.entries.iter().filter(|e| e.modified_secs >= today_start).count();
        let fav_set: HashSet<&PathBuf> = favorites.iter().collect();
        let fav_count = self.entries.iter().filter(|e| fav_set.contains(&e.path)).count();

        let screen = ctx.content_rect();
        let outer = ui.available_rect_before_wrap();
        let pad = 8.0;
        let gap = 8.0;
        let inner = outer.shrink2(vec2(pad, 6.0));
        let sidebar_w = 224.0_f32.min((inner.width() * 0.30).max(180.0));
        let content_w = (inner.width() - sidebar_w - gap).max(240.0);
        let col_h = inner.height().max(180.0);

        let sidebar_rect = Rect::from_min_size(inner.min, vec2(sidebar_w, col_h));
        let gallery_rect = Rect::from_min_size(pos2(sidebar_rect.right() + gap, inner.top()), vec2(content_w, col_h));
        let panel_fill = if frosted { CARD_TINT } else { CARD_SOLID };
        let sb_blur = if frosted { bg.panel_blur_sample(screen, sidebar_rect, bg_mode) } else { None };
        let gl_blur = if frosted { bg.panel_blur_sample(screen, gallery_rect, bg_mode) } else { None };
        theme::paint_glass_panel(ui.painter(), sidebar_rect, CornerRadius::same(CARD_RADIUS), panel_fill, SPECULAR_RIM, sb_blur, true);
        theme::paint_glass_panel(ui.painter(), gallery_rect, CornerRadius::same(CARD_RADIUS), panel_fill, CARD_BORDER, gl_blur, true);

        ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.allocate_ui_with_layout(vec2(sidebar_w, col_h), Layout::top_down(Align::Min), |ui| {
                    egui::Frame::new().inner_margin(Margin::same(14)).show(ui, |ui| {
                        ui.set_width((sidebar_w - 28.0).max(150.0));
                        ui.set_min_height((col_h - 28.0).max(140.0));
                        ui.vertical(|ui| {
                            self.sidebar_ui(
                                ui,
                                save_hotkey,
                                today_count,
                                self.entries.len(),
                                fav_count,
                                folder,
                                replay_stats,
                                replay_active,
                                replay_seconds,
                                replay_max_ram_mb,
                                &mut action,
                            );
                        });
                    });
                });

                ui.allocate_ui_with_layout(vec2(content_w, col_h), Layout::top_down(Align::Min), |ui| {
                    egui::Frame::new().inner_margin(Margin::same(16)).show(ui, |ui| {
                        ui.set_width((content_w - 32.0).max(200.0));
                        ui.set_min_height((col_h - 32.0).max(140.0));
                        ui.vertical(|ui| {
                            self.gallery_ui(ui, ctx, folder, favorites, session_saved, today_start, now_secs, &mut action);
                        });
                    });
                });
            });
        });

        self.editor_modal(ctx, &mut action, frosted);
        self.delete_modal(ctx, folder, session_saved, favorites, &mut action, frosted);
        action
    }

    #[allow(clippy::too_many_arguments)]
    fn sidebar_ui(
        &mut self,
        ui: &mut egui::Ui,
        save_hotkey: Option<&str>,
        today_count: usize,
        all_count: usize,
        fav_count: usize,
        folder: &Path,
        replay_stats: Option<(usize, usize, i64)>,
        replay_active: bool,
        replay_seconds: u32,
        replay_max_ram_mb: u32,
        action: &mut ClipsAction,
    ) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Clips", "Clips")).size(17.0).strong().color(TEXT_MAIN));
            if let Some(combo) = save_hotkey.filter(|s| !s.is_empty()) {
                for key in combo.split('+').take(3) {
                    egui::Frame::new()
                        .fill(WELL_FILL)
                        .stroke(Stroke::new(1.0, CARD_BORDER))
                        .corner_radius(6)
                        .inner_margin(Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.label(RichText::new(key.trim().to_ascii_uppercase()).size(10.0).strong().color(TEXT_SUB));
                        });
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
                if resp.hovered() {
                    ui.painter().circle_filled(r.center(), 13.0, PILL_BTN_HOVER);
                } else {
                    ui.painter().circle_filled(r.center(), 13.0, PILL_BTN);
                }
                paint_refresh_icon(ui.painter(), r.center(), 6.5, if resp.hovered() { TEXT_MAIN } else { TEXT_SUB });
                if resp.on_hover_text(tr!("Actualizar lista de clips", "Refresh clips list")).clicked() {
                    self.dirty = true;
                }
            });
        });
        ui.add_space(12.0);

        let nav_w = ui.available_width();
        let nav_row = |ui: &mut egui::Ui, active: bool, kind: u8, label: &str, badge: Option<(usize, Color32)>| -> bool {
            let (rect, resp) = ui.allocate_exact_size(vec2(nav_w, 34.0), Sense::click());
            let bg = if active {
                ACCENT_SOFT
            } else if resp.hovered() {
                PILL_BTN
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(rect, CornerRadius::same(CONTROL_RADIUS), bg);
            if active {
                ui.painter().rect_stroke(rect, CornerRadius::same(CONTROL_RADIUS), Stroke::new(1.0, ACCENT), egui::StrokeKind::Inside);
            }
            let fg = if active { TEXT_MAIN } else { TEXT_SUB };
            let icon_center = pos2(rect.left() + 18.0, rect.center().y);
            match kind {
                0 => paint_clock_icon(ui.painter(), icon_center, 6.0, fg),
                1 => paint_film_icon(ui.painter(), icon_center, 6.5, fg),
                _ => paint_star(ui.painter(), icon_center, 6.5, active, fg),
            }
            ui.painter().text(pos2(rect.left() + 34.0, rect.center().y), egui::Align2::LEFT_CENTER, label, FontId::proportional(13.5), fg);
            if let Some((count, pill_col)) = badge
                && count > 0
            {
                let text = count.to_string();
                let pill_w = if count >= 100 { 28.0 } else if count >= 10 { 23.0 } else { 19.0 };
                let pill_rect = Rect::from_center_size(pos2(rect.right() - 10.0 - pill_w * 0.5, rect.center().y), vec2(pill_w, 18.0));
                ui.painter().rect_filled(pill_rect, CornerRadius::same(9), pill_col);
                ui.painter().text(pill_rect.center(), egui::Align2::CENTER_CENTER, &text, FontId::proportional(10.5), Color32::WHITE);
            }
            resp.clicked()
        };

        if nav_row(ui, self.sidebar == SidebarFilter::Today, 0, tr!("Hoy", "Today"), Some((today_count, PILL_BTN))) {
            self.sidebar = SidebarFilter::Today;
        }
        ui.add_space(3.0);
        if nav_row(ui, self.sidebar == SidebarFilter::All, 1, tr!("Todos los clips", "All Clips"), Some((all_count, RED))) {
            self.sidebar = SidebarFilter::All;
        }
        ui.add_space(3.0);
        if nav_row(ui, self.sidebar == SidebarFilter::Favorites, 2, tr!("Favoritos", "Favorites"), Some((fav_count, PILL_BTN))) {
            self.sidebar = SidebarFilter::Favorites;
        }

        ui.add_space(18.0);
        // Mini KPI Card for Replay Buffer
        egui::Frame::new()
            .fill(WELL_FILL)
            .stroke(Stroke::new(1.0, WELL_BORDER))
            .corner_radius(12)
            .inner_margin(Margin::same(11))
            .show(ui, |ui| {
                ui.set_width((nav_w - 22.0).max(120.0));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("REPLAY BUFFER").size(10.5).strong().color(TEXT_SUB));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let status = if replay_active { tr!("Activo", "Active") } else { tr!("Inactivo", "Idle") };
                        let col = if replay_active { GREEN } else { TEXT_SUB };
                        ui.label(RichText::new(status).size(10.5).strong().color(col));
                        let (dot_r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                        ui.painter().circle_filled(dot_r.center(), 3.5, col);
                    });
                });
                ui.add_space(6.0);
                let (kpi_big, kpi_sub) = match replay_stats {
                    Some((used, cap, span_ticks)) => {
                        let used_mb = used as f64 / (1024.0 * 1024.0);
                        let cap_mb = if cap > 0 { cap as f64 / (1024.0 * 1024.0) } else { f64::from(replay_max_ram_mb) };
                        let secs = (span_ticks / 10_000_000).max(0);
                        (format!("{used_mb:.1} MB"), format!("{secs}s / {replay_seconds}s • {cap_mb:.0} MB"))
                    }
                    None => (format!("{replay_seconds}s"), format!("Max {replay_max_ram_mb} MB")),
                };
                ui.label(RichText::new(kpi_big).size(20.0).strong().color(TEXT_MAIN));
                ui.label(RichText::new(kpi_sub).small().color(TEXT_SUB));
                let folder_name = folder.file_name().and_then(|n| n.to_str()).unwrap_or("Clips");
                ui.add(egui::Label::new(RichText::new(folder_name).small().color(TEXT_SUB)).truncate());
                ui.add_space(8.0);
                if ui
                    .add_sized(
                        [ui.available_width(), 28.0],
                        Button::new(RichText::new(tr!("Ajustes de Replay", "Replay Settings")).color(TEXT_MAIN))
                            .fill(PILL_BTN)
                            .corner_radius(CONTROL_RADIUS),
                    )
                    .clicked()
                {
                    *action = ClipsAction::OpenReplaySettings;
                }
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn gallery_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        folder: &Path,
        favorites: &mut Vec<PathBuf>,
        session_saved: &HashSet<PathBuf>,
        today_start: u64,
        now_secs: u64,
        action: &mut ClipsAction,
    ) {
        let heading = match self.sidebar {
            SidebarFilter::Today => tr!("Clips de hoy", "Today's Clips"),
            SidebarFilter::All => tr!("Todos los clips", "All Clips"),
            SidebarFilter::Favorites => tr!("Favoritos", "Favorites"),
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(heading).size(17.0).strong().color(TEXT_MAIN));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(Button::new(tr!("Abrir carpeta", "Open Folder")).fill(PILL_BTN).corner_radius(CONTROL_RADIUS))
                    .on_hover_text(folder.display().to_string())
                    .clicked()
                {
                    crate::platform::sys::open_folder(folder);
                }
            });
        });
        ui.add_space(10.0);

        // Recessed pill search + filter toolbar
        let toolbar_w = ui.available_width();
        ui.horizontal(|ui| {
            let search_w = (toolbar_w - 268.0).clamp(120.0, 420.0);
            egui::Frame::new()
                .fill(WELL_FILL)
                .stroke(Stroke::new(1.0, WELL_BORDER))
                .corner_radius(CONTROL_RADIUS)
                .inner_margin(Margin::symmetric(8, 2))
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .desired_width((search_w - 18.0).max(90.0))
                            .frame(egui::Frame::NONE)
                            .hint_text(tr!("Buscar clip…", "Search")),
                    );
                });
            ComboBox::from_id_salt("clips_date")
                .width(120.0)
                .selected_text(self.date_filter.label())
                .show_ui(ui, |ui| {
                    for opt in DateFilter::ALL {
                        ui.selectable_value(&mut self.date_filter, opt, opt.label());
                    }
                });
            ComboBox::from_id_salt("clips_sort")
                .width(120.0)
                .selected_text(self.sort.label())
                .show_ui(ui, |ui| {
                    for opt in SortOrder::ALL {
                        ui.selectable_value(&mut self.sort, opt, opt.label());
                    }
                });
        });
        ui.add_space(12.0);

        let query = self.search.trim().to_ascii_lowercase();
        let week_start = now_secs.saturating_sub(7 * 86_400);
        let mut filtered: Vec<ClipEntry> = self
            .entries
            .iter()
            .filter(|e| {
                if !query.is_empty() && !e.stem.to_ascii_lowercase().contains(&query) {
                    return false;
                }
                match self.sidebar {
                    SidebarFilter::Today if e.modified_secs < today_start => return false,
                    SidebarFilter::Favorites if !favorites.contains(&e.path) => return false,
                    _ => {}
                }
                match self.date_filter {
                    DateFilter::All => true,
                    DateFilter::Today => e.modified_secs >= today_start,
                    DateFilter::Last7Days => e.modified_secs >= week_start,
                }
            })
            .cloned()
            .collect();

        match self.sort {
            SortOrder::Newest => filtered.sort_by(|a, b| b.modified_secs.cmp(&a.modified_secs)),
            SortOrder::Oldest => filtered.sort_by(|a, b| a.modified_secs.cmp(&b.modified_secs)),
            SortOrder::Largest => filtered.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes)),
        }

        if filtered.is_empty() {
            ui.add_space(48.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(tr!("No hay clips todavía", "No clips found yet")).size(15.0).strong().color(TEXT_MAIN));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(tr!(
                        "Guarda un Replay o graba un vídeo en esta carpeta para verlo aquí.",
                        "Save a Replay or record an MP4 into this folder to manage and trim clips here."
                    ))
                    .small()
                    .color(TEXT_SUB),
                );
            });
            return;
        }

        let today_group: Vec<ClipEntry> = filtered.iter().filter(|e| e.modified_secs >= today_start).cloned().collect();
        let earlier_group: Vec<ClipEntry> = filtered.iter().filter(|e| e.modified_secs < today_start).cloned().collect();

        egui::ScrollArea::vertical().id_salt("clips_grid").auto_shrink([false, false]).show(ui, |ui| {
            if !today_group.is_empty() {
                ui.label(RichText::new(tr!("Hoy", "Today")).size(14.0).strong().color(TEXT_MAIN));
                ui.add_space(8.0);
                self.clip_grid(ui, ctx, &today_group, favorites, session_saved, action);
                ui.add_space(16.0);
            }
            if !earlier_group.is_empty() {
                ui.label(RichText::new(tr!("Anteriores", "Earlier")).size(14.0).strong().color(TEXT_MAIN));
                ui.add_space(8.0);
                self.clip_grid(ui, ctx, &earlier_group, favorites, session_saved, action);
            }
        });
    }

    fn clip_grid(
        &mut self,
        ui: &mut egui::Ui,
        _ctx: &egui::Context,
        items: &[ClipEntry],
        favorites: &mut Vec<PathBuf>,
        _session_saved: &HashSet<PathBuf>,
        action: &mut ClipsAction,
    ) {
        let spacing = 12.0;
        let avail_w = (ui.available_width() - 6.0).max(240.0);
        let cols = ((avail_w + spacing) / 270.0).floor().clamp(1.0, 4.0) as usize;
        let card_w = ((avail_w - spacing * (cols.saturating_sub(1) as f32)) / cols as f32).floor();

        for row in items.chunks(cols) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                for entry in row {
                    self.clip_card(ui, card_w, entry, favorites, action);
                }
            });
            ui.add_space(spacing);
        }
    }

    fn clip_card(
        &mut self,
        ui: &mut egui::Ui,
        card_w: f32,
        entry: &ClipEntry,
        favorites: &mut Vec<PathBuf>,
        action: &mut ClipsAction,
    ) {
        if !self.thumbs.contains_key(&entry.path) {
            self.thumbs.insert(entry.path.clone(), ThumbSlot::Pending);
            if let Some(tx) = &self.worker_tx {
                let _ = tx.send(WorkerReq::Thumbnail {
                    path: entry.path.clone(),
                    modified_secs: entry.modified_secs,
                });
            }
        }

        let thumb_w = card_w - 2.0;
        let thumb_h = (thumb_w * 9.0 / 16.0).round();
        let is_fav = favorites.contains(&entry.path);
        let mut open_edit = false;

        ui.allocate_ui_with_layout(vec2(card_w, thumb_h + 94.0), Layout::top_down(Align::Min), |ui| {
            let hover_id = ui.make_persistent_id((&entry.path, "card_hover"));
            let card_hovered = ui.data(|d| d.get_temp::<bool>(hover_id)).unwrap_or(false);
            let card_frame = egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(12, 11, 22, 198))
                .stroke(Stroke::new(1.0, if card_hovered { CARD_BORDER_HOVER } else { CARD_BORDER }))
                .corner_radius(CLIP_CARD_RADIUS)
                .inner_margin(Margin::same(0))
                .show(ui, |ui| {
                    ui.set_width(card_w - 2.0);
                    ui.vertical(|ui| {
                        let (thumb_rect, thumb_resp) = ui.allocate_exact_size(vec2(thumb_w, thumb_h), Sense::click());
                        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                        let thumb_radius = CornerRadius { nw: CLIP_CARD_RADIUS, ne: CLIP_CARD_RADIUS, sw: 0, se: 0 };
                        match self.thumbs.get(&entry.path) {
                            Some(ThumbSlot::Ready(tex)) => {
                                let shape = egui::epaint::RectShape::filled(thumb_rect, thumb_radius, Color32::WHITE)
                                    .with_texture(tex.id(), uv);
                                ui.painter().add(shape);
                            }
                            _ => {
                                ui.painter().rect_filled(thumb_rect, thumb_radius, WELL_SOLID);
                                ui.painter().text(thumb_rect.center(), egui::Align2::CENTER_CENTER, "MP4", FontId::proportional(14.0), TEXT_SUB);
                            }
                        }

                        // NEW badge top-left
                        if entry.is_new {
                            let badge_rect = Rect::from_min_size(pos2(thumb_rect.left() + 8.0, thumb_rect.top() + 8.0), vec2(38.0, 18.0));
                            ui.painter().rect_filled(badge_rect, CornerRadius::same(9), RED);
                            ui.painter().text(badge_rect.center(), egui::Align2::CENTER_CENTER, "NEW", FontId::proportional(10.0), Color32::WHITE);
                        }

                        // Duration pill bottom-right
                        if let Some(info) = entry.info
                            && info.duration_ms > 0
                        {
                            let dur_text = format_duration_short(info.duration_ms);
                            let pill_rect = Rect::from_min_size(pos2(thumb_rect.right() - 48.0, thumb_rect.bottom() - 24.0), vec2(40.0, 18.0));
                            ui.painter().rect_filled(pill_rect, CornerRadius::same(6), Color32::from_rgba_unmultiplied(10, 9, 18, 215));
                            ui.painter().text(pill_rect.center(), egui::Align2::CENTER_CENTER, &dur_text, FontId::proportional(10.5), Color32::WHITE);
                        }

                        // Top-right card overlay vector icon pills
                        let icon_size = vec2(26.0, 24.0);
                        let pill_bg = Color32::from_rgba_unmultiplied(14, 13, 24, 212);
                        let pill_hover = Color32::from_rgba_unmultiplied(46, 42, 72, 235);
                        let mut any_overlay_hit = false;

                        let r_star = Rect::from_min_size(pos2(thumb_rect.right() - 34.0, thumb_rect.top() + 8.0), icon_size);
                        let star_resp = ui.interact(r_star, ui.scope_id().with((&entry.path, "fav")), Sense::click());
                        ui.painter().rect_filled(r_star, CornerRadius::same(7), if star_resp.hovered() { pill_hover } else { pill_bg });
                        ui.painter().rect_stroke(r_star, CornerRadius::same(7), Stroke::new(1.0, CARD_BORDER), egui::StrokeKind::Inside);
                        paint_star(ui.painter(), r_star.center(), 6.5, is_fav, if is_fav { GOLD } else { TEXT_MAIN });
                        if star_resp.hovered() {
                            any_overlay_hit = true;
                        }
                        if star_resp.on_hover_text(tr!("Favorito", "Toggle Favorite")).clicked() {
                            if let Some(pos) = favorites.iter().position(|p| p == &entry.path) {
                                favorites.remove(pos);
                            } else {
                                favorites.push(entry.path.clone());
                            }
                            *action = ClipsAction::FavoritesChanged;
                        }

                        let r_del = Rect::from_min_size(pos2(thumb_rect.right() - 64.0, thumb_rect.top() + 8.0), icon_size);
                        let del_resp = ui.interact(
                            r_del,
                            ui.scope_id().with((&entry.path, "del")),
                            if is_fav { Sense::hover() } else { Sense::click() },
                        );
                        ui.painter().rect_filled(
                            r_del,
                            CornerRadius::same(7),
                            if !is_fav && del_resp.hovered() { pill_hover } else { pill_bg },
                        );
                        ui.painter().rect_stroke(r_del, CornerRadius::same(7), Stroke::new(1.0, CARD_BORDER), egui::StrokeKind::Inside);
                        let del_col = if is_fav { Color32::from_rgb(0x6E, 0x73, 0x82) } else { Color32::from_rgb(0xEE, 0x7E, 0x86) };
                        paint_trash(ui.painter(), r_del.center(), 6.0, del_col);
                        if is_fav {
                            ui.painter().line_segment(
                                [pos2(r_del.left() + 5.0, r_del.bottom() - 5.0), pos2(r_del.right() - 5.0, r_del.top() + 5.0)],
                                Stroke::new(1.5, GOLD),
                            );
                        }
                        if del_resp.hovered() {
                            any_overlay_hit = true;
                        }
                        let del_tip = if is_fav {
                            tr!("Clip favorito protegido (quita la estrella para borrar)", "Favorited clip is protected (unstar to delete)")
                        } else {
                            tr!("Eliminar clip", "Delete Clip")
                        };
                        if del_resp.on_hover_text(del_tip).clicked() && !is_fav {
                            self.confirm_delete = Some(entry.path.clone());
                        }

                        let r_folder = Rect::from_min_size(pos2(thumb_rect.right() - 94.0, thumb_rect.top() + 8.0), icon_size);
                        let folder_resp = ui.interact(r_folder, ui.scope_id().with((&entry.path, "fld")), Sense::click());
                        ui.painter().rect_filled(r_folder, CornerRadius::same(7), if folder_resp.hovered() { pill_hover } else { pill_bg });
                        ui.painter().rect_stroke(r_folder, CornerRadius::same(7), Stroke::new(1.0, CARD_BORDER), egui::StrokeKind::Inside);
                        paint_dots(ui.painter(), r_folder.center(), TEXT_MAIN);
                        if folder_resp.hovered() {
                            any_overlay_hit = true;
                        }
                        if folder_resp.on_hover_text(tr!("Mostrar en carpeta", "Show in Folder")).clicked() {
                            crate::platform::sys::show_in_folder(&entry.path);
                        }

                        if thumb_resp.clicked() && !any_overlay_hit {
                            open_edit = true;
                        }

                        // Bottom card body: Title + meta + [Edit] [Open]
                        egui::Frame::new().inner_margin(Margin::same(10)).show(ui, |ui| {
                            ui.set_width((card_w - 22.0).max(120.0));
                            ui.vertical(|ui| {
                                ui.add(egui::Label::new(RichText::new(&entry.stem).strong().color(TEXT_MAIN)).truncate());
                                let mb = entry.size_bytes as f64 / (1024.0 * 1024.0);
                                let meta_line = match entry.info {
                                    Some(info) if info.height > 0 => format!("{}p • {mb:.1} MB", info.height),
                                    _ => format!("{mb:.1} MB"),
                                };
                                ui.label(RichText::new(meta_line).small().color(TEXT_SUB));
                                ui.add_space(6.0);
                                let btn_w = ((ui.available_width() - 8.0) * 0.5).max(56.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if icon_action_button(ui, btn_w, 28.0, BTN_DARK, TEXT_MAIN, tr!("✎ Editar", "✎ Edit"), ActionIcon::Pencil)
                                        .on_hover_text(tr!("Recortar duración del clip sin pérdida", "Losslessly trim clip start/end"))
                                        .clicked()
                                    {
                                        open_edit = true;
                                    }
                                    if icon_action_button(ui, btn_w, 28.0, ACCENT, Color32::WHITE, tr!("▶ Abrir", "▶ Open"), ActionIcon::Play)
                                        .on_hover_text(tr!("Reproducir este clip", "Play clip in default player"))
                                        .clicked()
                                    {
                                        crate::platform::sys::open_file(&entry.path);
                                    }
                                });
                            });
                        });
                    });
                });
            let hovered_now = ui.rect_contains_pointer(card_frame.response.rect);
            ui.data_mut(|d| d.insert_temp(hover_id, hovered_now));
        });

        if open_edit {
            self.open_editor(entry);
        }
    }

    fn open_editor(&mut self, entry: &ClipEntry) {
        let probed = entry.info.or_else(|| mp4::probe_mp4(&entry.path).ok()).unwrap_or_default();
        let duration_ms = probed.duration_ms.max(1000);
        let ed = ClipEditor {
            path: entry.path.clone(),
            title: entry.stem.clone(),
            duration_ms,
            start_ms: 0,
            end_ms: duration_ms,
            playhead_ms: 0,
            playing: false,
            last_step: Instant::now(),
            dragging: DragTarget::None,
            seq: 1,
            requested_seq: 0,
            requested_at: Some((0, Instant::now())),
            preview_tex: None,
            preview_error: None,
            trimming: false,
        };
        if let Some(tx) = &self.worker_tx {
            let _ = tx.send(WorkerReq::PreviewFrame { path: ed.path.clone(), at_ms: 0, seq: 1 });
        }
        self.editor = Some(ed);
    }

    fn editor_modal(&mut self, ctx: &egui::Context, _action: &mut ClipsAction, frosted: bool) {
        let Some(mut ed) = self.editor.take() else { return };
        let mut keep_open = true;

        if ed.playing && !ed.trimming {
            if ed.last_step.elapsed() >= Duration::from_millis(160) {
                ed.last_step = Instant::now();
                let next = ed.playhead_ms + 160;
                ed.playhead_ms = if next >= ed.end_ms { ed.start_ms } else { next };
                ed.seq += 1;
                ed.requested_at = Some((ed.playhead_ms, Instant::now()));
                if let Some(tx) = &self.worker_tx {
                    let _ = tx.send(WorkerReq::PreviewFrame { path: ed.path.clone(), at_ms: ed.playhead_ms, seq: ed.seq });
                }
            }
            ctx.request_repaint_after(Duration::from_millis(80));
        }

        // Fit preview height smoothly inside smaller laptop screens (e.g. 1280x720) without clipping bottom buttons!
        let avail = ctx.content_rect();
        let max_modal_h = (avail.height() - 48.0).max(340.0);
        let preview_h: f32 = (max_modal_h - 198.0).clamp(170.0, 325.0);
        let preview_w: f32 = (preview_h * 16.0 / 9.0).min((avail.width() - 80.0).max(380.0)).max(540.0_f32.min(avail.width() - 60.0));

        let resp = egui::Modal::new(egui::Id::unique("clip_trim_editor"))
            .frame(
                egui::Frame::new()
                    .fill(if frosted { MODAL_TINT } else { MODAL_SOLID })
                    .stroke(Stroke::new(1.0, SPECULAR_RIM))
                    .corner_radius(MODAL_RADIUS)
                    .inner_margin(16),
            )
            .show(ctx, |ui| {
                ui.set_width(preview_w);
                ui.horizontal(|ui| {
                    let (icon_r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    paint_scissors(ui.painter(), icon_r.center(), 6.5, TEXT_MAIN);
                    ui.add(egui::Label::new(RichText::new(&ed.title).size(15.5).strong().color(TEXT_MAIN)).truncate());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format_duration_ms(ed.duration_ms)).small().color(TEXT_SUB));
                    });
                });
                ui.add_space(8.0);

                // 16:9 Frame Preview
                let (preview_rect, _) = ui.allocate_exact_size(vec2(preview_w, preview_h), Sense::hover());
                ui.painter().rect_filled(preview_rect, CornerRadius::same(10), Color32::BLACK);
                if let Some(tex) = &ed.preview_tex {
                    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                    let fit = fit_rect_in(preview_rect, tex.aspect_ratio());
                    ui.painter().image(tex.id(), fit, uv, Color32::WHITE);
                } else if let Some(err) = &ed.preview_error {
                    ui.painter().text(preview_rect.center(), egui::Align2::CENTER_CENTER, err, FontId::proportional(13.0), RED);
                } else {
                    ui.painter().text(preview_rect.center(), egui::Align2::CENTER_CENTER, tr!("Cargando vista previa…", "Decoding frame…"), FontId::proportional(13.0), TEXT_SUB);
                }

                ui.add_space(8.0);
                // Easy, chunky 48px-tall Interactive Trim Timeline
                let mut seek_to: Option<(u64, bool)> = None;
                let (track_rect, track_resp) = ui.allocate_exact_size(vec2(preview_w, 48.0), Sense::click_and_drag());
                let dur = (ed.duration_ms.max(1)) as f32;
                let pad = 7.0;
                let inner_left = track_rect.left() + pad;
                let inner_w = (track_rect.width() - pad * 2.0).max(40.0);
                let start_x = inner_left + (ed.start_ms as f32 / dur) * inner_w;
                let end_x = inner_left + (ed.end_ms as f32 / dur) * inner_w;
                let play_x = inner_left + (ed.playhead_ms as f32 / dur) * inner_w;

                let p = ui.painter();
                p.rect_filled(track_rect, CornerRadius::same(CONTROL_RADIUS), WELL_SOLID);
                p.rect_stroke(track_rect, CornerRadius::same(CONTROL_RADIUS), Stroke::new(1.0, WELL_BORDER), egui::StrokeKind::Inside);
                // Subtle tick ruler lines across timeline
                for step in 1..10 {
                    let tx = inner_left + inner_w * (step as f32 / 10.0);
                    p.vline(tx, track_rect.top() + 8.0..=track_rect.bottom() - 8.0, Stroke::new(1.0, Color32::from_rgb(0x2A, 0x26, 0x3D)));
                }
                // Highlight kept selection range
                let sel_rect = Rect::from_min_max(pos2(start_x, track_rect.top() + 4.0), pos2(end_x.max(start_x + 6.0), track_rect.bottom() - 4.0));
                p.rect_filled(sel_rect, CornerRadius::same(6), ACCENT_SOFT);
                p.rect_stroke(sel_rect, CornerRadius::same(6), Stroke::new(2.0, ACCENT), egui::StrokeKind::Inside);

                // Hover detection for Start / End handles so cursor glow helps grab easily
                let hover_pos = track_resp.hover_pos();
                let hover_start = ed.dragging == DragTarget::Start || hover_pos.is_some_and(|hp| (hp.x - start_x).abs() <= 14.0);
                let hover_end = ed.dragging == DragTarget::End || (!hover_start && hover_pos.is_some_and(|hp| (hp.x - end_x).abs() <= 14.0));

                // Wide 14px grab handles with crisp grip lines
                for &(hx, active) in &[(start_x, hover_start), (end_x, hover_end)] {
                    let hrect = Rect::from_center_size(pos2(hx, track_rect.center().y), vec2(14.0, 44.0));
                    let hcol = if active { ACCENT_HOVER } else { ACCENT };
                    p.rect_filled(hrect, CornerRadius::same(5), hcol);
                    for gx in [-2.0, 2.0] {
                        p.line_segment([pos2(hx + gx, track_rect.center().y - 8.0), pos2(hx + gx, track_rect.center().y + 8.0)], Stroke::new(1.5, Color32::WHITE));
                    }
                }
                // Playhead needle with top triangle cap
                p.vline(play_x, track_rect.top() + 2.0..=track_rect.bottom() - 2.0, Stroke::new(2.0, Color32::WHITE));
                p.add(egui::Shape::convex_polygon(
                    vec![pos2(play_x - 5.0, track_rect.top()), pos2(play_x + 5.0, track_rect.top()), pos2(play_x, track_rect.top() + 7.0)],
                    Color32::WHITE,
                    Stroke::NONE,
                ));

                if (track_resp.drag_started() || track_resp.clicked())
                    && let Some(pointer) = track_resp.interact_pointer_pos()
                {
                    ed.dragging = if (pointer.x - start_x).abs() <= 22.0 && (pointer.x - start_x).abs() <= (pointer.x - end_x).abs() {
                        DragTarget::Start
                    } else if (pointer.x - end_x).abs() <= 22.0 {
                        DragTarget::End
                    } else {
                        DragTarget::Playhead
                    };
                }
                if (track_resp.dragged() || track_resp.clicked())
                    && let Some(pointer) = track_resp.interact_pointer_pos()
                {
                    let ratio = ((pointer.x - inner_left) / inner_w).clamp(0.0, 1.0);
                    let ms = (ratio * dur).round() as u64;
                    match ed.dragging {
                        DragTarget::Start => {
                            ed.start_ms = ms.min(ed.end_ms.saturating_sub(300));
                            seek_to = Some((ed.start_ms, false));
                        }
                        DragTarget::End => {
                            ed.end_ms = ms.max(ed.start_ms + 300).min(ed.duration_ms);
                            seek_to = Some((ed.end_ms.saturating_sub(50), false));
                        }
                        DragTarget::Playhead | DragTarget::None => {
                            seek_to = Some((ms.clamp(0, ed.duration_ms), false));
                        }
                    }
                }
                if track_resp.drag_stopped() {
                    ed.dragging = DragTarget::None;
                    seek_to = Some((ed.playhead_ms, true));
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let (pb_r, pb_resp) = ui.allocate_exact_size(vec2(32.0, 26.0), Sense::click());
                    ui.painter().rect_filled(pb_r, CornerRadius::same(8), if pb_resp.hovered() { PILL_BTN_HOVER } else { BTN_DARK });
                    if ed.playing {
                        paint_pause_bars(ui.painter(), pb_r.center(), 5.5, Color32::WHITE);
                    } else {
                        paint_play_triangle(ui.painter(), pb_r.center(), 5.5, Color32::WHITE);
                    }
                    if pb_resp.clicked() {
                        ed.playing = !ed.playing;
                        ed.last_step = Instant::now();
                    }
                    if ui
                        .add(Button::new(tr!("[ Inicio", "[ Set Start")).fill(BTN_DARK).corner_radius(8))
                        .on_hover_text(tr!("Fija el inicio del corte en el cabezal actual", "Set trim Start at current Playhead"))
                        .clicked()
                    {
                        ed.start_ms = ed.playhead_ms.min(ed.end_ms.saturating_sub(300));
                        seek_to = Some((ed.start_ms, true));
                    }
                    let mut start_s = ed.start_ms as f64 / 1000.0;
                    if ui.add(egui::DragValue::new(&mut start_s).range(0.0..=(ed.end_ms.saturating_sub(300) as f64 / 1000.0)).speed(0.1).suffix(" s")).changed() {
                        ed.start_ms = (start_s * 1000.0).round() as u64;
                        seek_to = Some((ed.start_ms, true));
                    }
                    let mut end_s = ed.end_ms as f64 / 1000.0;
                    if ui.add(egui::DragValue::new(&mut end_s).range((ed.start_ms + 300) as f64 / 1000.0..=(ed.duration_ms as f64 / 1000.0)).speed(0.1).suffix(" s")).changed() {
                        ed.end_ms = (end_s * 1000.0).round() as u64;
                        seek_to = Some((ed.end_ms.saturating_sub(50), true));
                    }
                    if ui
                        .add(Button::new(tr!("Fin ]", "Set End ]")).fill(BTN_DARK).corner_radius(8))
                        .on_hover_text(tr!("Fija el fin del corte en el cabezal actual", "Set trim End at current Playhead"))
                        .clicked()
                    {
                        ed.end_ms = ed.playhead_ms.max(ed.start_ms + 300).min(ed.duration_ms);
                        seek_to = Some((ed.end_ms.saturating_sub(50), true));
                    }
                    let kept = ed.end_ms.saturating_sub(ed.start_ms);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("{} {}", tr!("Duración:", "Selection:"), format_duration_ms(kept))).color(TEXT_MAIN));
                    });
                });

                if let Some((ms, force)) = seek_to {
                    ed.playhead_ms = ms;
                    let can_send = force || ed.requested_at.is_none_or(|(prev, at)| prev != ms && at.elapsed() > Duration::from_millis(65));
                    if can_send && let Some(tx) = &self.worker_tx {
                        ed.seq += 1;
                        ed.requested_at = Some((ms, Instant::now()));
                        let _ = tx.send(WorkerReq::PreviewFrame { path: ed.path.clone(), at_ms: ms, seq: ed.seq });
                    }
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!ed.trimming && ed.end_ms > ed.start_ms, |ui| {
                        if ui
                            .add(Button::new(RichText::new(tr!("Guardar como copia", "Save as Copy")).color(Color32::WHITE)).fill(ACCENT).corner_radius(CONTROL_RADIUS))
                            .clicked()
                            && let Some(tx) = &self.worker_tx
                        {
                            ed.trimming = true;
                            let dst = unique_trim_copy_path(&ed.path);
                            let _ = tx.send(WorkerReq::Trim { src: ed.path.clone(), dst, start_ms: ed.start_ms, end_ms: ed.end_ms, replace: false });
                        }
                        if ui
                            .add(Button::new(tr!("Reemplazar original", "Trim Original")).fill(BTN_DARK).corner_radius(CONTROL_RADIUS))
                            .clicked()
                            && let Some(tx) = &self.worker_tx
                        {
                            crate::platform::sys::unlock_favorite_path(&ed.path);
                            ed.trimming = true;
                            let _ = tx.send(WorkerReq::Trim { src: ed.path.clone(), dst: ed.path.clone(), start_ms: ed.start_ms, end_ms: ed.end_ms, replace: true });
                        }
                    });
                    if ed.trimming {
                        ui.label(RichText::new(tr!("Recortando MP4 sin pérdida…", "Losslessly trimming MP4…")).small().color(GOLD));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(Button::new(tr!("Cerrar", "Close")).corner_radius(CONTROL_RADIUS)).clicked() {
                            keep_open = false;
                        }
                    });
                });
            });

        if resp.should_close() && !ed.trimming {
            keep_open = false;
        }
        if keep_open {
            self.editor = Some(ed);
        }
    }

    fn delete_modal(
        &mut self,
        ctx: &egui::Context,
        folder: &Path,
        session_saved: &HashSet<PathBuf>,
        favorites: &[PathBuf],
        _action: &mut ClipsAction,
        frosted: bool,
    ) {
        let Some(target) = self.confirm_delete.clone() else { return };
        let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("clip.mp4").to_owned();
        let mut close = false;
        let resp = egui::Modal::new(egui::Id::unique("clip_delete_confirm"))
            .frame(
                egui::Frame::new()
                    .fill(if frosted { MODAL_TINT } else { MODAL_SOLID })
                    .stroke(Stroke::new(1.0, SPECULAR_RIM))
                    .corner_radius(MODAL_RADIUS)
                    .inner_margin(16),
            )
            .show(ctx, |ui| {
                ui.set_width(360.0);
                ui.label(RichText::new(tr!("Eliminar clip", "Delete Clip")).size(15.5).strong().color(TEXT_MAIN));
                ui.add_space(6.0);
                ui.label(tr!("¿Seguro que quieres borrar '{}' del disco?", "Delete '{}' permanently from disk?", name));
                ui.add_space(12.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(Button::new(tr!("Cancelar", "Cancel")).corner_radius(CONTROL_RADIUS)).clicked() {
                        close = true;
                    }
                    if ui
                        .add(Button::new(RichText::new(tr!("Eliminar", "Delete")).color(Color32::WHITE)).fill(RED).corner_radius(CONTROL_RADIUS))
                        .clicked()
                        && !favorites.contains(&target)
                    {
                        let _ = fs::remove_file(&target);
                        self.thumbs.remove(&target);
                        self.scan_folder(folder, session_saved);
                        close = true;
                    }
                });
            });
        if resp.should_close() || close {
            self.confirm_delete = None;
        }
    }
}

#[derive(Clone, Copy)]
enum ActionIcon {
    Pencil,
    Play,
}

fn icon_action_button(
    ui: &mut egui::Ui,
    w: f32,
    h: f32,
    fill: Color32,
    fg: Color32,
    raw_label: &str,
    icon: ActionIcon,
) -> egui::Response {
    // Strip fallback symbol prefixes kept for translation keys while painting crisp vector icons.
    let label = raw_label.trim_start_matches(['✎', '▶', ' ']);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    let bg = if resp.hovered() {
        Color32::from_rgb(fill.r().saturating_add(16), fill.g().saturating_add(16), fill.b().saturating_add(16))
    } else {
        fill
    };
    ui.painter().rect_filled(rect, CornerRadius::same(CONTROL_RADIUS), bg);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), FontId::proportional(13.0), fg);
    let total_w = 14.0 + 5.0 + galley.size().x;
    let start_x = rect.center().x - total_w * 0.5;
    let icon_c = pos2(start_x + 7.0, rect.center().y);
    match icon {
        ActionIcon::Pencil => paint_pencil(ui.painter(), icon_c, 5.5, fg),
        ActionIcon::Play => paint_play_triangle(ui.painter(), icon_c, 5.0, fg),
    }
    ui.painter().galley(pos2(start_x + 19.0, rect.center().y - galley.size().y * 0.5), galley, fg);
    resp
}

fn paint_star(p: &Painter, c: Pos2, r: f32, filled: bool, color: Color32) {
    let mut pts = Vec::with_capacity(10);
    for i in 0..10 {
        let a = (i as f32) * (TAU / 10.0) - TAU * 0.25;
        let rad = if i % 2 == 0 { r } else { r * 0.44 };
        pts.push(pos2(c.x + a.cos() * rad, c.y + a.sin() * rad));
    }
    if filled {
        p.add(egui::Shape::convex_polygon(pts.clone(), color, Stroke::NONE));
    }
    pts.push(pts[0]);
    p.add(egui::Shape::line(pts, Stroke::new(1.3, color)));
}

fn paint_trash(p: &Painter, c: Pos2, r: f32, color: Color32) {
    let stroke = Stroke::new(1.3, color);
    p.line_segment([pos2(c.x - r, c.y - r * 0.55), pos2(c.x + r, c.y - r * 0.55)], stroke);
    p.line_segment([pos2(c.x - r * 0.4, c.y - r * 0.85), pos2(c.x + r * 0.4, c.y - r * 0.85)], stroke);
    let body = Rect::from_min_max(pos2(c.x - r * 0.72, c.y - r * 0.55), pos2(c.x + r * 0.72, c.y + r * 0.9));
    p.rect_stroke(body, CornerRadius::same(1), stroke, egui::StrokeKind::Middle);
    p.line_segment([pos2(c.x - r * 0.25, c.y - r * 0.15), pos2(c.x - r * 0.25, c.y + r * 0.55)], stroke);
    p.line_segment([pos2(c.x + r * 0.25, c.y - r * 0.15), pos2(c.x + r * 0.25, c.y + r * 0.55)], stroke);
}

fn paint_dots(p: &Painter, c: Pos2, color: Color32) {
    for dx in [-4.5, 0.0, 4.5] {
        p.circle_filled(pos2(c.x + dx, c.y), 1.5, color);
    }
}

fn paint_pencil(p: &Painter, c: Pos2, r: f32, color: Color32) {
    let s = Stroke::new(1.5, color);
    p.line_segment([pos2(c.x - r * 0.7, c.y + r * 0.7), pos2(c.x + r * 0.7, c.y - r * 0.7)], s);
    p.line_segment([pos2(c.x - r * 0.8, c.y + r * 0.8), pos2(c.x - r * 0.35, c.y + r * 0.8)], s);
}

fn paint_play_triangle(p: &Painter, c: Pos2, r: f32, color: Color32) {
    p.add(egui::Shape::convex_polygon(
        vec![pos2(c.x - r * 0.5, c.y - r * 0.8), pos2(c.x + r * 0.85, c.y), pos2(c.x - r * 0.5, c.y + r * 0.8)],
        color,
        Stroke::NONE,
    ));
}

fn paint_pause_bars(p: &Painter, c: Pos2, r: f32, color: Color32) {
    let w = (r * 0.42).max(2.0);
    p.rect_filled(Rect::from_center_size(pos2(c.x - r * 0.42, c.y), vec2(w, r * 1.5)), CornerRadius::ZERO, color);
    p.rect_filled(Rect::from_center_size(pos2(c.x + r * 0.42, c.y), vec2(w, r * 1.5)), CornerRadius::ZERO, color);
}

fn paint_scissors(p: &Painter, c: Pos2, r: f32, color: Color32) {
    let s = Stroke::new(1.3, color);
    p.circle_stroke(pos2(c.x - r * 0.55, c.y + r * 0.45), r * 0.35, s);
    p.circle_stroke(pos2(c.x - r * 0.55, c.y - r * 0.45), r * 0.35, s);
    p.line_segment([pos2(c.x - r * 0.25, c.y + r * 0.25), pos2(c.x + r * 0.85, c.y - r * 0.55)], s);
    p.line_segment([pos2(c.x - r * 0.25, c.y - r * 0.25), pos2(c.x + r * 0.85, c.y + r * 0.55)], s);
}

fn paint_clock_icon(p: &Painter, c: Pos2, r: f32, color: Color32) {
    let s = Stroke::new(1.3, color);
    p.circle_stroke(c, r, s);
    p.line_segment([c, pos2(c.x, c.y - r * 0.55)], s);
    p.line_segment([c, pos2(c.x + r * 0.45, c.y)], s);
}

fn paint_film_icon(p: &Painter, c: Pos2, r: f32, color: Color32) {
    let rect = Rect::from_center_size(c, vec2(r * 2.0, r * 1.6));
    let s = Stroke::new(1.3, color);
    p.rect_stroke(rect, CornerRadius::same(2), s, egui::StrokeKind::Middle);
    p.line_segment([pos2(rect.left(), rect.top() + r * 0.45), pos2(rect.right(), rect.top() + r * 0.45)], s);
}

fn paint_refresh_icon(p: &Painter, c: Pos2, r: f32, color: Color32) {
    let s = Stroke::new(1.4, color);
    let pts: Vec<Pos2> = (0..=14)
        .map(|i| {
            let a = -0.3 + (i as f32 / 14.0) * (TAU * 0.78);
            pos2(c.x + a.cos() * r, c.y + a.sin() * r)
        })
        .collect();
    if let Some(&tip) = pts.last() {
        p.line_segment([tip, pos2(tip.x - 3.5, tip.y - 1.0)], s);
        p.line_segment([tip, pos2(tip.x + 1.0, tip.y - 3.5)], s);
    }
    p.add(egui::Shape::line(pts, s));
}

fn worker_loop(rx: Receiver<WorkerReq>, tx: Sender<WorkerRes>, ctx: egui::Context) {
    while let Ok(first) = rx.recv() {
        let mut queue = vec![first];
        while let Ok(next) = rx.try_recv() {
            if let WorkerReq::PreviewFrame { path, .. } = &next {
                queue.retain(|item| !matches!(item, WorkerReq::PreviewFrame { path: p, .. } if p == path));
            }
            queue.push(next);
        }
        for req in queue {
            let res = match req {
                WorkerReq::Thumbnail { path, modified_secs } => {
                    let info = mp4::probe_mp4(&path).ok();
                    let thumb_ms = info.map_or(0, |i| (i.duration_ms / 4).min(1500));
                    let frame = decode_frame_rgba(&path, thumb_ms, 360).ok();
                    WorkerRes::Thumbnail { path, modified_secs, info, frame }
                }
                WorkerReq::PreviewFrame { path, at_ms, seq } => {
                    let frame = decode_frame_rgba(&path, at_ms, 720);
                    WorkerRes::PreviewFrame { path, seq, frame }
                }
                WorkerReq::Trim { src, dst, start_ms, end_ms, replace } => {
                    let result = mp4::trim_mp4(&src, &dst, start_ms, end_ms);
                    WorkerRes::TrimDone { dst, replace, result }
                }
            };
            if tx.send(res).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    }
}

fn unique_trim_copy_path(src: &Path) -> PathBuf {
    let dir = src.parent().unwrap_or_else(|| Path::new("."));
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("clip");
    for n in 1..1000u32 {
        let name = if n == 1 { format!("{stem}_trim.mp4") } else { format!("{stem}_trim_{n}.mp4") };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}_trim_copy.mp4"))
}

fn fit_rect_in(bounds: Rect, aspect: f32) -> Rect {
    if aspect <= 0.0 {
        return bounds;
    }
    let bounds_aspect = bounds.width() / bounds.height().max(1.0);
    let (w, h) = if aspect > bounds_aspect {
        (bounds.width(), bounds.width() / aspect)
    } else {
        (bounds.height() * aspect, bounds.height())
    };
    Rect::from_center_size(bounds.center(), vec2(w, h))
}

fn now_unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn start_of_today_secs(now_secs: u64) -> u64 {
    now_secs.saturating_sub(24 * 3600)
}

fn format_duration_short(ms: u64) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}

fn format_duration_ms(ms: u64) -> String {
    let tenths = (ms / 100) % 10;
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}.{tenths}")
}
