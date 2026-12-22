//! Discord-inspired Clips gallery and lossless MP4 trimmer for Replay Buffer & saved clips.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Align, Button, Color32, ColorImage, ComboBox, CornerRadius, FontId, Layout, Margin, Rect, RichText,
    Sense, Stroke, TextureHandle, TextureOptions, pos2, vec2,
};

use crate::i18n::tr;
use crate::mp4::{self, ClipInfo};

const SIDEBAR_BG: Color32 = Color32::from_rgb(0x16, 0x18, 0x1E);
const CONTENT_BG: Color32 = Color32::from_rgb(0x20, 0x22, 0x2A);
const CARD_BG: Color32 = Color32::from_rgb(0x18, 0x1A, 0x21);
const CARD_BORDER: Color32 = Color32::from_rgb(0x32, 0x35, 0x42);
const PILL_ACTIVE: Color32 = Color32::from_rgb(0x2C, 0x30, 0x3C);
const DISCORD_BLUE: Color32 = Color32::from_rgb(0x58, 0x65, 0xF2);
const DISCORD_RED: Color32 = Color32::from_rgb(0xDA, 0x37, 0x3C);
const BTN_DARK: Color32 = Color32::from_rgb(0x2E, 0x31, 0x3D);
const TEXT_MAIN: Color32 = Color32::from_rgb(0xEC, 0xEE, 0xF4);
const TEXT_SUB: Color32 = Color32::from_rgb(0x97, 0x9D, 0xAC);
const GOLD: Color32 = Color32::from_rgb(0xF0, 0xB2, 0x32);
const GREEN_DOT: Color32 = Color32::from_rgb(0x37, 0xD2, 0x47);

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

struct ClipEditor {
    path: PathBuf,
    title: String,
    duration_ms: u64,
    start_ms: u64,
    end_ms: u64,
    playhead_ms: u64,
    playing: bool,
    last_step: Instant,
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
        let should_scan = self.dirty
            || self.folder.as_deref() != Some(folder)
            || self.last_scan.is_none_or(|t| t.elapsed() > Duration::from_secs(12));
        if should_scan {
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
                            Ok(info) => {
                                self.thumbs.remove(&dst);
                                self.meta_cache.retain(|(p, _), _| p != &dst);
                                if replace {
                                    self.editor = None;
                                } else {
                                    self.editor = None;
                                }
                                let _ = info;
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

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            // Left Discord-like Clips Sidebar
            let avail_h = ui.available_height();
            egui::Frame::new().fill(SIDEBAR_BG).inner_margin(Margin::same(12)).show(ui, |ui| {
                ui.set_min_size(vec2(215.0, (avail_h - 24.0).max(120.0)));
                ui.set_max_width(215.0);
                self.sidebar_ui(ui, save_hotkey, today_count, self.entries.len(), fav_count, folder, replay_stats, replay_active, &mut action);
            });

            // Right Gallery Pane
            let avail = ui.available_size();
            egui::Frame::new().fill(CONTENT_BG).inner_margin(Margin::same(18)).show(ui, |ui| {
                ui.set_min_size(vec2((avail.x - 36.0).max(200.0), (avail.y - 36.0).max(120.0)));
                self.gallery_ui(ui, ctx, folder, favorites, session_saved, today_start, now_secs, &mut action);
            });
        });

        self.editor_modal(ctx, &mut action);
        self.delete_modal(ctx, folder, session_saved, favorites, &mut action);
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
        action: &mut ClipsAction,
    ) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Clips", "Clips")).size(16.0).strong().color(TEXT_MAIN));
            if let Some(combo) = save_hotkey.filter(|s| !s.is_empty()) {
                for key in combo.split('+').take(3) {
                    egui::Frame::new()
                        .fill(Color32::from_rgb(0x28, 0x2B, 0x35))
                        .stroke(Stroke::new(1.0, CARD_BORDER))
                        .corner_radius(4)
                        .inner_margin(Margin::symmetric(5, 2))
                        .show(ui, |ui| {
                            ui.label(RichText::new(key.trim().to_ascii_uppercase()).size(10.0).strong().color(TEXT_SUB));
                        });
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(Button::new(RichText::new("↻").size(13.0)).fill(Color32::TRANSPARENT))
                    .on_hover_text(tr!("Actualizar lista de clips", "Refresh clips list"))
                    .clicked()
                {
                    self.dirty = true;
                }
            });
        });
        ui.add_space(12.0);

        let nav_row = |ui: &mut egui::Ui, active: bool, label: &str, badge: Option<(usize, Color32)>| -> bool {
            let fill = if active { PILL_ACTIVE } else { Color32::TRANSPARENT };
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
            let bg = if resp.hovered() && !active { Color32::from_rgb(0x22, 0x25, 0x2E) } else { fill };
            ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
            let text_col = if active { TEXT_MAIN } else { TEXT_SUB };
            ui.painter().text(pos2(rect.left() + 12.0, rect.center().y), egui::Align2::LEFT_CENTER, label, FontId::proportional(13.5), text_col);
            if let Some((count, pill_col)) = badge
                && count > 0
            {
                let text = count.to_string();
                let center = pos2(rect.right() - 18.0, rect.center().y);
                ui.painter().circle_filled(center, 9.0, pill_col);
                ui.painter().text(center, egui::Align2::CENTER_CENTER, &text, FontId::proportional(10.5), Color32::WHITE);
            }
            resp.clicked()
        };

        if nav_row(ui, self.sidebar == SidebarFilter::Today, tr!("Hoy", "Today"), Some((today_count, BTN_DARK))) {
            self.sidebar = SidebarFilter::Today;
        }
        ui.add_space(2.0);
        if nav_row(ui, self.sidebar == SidebarFilter::All, tr!("Todos los clips", "All Clips"), Some((all_count, DISCORD_RED))) {
            self.sidebar = SidebarFilter::All;
        }
        ui.add_space(2.0);
        if nav_row(ui, self.sidebar == SidebarFilter::Favorites, tr!("Favoritos", "Favorites"), Some((fav_count, BTN_DARK))) {
            self.sidebar = SidebarFilter::Favorites;
        }

        ui.add_space(18.0);
        ui.label(RichText::new("REPLAY BUFFER").size(11.0).strong().color(TEXT_SUB));
        ui.add_space(6.0);

        egui::Frame::new()
            .fill(CARD_BG)
            .stroke(Stroke::new(1.0, CARD_BORDER))
            .corner_radius(8)
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (dot_r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                    let dot_col = if replay_active { GREEN_DOT } else { TEXT_SUB };
                    ui.painter().circle_filled(dot_r.center(), 4.0, dot_col);
                    let status = if replay_active { tr!("Activo", "Active") } else { tr!("Inactivo", "Idle") };
                    ui.label(RichText::new(status).strong().small().color(TEXT_MAIN));
                });
                if let Some((used, cap, span_ticks)) = replay_stats {
                    let used_mb = used as f64 / (1024.0 * 1024.0);
                    let cap_mb = cap as f64 / (1024.0 * 1024.0);
                    let secs = (span_ticks / 10_000_000).max(0);
                    let ram_line = if cap > 0 {
                        format!("{used_mb:.1} / {cap_mb:.0} MB • {secs}s")
                    } else {
                        format!("{used_mb:.1} MB • {secs}s")
                    };
                    ui.label(RichText::new(ram_line).small().color(TEXT_SUB));
                }
                let folder_name = folder.file_name().and_then(|n| n.to_str()).unwrap_or("Clips");
                ui.label(RichText::new(folder_name).small().color(TEXT_SUB));
                ui.add_space(6.0);
                if ui
                    .add_sized([ui.available_width(), 24.0], Button::new(tr!("Ajustes de Replay", "Replay Settings")).fill(BTN_DARK))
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
            ui.label(RichText::new(heading).size(16.0).strong().color(TEXT_MAIN));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(Button::new(tr!("Abrir carpeta", "Open Folder")).fill(BTN_DARK))
                    .on_hover_text(folder.display().to_string())
                    .clicked()
                {
                    crate::platform::sys::open_folder(folder);
                }
            });
        });
        ui.add_space(8.0);

        // Search + Date + Sort toolbar matching Discord Clips
        ui.horizontal(|ui| {
            let search_w = (ui.available_width() - 270.0).clamp(130.0, 340.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(search_w)
                    .hint_text(tr!("Buscar clip…", "Search")),
            );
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
        let avail_w = ui.available_width().max(240.0);
        let cols = ((avail_w + spacing) / 285.0).floor().clamp(1.0, 4.0) as usize;
        let card_w = ((avail_w - spacing * (cols.saturating_sub(1) as f32)) / cols as f32).floor();

        for row in items.chunks(cols) {
            ui.horizontal(|ui| {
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
        // Queue background thumbnail & MP4 probe once when visible.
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

        egui::Frame::new()
            .fill(CARD_BG)
            .stroke(Stroke::new(1.0, CARD_BORDER))
            .corner_radius(10)
            .inner_margin(Margin::same(0))
            .show(ui, |ui| {
                ui.set_width(card_w);
                let (thumb_rect, _) = ui.allocate_exact_size(vec2(thumb_w, thumb_h), Sense::hover());
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                match self.thumbs.get(&entry.path) {
                    Some(ThumbSlot::Ready(tex)) => {
                        ui.painter().image(tex.id(), thumb_rect, uv, Color32::WHITE);
                    }
                    _ => {
                        ui.painter().rect_filled(thumb_rect, CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, Color32::from_rgb(0x12, 0x14, 0x19));
                        ui.painter().text(thumb_rect.center(), egui::Align2::CENTER_CENTER, "MP4", FontId::proportional(14.0), TEXT_SUB);
                    }
                }

                // NEW badge top-left
                if entry.is_new {
                    let badge_rect = Rect::from_min_size(pos2(thumb_rect.left() + 8.0, thumb_rect.top() + 8.0), vec2(38.0, 18.0));
                    ui.painter().rect_filled(badge_rect, CornerRadius::same(9), DISCORD_RED);
                    ui.painter().text(badge_rect.center(), egui::Align2::CENTER_CENTER, "NEW", FontId::proportional(10.0), Color32::WHITE);
                }

                // Duration pill bottom-right
                if let Some(info) = entry.info
                    && info.duration_ms > 0
                {
                    let dur_text = format_duration_short(info.duration_ms);
                    let pill_rect = Rect::from_min_size(pos2(thumb_rect.right() - 50.0, thumb_rect.bottom() - 24.0), vec2(42.0, 18.0));
                    ui.painter().rect_filled(pill_rect, CornerRadius::same(5), Color32::from_rgba_unmultiplied(0x0D, 0x0E, 0x12, 210));
                    ui.painter().text(pill_rect.center(), egui::Align2::CENTER_CENTER, &dur_text, FontId::proportional(10.5), Color32::WHITE);
                }

                // Top-right card overlay icons: Folder (...), Delete (Trash), Star (Favorite)
                let icon_size = vec2(26.0, 24.0);
                let pill_bg = Color32::from_rgba_unmultiplied(0x12, 0x14, 0x1A, 200);
                let draw_overlay_btn = |x_off: f32, text: &str, color: Color32, tip: &str| -> bool {
                    let r = Rect::from_min_size(pos2(thumb_rect.right() - x_off, thumb_rect.top() + 8.0), icon_size);
                    let resp = ui.interact(r, ui.scope_id().with((&entry.path, text)), Sense::click());
                    let bg = if resp.hovered() { Color32::from_rgb(0x2B, 0x2E, 0x3A) } else { pill_bg };
                    ui.painter().rect_filled(r, CornerRadius::same(6), bg);
                    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, text, FontId::proportional(12.5), color);
                    resp.on_hover_text(tip).clicked()
                };

                if draw_overlay_btn(34.0, if is_fav { "★" } else { "☆" }, if is_fav { GOLD } else { TEXT_MAIN }, tr!("Favorito", "Toggle Favorite")) {
                    if let Some(pos) = favorites.iter().position(|p| p == &entry.path) {
                        favorites.remove(pos);
                    } else {
                        favorites.push(entry.path.clone());
                    }
                    *action = ClipsAction::FavoritesChanged;
                }
                if draw_overlay_btn(64.0, "🗑", Color32::from_rgb(0xEE, 0x7E, 0x86), tr!("Eliminar clip", "Delete Clip")) {
                    self.confirm_delete = Some(entry.path.clone());
                }
                if draw_overlay_btn(94.0, "…", TEXT_MAIN, tr!("Mostrar en carpeta", "Show in Folder")) {
                    crate::platform::sys::show_in_folder(&entry.path);
                }

                // Bottom metadata + buttons
                egui::Frame::new().inner_margin(Margin::same(10)).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(&entry.stem).strong().color(TEXT_MAIN)).truncate());
                    ui.horizontal(|ui| {
                        let mb = entry.size_bytes as f64 / (1024.0 * 1024.0);
                        let meta_line = match entry.info {
                            Some(info) if info.height > 0 => format!("{}p • {mb:.1} MB", info.height),
                            _ => format!("{mb:.1} MB"),
                        };
                        ui.label(RichText::new(meta_line).small().color(TEXT_SUB));
                    });
                    ui.add_space(6.0);
                    let btn_w = ((ui.available_width() - 8.0) * 0.5).max(60.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ui
                            .add_sized([btn_w, 28.0], Button::new(RichText::new(tr!("✎ Editar", "✎ Edit")).color(TEXT_MAIN)).fill(BTN_DARK))
                            .on_hover_text(tr!("Recortar duración del clip sin pérdida", "Losslessly trim clip start/end"))
                            .clicked()
                        {
                            self.open_editor(entry);
                        }
                        if ui
                            .add_sized([btn_w, 28.0], Button::new(RichText::new(tr!("▶ Abrir", "▶ Open")).color(Color32::WHITE)).fill(DISCORD_BLUE))
                            .on_hover_text(tr!("Reproducir este clip", "Play clip in default player"))
                            .clicked()
                        {
                            crate::platform::sys::open_file(&entry.path);
                        }
                    });
                });
            });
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

    fn editor_modal(&mut self, ctx: &egui::Context, _action: &mut ClipsAction) {
        let Some(mut ed) = self.editor.take() else { return };
        let mut keep_open = true;

        // Lightweight playback scrubber (~6 fps frame decode while Play is toggled).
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

        let resp = egui::Modal::new(egui::Id::unique("clip_trim_editor"))
            .frame(egui::Frame::new().fill(CARD_BG).stroke(Stroke::new(1.0, CARD_BORDER)).corner_radius(10).inner_margin(16))
            .show(ctx, |ui| {
                ui.set_width(660.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("✂ {}", ed.title)).size(16.0).strong().color(TEXT_MAIN));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format_duration_ms(ed.duration_ms)).small().color(TEXT_SUB));
                    });
                });
                ui.add_space(10.0);

                // 16:9 Frame Preview
                let preview_w: f32 = 628.0;
                let preview_h = (preview_w * 9.0 / 16.0).round();
                let (preview_rect, _) = ui.allocate_exact_size(vec2(preview_w, preview_h), Sense::hover());
                ui.painter().rect_filled(preview_rect, CornerRadius::same(8), Color32::BLACK);
                if let Some(tex) = &ed.preview_tex {
                    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                    let aspect = tex.aspect_ratio();
                    let fit = fit_rect_in(preview_rect, aspect);
                    ui.painter().image(tex.id(), fit, uv, Color32::WHITE);
                } else if let Some(err) = &ed.preview_error {
                    ui.painter().text(preview_rect.center(), egui::Align2::CENTER_CENTER, err, FontId::proportional(13.0), DISCORD_RED);
                } else {
                    ui.painter().text(preview_rect.center(), egui::Align2::CENTER_CENTER, tr!("Cargando vista previa…", "Decoding frame…"), FontId::proportional(13.0), TEXT_SUB);
                }

                ui.add_space(10.0);
                // Interactive Trim Timeline
                let mut seek_to: Option<u64> = None;
                let (track_rect, track_resp) = ui.allocate_exact_size(vec2(preview_w, 34.0), Sense::click_and_drag());
                let dur = (ed.duration_ms.max(1)) as f32;
                let start_x = track_rect.left() + (ed.start_ms as f32 / dur) * track_rect.width();
                let end_x = track_rect.left() + (ed.end_ms as f32 / dur) * track_rect.width();
                let play_x = track_rect.left() + (ed.playhead_ms as f32 / dur) * track_rect.width();

                let p = ui.painter();
                p.rect_filled(track_rect, CornerRadius::same(6), Color32::from_rgb(0x11, 0x13, 0x18));
                let sel_rect = Rect::from_min_max(pos2(start_x, track_rect.top() + 3.0), pos2(end_x.max(start_x + 4.0), track_rect.bottom() - 3.0));
                p.rect_filled(sel_rect, CornerRadius::same(4), Color32::from_rgba_unmultiplied(0x58, 0x65, 0xF2, 85));
                p.rect_stroke(sel_rect, CornerRadius::same(4), Stroke::new(1.5, DISCORD_BLUE), egui::StrokeKind::Inside);
                // Trim handles
                p.rect_filled(Rect::from_min_max(pos2(start_x - 3.0, track_rect.top()), pos2(start_x + 3.0, track_rect.bottom())), CornerRadius::same(2), DISCORD_BLUE);
                p.rect_filled(Rect::from_min_max(pos2(end_x - 3.0, track_rect.top()), pos2(end_x + 3.0, track_rect.bottom())), CornerRadius::same(2), DISCORD_BLUE);
                // Playhead line
                p.vline(play_x, track_rect.y_range(), Stroke::new(2.0, Color32::WHITE));

                if (track_resp.dragged() || track_resp.clicked())
                    && let Some(pointer) = track_resp.interact_pointer_pos()
                {
                    let ratio = ((pointer.x - track_rect.left()) / track_rect.width()).clamp(0.0, 1.0);
                    let ms = (ratio * dur).round() as u64;
                    if (pointer.x - start_x).abs() < 12.0 {
                        ed.start_ms = ms.min(ed.end_ms.saturating_sub(300));
                        seek_to = Some(ed.start_ms);
                    } else if (pointer.x - end_x).abs() < 12.0 {
                        ed.end_ms = ms.max(ed.start_ms + 300).min(ed.duration_ms);
                        seek_to = Some(ed.end_ms.saturating_sub(50));
                    } else {
                        seek_to = Some(ms.clamp(0, ed.duration_ms));
                    }
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let play_txt = if ed.playing { "⏸" } else { "▶" };
                    if ui.add(Button::new(play_txt).fill(BTN_DARK).min_size(vec2(34.0, 26.0))).clicked() {
                        ed.playing = !ed.playing;
                        ed.last_step = Instant::now();
                    }
                    ui.label(tr!("Inicio:", "Start:"));
                    let mut start_s = ed.start_ms as f64 / 1000.0;
                    if ui.add(egui::DragValue::new(&mut start_s).range(0.0..=(ed.end_ms.saturating_sub(300) as f64 / 1000.0)).speed(0.1).suffix(" s")).changed() {
                        ed.start_ms = (start_s * 1000.0).round() as u64;
                        seek_to = Some(ed.start_ms);
                    }
                    ui.label(tr!("Fin:", "End:"));
                    let mut end_s = ed.end_ms as f64 / 1000.0;
                    if ui.add(egui::DragValue::new(&mut end_s).range((ed.start_ms + 300) as f64 / 1000.0..=(ed.duration_ms as f64 / 1000.0)).speed(0.1).suffix(" s")).changed() {
                        ed.end_ms = (end_s * 1000.0).round() as u64;
                        seek_to = Some(ed.end_ms.saturating_sub(50));
                    }
                    let kept = ed.end_ms.saturating_sub(ed.start_ms);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("{} {}", tr!("Duración:", "Selection:"), format_duration_ms(kept))).color(TEXT_MAIN));
                    });
                });

                if let Some(ms) = seek_to {
                    ed.playhead_ms = ms;
                    let can_send = ed.requested_at.is_none_or(|(prev, at)| prev != ms && at.elapsed() > Duration::from_millis(65));
                    if can_send && let Some(tx) = &self.worker_tx {
                        ed.seq += 1;
                        ed.requested_at = Some((ms, Instant::now()));
                        let _ = tx.send(WorkerReq::PreviewFrame { path: ed.path.clone(), at_ms: ms, seq: ed.seq });
                    }
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!ed.trimming && ed.end_ms > ed.start_ms, |ui| {
                        if ui
                            .add(Button::new(RichText::new(tr!("Guardar como copia", "Save as Copy")).color(Color32::WHITE)).fill(DISCORD_BLUE))
                            .clicked()
                            && let Some(tx) = &self.worker_tx
                        {
                            ed.trimming = true;
                            let dst = unique_trim_copy_path(&ed.path);
                            let _ = tx.send(WorkerReq::Trim { src: ed.path.clone(), dst, start_ms: ed.start_ms, end_ms: ed.end_ms, replace: false });
                        }
                        if ui
                            .add(Button::new(tr!("Reemplazar original", "Trim Original")).fill(BTN_DARK))
                            .clicked()
                            && let Some(tx) = &self.worker_tx
                        {
                            ed.trimming = true;
                            let _ = tx.send(WorkerReq::Trim { src: ed.path.clone(), dst: ed.path.clone(), start_ms: ed.start_ms, end_ms: ed.end_ms, replace: true });
                        }
                    });
                    if ed.trimming {
                        ui.label(RichText::new(tr!("Recortando MP4 sin pérdida…", "Losslessly trimming MP4…")).small().color(GOLD));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(Button::new(tr!("Cerrar", "Close"))).clicked() {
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
        favorites: &mut Vec<PathBuf>,
        action: &mut ClipsAction,
    ) {
        let Some(target) = self.confirm_delete.clone() else { return };
        let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("clip.mp4").to_owned();
        let mut close = false;
        let resp = egui::Modal::new(egui::Id::unique("clip_delete_confirm"))
            .frame(egui::Frame::new().fill(CARD_BG).stroke(Stroke::new(1.0, CARD_BORDER)).corner_radius(8).inner_margin(16))
            .show(ctx, |ui| {
                ui.set_width(360.0);
                ui.label(RichText::new(tr!("Eliminar clip", "Delete Clip")).size(15.0).strong().color(TEXT_MAIN));
                ui.add_space(6.0);
                ui.label(tr!("¿Seguro que quieres borrar '{}' del disco?", "Delete '{}' permanently from disk?", name));
                ui.add_space(12.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(tr!("Cancelar", "Cancel")).clicked() {
                        close = true;
                    }
                    if ui.add(Button::new(RichText::new(tr!("Eliminar", "Delete")).color(Color32::WHITE)).fill(DISCORD_RED)).clicked() {
                        let _ = fs::remove_file(&target);
                        self.thumbs.remove(&target);
                        if let Some(pos) = favorites.iter().position(|p| p == &target) {
                            favorites.remove(pos);
                            *action = ClipsAction::FavoritesChanged;
                        }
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

fn worker_loop(rx: Receiver<WorkerReq>, tx: Sender<WorkerRes>, ctx: egui::Context) {
    while let Ok(first) = rx.recv() {
        // Coalesce queued jobs: drain latest PreviewFrame requests so scrubbing never lags behind.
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
    // Simple local-day approximation using 24h rolling window for cross-platform simplicity without libc/time deps.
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
