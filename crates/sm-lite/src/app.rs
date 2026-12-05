//! The window: a scope picker at the top, four pages (Storage, Search, Duplicates, About) on the
//! left, a status line at the bottom. Read-only: paths can be opened, shown in the file
//! manager or copied; nothing is deleted or moved.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};
use sm_host_core::i18n::Lang;
use sm_host_core::Target;

use crate::kit::{self, Col};
use crate::theme::{self, icon, pal};
use crate::tree::{TreeItem, TreeRequest, TreeView};
use crate::units::bytes;
use crate::worker::{Cmd, Phase, State, Worker};
use crate::{platform, treemap, APP_NAME};

#[path = "pages.rs"]
mod pages;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Overview,
    Storage,
    Processes,
    Search,
    Dupes,
    Mcp,
    About,
}

pub struct Launch {
    pub target: Option<String>,
    pub tab: Option<String>,
    pub lang: Option<String>,
    pub query: Option<String>,
    pub shot: Option<(PathBuf, u64)>,
}

pub struct App {
    lang: Lang,
    light: bool,
    page: Page,
    /// The scope field (a drive like `D:` or a folder).
    scope: String,
    worker: Option<Worker>,
    error: Option<String>,
    // Storage
    tree_req: TreeRequest,
    // Search
    query: String,
    fuzzy: bool,
    search_gen: u64,
    searched: (String, bool),
    // Duplicates
    dupes_min_mb: u64,
    dupes_mode: sm_core::dupes::Mode,
    /// `--screenshot`: file, when to take it, whether it was asked for.
    shot: Option<(PathBuf, Instant, bool)>,
    /// Screenshot runs of Duplicates search once by themselves (no one can click).
    auto_dupes: bool,
    /// Running programs, sampled every 2 s.
    procs: crate::procs::Sampler,
    /// Processes sorted by 0 memory, 1 CPU, 2 disk.
    procs_sort: usize,
    /// The app's icon in the top bar.
    logo: egui::TextureHandle,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, l: Launch) -> Self {
        let get = |k: &str| cc.storage.and_then(|s| s.get_string(k));
        let lang = match l.lang.as_deref().map(str::to_string).or_else(|| get("lang")).as_deref() {
            Some("ru") => Lang::Ru,
            Some("en") => Lang::En,
            _ => Lang::system(),
        };
        crate::units::set_lang(lang);
        let light = get("light").is_some_and(|v| v == "1");
        theme::install(&cc.egui_ctx);
        theme::set_light(&cc.egui_ctx, light);
        let page = match l.tab.as_deref() {
            Some("search") => Page::Search,
            Some("dupes") => Page::Dupes,
            Some("about") => Page::About,
            Some("mcp") => Page::Mcp,
            Some("storage") => Page::Storage,
            Some("processes") => Page::Processes,
            _ => Page::Overview,
        };
        let mut app = App {
            lang,
            light,
            page,
            scope: l.target.clone().or_else(|| get("scope")).unwrap_or_default(),
            worker: None,
            error: None,
            tree_req: TreeRequest::default(),
            query: l.query.clone().unwrap_or_default(),
            fuzzy: false,
            search_gen: 0,
            searched: (String::new(), false),
            dupes_min_mb: 10,
            dupes_mode: sm_core::dupes::Mode::Hash,
            auto_dupes: l.shot.is_some() && page == Page::Dupes,
            procs: crate::procs::Sampler::start(),
            procs_sort: 0,
            logo: cc.egui_ctx.load_texture(
                "logo",
                egui::ColorImage::from_rgba_unmultiplied([64, 64], include_bytes!("../assets/app-64.rgba")),
                egui::TextureOptions::LINEAR,
            ),
            shot: l.shot.map(|(p, after)| (p, Instant::now() + Duration::from_secs(after), false)),
        };
        if l.target.is_some() || !app.scope.is_empty() {
            app.open(&cc.egui_ctx);
        }
        app
    }

    fn t<'a>(&self, en: &'a str, ru: &'a str) -> &'a str {
        self.lang.t(en, ru)
    }

    /// Starts indexing the scope in the field.
    fn open(&mut self, ctx: &egui::Context) {
        let scope = self.scope.trim().to_string();
        match Target::parse(&scope) {
            Ok(t) => {
                tracing::info!(target = %t.label(), "open");
                self.worker = None; // stops the previous one and saves its index
                self.worker = Some(Worker::start(t, ctx.clone()));
                self.error = None;
                self.tree_req = TreeRequest::default();
                self.searched = (String::new(), false);
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    fn state(&self) -> State {
        self.worker.as_ref().map(Worker::state).unwrap_or_default()
    }

    // ---- frame ----

    fn top_bar(&mut self, ui: &mut Ui) {
        let p = pal();
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.add(egui::Image::new(&self.logo).fit_to_exact_size(Vec2::splat(22.0)));
            ui.label(RichText::new(APP_NAME).font(theme::semibold(15.0)).color(p.text));
            ui.add_space(12.0);
            let drives = platform::drives();
            let label = if drives.iter().any(|d| d.eq_ignore_ascii_case(self.scope.trim())) { self.scope.trim().to_string() } else { self.t("Drive", "Диск").to_string() };
            let mut picked = None;
            egui::ComboBox::from_id_salt("drives").selected_text(label).width(90.0).show_ui(ui, |ui| {
                for d in &drives {
                    if ui.selectable_label(self.scope.eq_ignore_ascii_case(d), d).clicked() {
                        picked = Some(d.clone());
                    }
                }
            });
            if let Some(d) = picked {
                self.scope = d;
                self.open(ui.ctx());
            }
            ui.add_space(6.0);
            let hint = self.t("a drive (D:) or a folder", "диск (D:) или папка");
            let edit = ui.add(egui::TextEdit::singleline(&mut self.scope).hint_text(hint).desired_width(260.0));
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.open(ui.ctx());
            }
            if kit::icon_button(ui, icon::FOLDER_OPEN, self.t("Folder…", "Папка…")).clicked() {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.scope = dir.display().to_string();
                    self.open(ui.ctx());
                }
            }
            if kit::primary_button(ui, icon::PLAY, self.t("Open", "Открыть")).clicked() {
                self.open(ui.ctx());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ready = matches!(self.state().phase, Phase::Ready);
                if ui.add_enabled(ready, egui::Button::new(theme::icon_text(icon::REFRESH, 14.0, p.text_secondary))).on_hover_text(self.t("Refresh the snapshot", "Обновить снимок")).clicked() {
                    if let Some(w) = &self.worker {
                        w.send(Cmd::Refresh);
                    }
                }
            });
        });
    }

    fn nav(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        let items = [
            (Page::Overview, icon::OVERVIEW, self.t("Overview", "Обзор")),
            (Page::Storage, icon::STORAGE, self.t("Storage", "Хранилище")),
            (Page::Processes, icon::MONITOR, self.t("Processes", "Процессы")),
            (Page::Search, icon::SEARCH, self.t("Search", "Поиск")),
            (Page::Dupes, icon::DUPES, self.t("Duplicates", "Дубликаты")),
            (Page::Mcp, icon::MCP, "MCP"),
            (Page::About, icon::INFO, self.t("About", "О программе")),
        ];
        for (page, glyph, label) in items {
            if kit::nav_item(ui, glyph, label, None, self.page == page, false).clicked() {
                self.page = page;
            }
        }
    }

    fn status_line(&mut self, ui: &mut Ui) {
        let p = pal();
        let s = self.state();
        ui.horizontal(|ui| {
            let (color, text) = match &s.phase {
                Phase::Idle => (p.state_stopped, self.t("Choose a drive or a folder at the top", "Выберите диск или папку вверху").to_string()),
                Phase::Indexing { rebuild, .. } => {
                    let (done, total) = self.worker.as_ref().map_or((0, 0), Worker::progress);
                    let what = if *rebuild { self.t("Refreshing", "Обновление") } else { self.t("Indexing", "Индексация") };
                    let n = if total > 0 { format!("{what} {}: {} %", s.target_label, done * 100 / total.max(1)) } else { format!("{what} {}: {done}", s.target_label) };
                    (p.state_busy, n)
                }
                Phase::Ready => (
                    p.state_live,
                    format!(
                        "{} · {} {} · {} · {}",
                        s.target_label,
                        s.nodes,
                        self.t("objects", "объектов"),
                        bytes(s.total),
                        self.t("snapshot: refresh it with ⟳ at the top right", "снимок: обновляется кнопкой ⟳ справа вверху")
                    ),
                ),
                Phase::Failed(e) => (p.state_failed, e.clone()),
            };
            kit::dot(ui, color);
            ui.label(RichText::new(text).size(12.0).color(p.text_secondary));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let rights = if platform::is_elevated() { self.t("administrator", "администратор") } else { self.t("without administrator rights", "без прав администратора") };
                ui.label(RichText::new(rights).size(12.0).color(p.text_muted));
            });
        });
    }

    // ---- pages ----

    /// Nothing open yet, an error, or indexing: a message instead of the page.
    fn not_ready(&mut self, ui: &mut Ui) -> bool {
        let s = self.state();
        if let Some(e) = self.error.clone() {
            kit::empty_state(ui, icon::WARNING, self.t("Cannot open this", "Не удаётся открыть"), &e);
            return true;
        }
        match s.phase {
            Phase::Idle => {
                kit::empty_state(
                    ui,
                    icon::FOLDER_SEARCH,
                    self.t("Where did the space go?", "Куда ушло место?"),
                    self.t(
                        "Pick a drive at the top (with administrator rights a whole NTFS drive is read in seconds) or a folder. Nothing is changed on the disk.",
                        "Выберите диск вверху (с правами администратора весь диск NTFS читается за секунды) или папку. На диске ничего не меняется.",
                    ),
                );
                true
            }
            Phase::Indexing { since, .. } => {
                let (done, total) = self.worker.as_ref().map_or((0, 0), Worker::progress);
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(format!("{} {}", self.t("Indexing", "Индексация"), s.target_label)).font(theme::semibold(18.0)).color(pal().text));
                    ui.add_space(8.0);
                    let frac = (total > 0).then(|| done as f32 / total as f32);
                    kit::progress_bar(ui, frac, 360.0, 8.0, pal().primary);
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("{done} · {} s", since.elapsed().as_secs())).size(12.0).color(pal().text_muted));
                });
                ui.ctx().request_repaint_after(Duration::from_millis(200));
                true
            }
            Phase::Failed(e) => {
                kit::empty_state(ui, icon::WARNING, self.t("Indexing failed", "Индексация не удалась"), &e);
                let drive = s.whole_volume && !platform::is_elevated();
                if drive {
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(self.t("Reading a whole drive needs administrator rights.", "Для чтения всего диска нужны права администратора.")).color(pal().text_secondary));
                        ui.horizontal(|ui| {
                            ui.add_space((ui.available_width() - 420.0).max(0.0) / 2.0);
                            if kit::primary_button(ui, icon::SHIELD_CHECK, self.t("Restart as administrator", "Перезапустить от администратора")).clicked() {
                                let args = format!("--target {}", s.target_label);
                                match platform::relaunch_elevated(&args) {
                                    Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                                    Err(e) => self.error = Some(format!("{e:#}")),
                                }
                            }
                            let folder = format!("{}\\", s.target_label);
                            if kit::icon_button(ui, icon::FOLDER, &format!("{} {folder}", self.t("Scan as a folder", "Сканировать как папку"))).clicked() {
                                self.scope = folder;
                                self.open(ui.ctx());
                            }
                        });
                    });
                }
                true
            }
            Phase::Ready => false,
        }
    }

    fn storage(&mut self, ui: &mut Ui) {
        let s = self.state();
        kit::page_header(ui, icon::STORAGE, self.t("Storage", "Хранилище"), self.t("Where the space is: folders largest first", "Где место: папки от больших к меньшим"), |_| {});
        if self.not_ready(ui) {
            return;
        }
        self.capacity(ui, &s);
        let Some(v) = s.tree.clone() else {
            ui.spinner();
            return;
        };
        self.crumbs(ui, &v);
        let items: Vec<TreeItem> = v.levels.get(&v.current).map(|l| l.items.clone()).unwrap_or_default();
        let rest = v.levels.get(&v.current).map_or((0, 0), |l| l.rest);
        let map_h = (ui.available_height() * 0.42).clamp(140.0, 320.0);
        self.map(ui, &v, &items, rest, map_h);
        ui.add_space(8.0);
        self.table(ui, &v, &items, rest);
    }

    /// Size, used and free space of the drive.
    fn capacity(&self, ui: &mut Ui, s: &State) {
        let Some((total, free)) = s.disk else { return };
        let p = pal();
        let used = total.saturating_sub(free);
        kit::surface_auto(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::icon_text(icon::DISK, 16.0, p.text_secondary));
                let pct = used as f32 / total.max(1) as f32;
                ui.label(RichText::new(format!("{} {}", self.t("Drive size", "Размер диска"), bytes(total))).color(p.text));
                ui.label(RichText::new(format!("· {} {} ({:.0} %)", self.t("used", "занято"), bytes(used), pct * 100.0)).color(p.text_secondary));
                let low = free < 15 << 30;
                ui.label(RichText::new(format!("· {} {}", self.t("free", "свободно"), bytes(free))).color(if low { p.critical } else { p.text_secondary }));
                let w = ui.available_width() - 8.0;
                if w > 60.0 {
                    kit::progress_bar(ui, Some(pct), w, 8.0, if low { p.critical } else { p.primary });
                }
            });
        });
        ui.add_space(8.0);
    }

    fn crumbs(&mut self, ui: &mut Ui, v: &TreeView) {
        let p = pal();
        ui.horizontal_wrapped(|ui| {
            for (i, (id, name)) in v.crumbs.iter().enumerate() {
                if i > 0 {
                    ui.label(theme::icon_text(icon::CHEVRON_RIGHT, 12.0, p.text_muted));
                }
                let last = i + 1 == v.crumbs.len();
                let text = RichText::new(name).color(if last { p.text } else { p.primary });
                if ui.add(egui::Label::new(text).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !last {
                    self.enter(*id);
                }
            }
            ui.label(RichText::new(format!("  {}", bytes(v.current_size))).font(theme::mono(12.0)).color(p.text_muted));
        });
        ui.add_space(4.0);
    }

    fn enter(&mut self, id: sm_core::FileId) {
        self.tree_req.current = Some(id);
        self.tree_req.selected = None;
        self.tree_req.gen += 1;
        if let Some(w) = &self.worker {
            w.send(Cmd::Tree(self.tree_req.clone()));
        }
    }

    fn child_path(v: &TreeView, name: &str) -> String {
        if v.current_path.ends_with(v.sep) {
            format!("{}{name}", v.current_path)
        } else {
            format!("{}{}{name}", v.current_path, v.sep)
        }
    }

    fn map(&mut self, ui: &mut Ui, v: &TreeView, items: &[TreeItem], rest: (usize, u64), height: f32) {
        let p = pal();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
        ui.painter().rect_filled(rect, CornerRadius::same(theme::RADIUS), p.surface);
        let pairs: Vec<(usize, u64)> = items.iter().enumerate().map(|(i, it)| (i, it.size)).collect();
        let (shown, other) = treemap::top_with_other(&pairs, 40);
        let mut sizes: Vec<u64> = shown.iter().map(|(_, s)| *s).collect();
        let rest_size = other.map_or(0, |o| o.0) + rest.1;
        if rest_size > 0 {
            sizes.push(rest_size);
        }
        if sizes.iter().all(|s| *s == 0) {
            return;
        }
        let inner = rect.shrink(6.0);
        let rects: Vec<Rect> = treemap::squarify(&sizes, [inner.left(), inner.top(), inner.width(), inner.height()])
            .iter()
            .map(|r| Rect::from_min_size(Pos2::new(r[0], r[1]), Vec2::new(r[2], r[3])))
            .collect();
        let mut enter = None;
        for (k, r) in rects.iter().enumerate() {
            let share = |s: u64| format!("{:.0} %", s as f64 * 100.0 / v.current_size.max(1) as f64);
            if let Some((i, _)) = shown.get(k) {
                let it = &items[*i];
                let color = if it.is_dir { p.primary } else { p.text_muted };
                let resp = kit::tile(ui, ("map", it.id), *r, color, &it.name, &bytes(it.size), &share(it.size));
                let hint = if it.is_dir { self.t("\ndouble-click to open", "\nдвойной клик — открыть") } else { "" };
                let resp = resp.on_hover_text(format!("{}\n{}{hint}", it.name, bytes(it.size)));
                if it.is_dir && resp.double_clicked() {
                    enter = Some(it.id);
                }
                path_menu(&resp, &Self::child_path(v, &it.name), self.lang);
            } else {
                kit::tile(ui, "map_rest", *r, p.text_muted, self.t("Other", "Прочее"), &bytes(rest_size), &share(rest_size));
            }
        }
        if let Some(id) = enter {
            self.enter(id);
        }
    }

    fn table(&mut self, ui: &mut Ui, v: &TreeView, items: &[TreeItem], rest: (usize, u64)) {
        let p = pal();
        let now_min = sm_core::Touched::from_unix_secs(sm_host_core::unix_now());
        let cols = [
            Col::new(self.t("Name", "Имя"), 0.0),
            Col::new(self.t("Size", "Размер"), 150.0).right().num(),
            Col::new(self.t("Items", "Объектов"), 90.0).right().num(),
            Col::new(self.t("Changed", "Изменено"), 120.0).right().num(),
        ];
        let mut enter = None;
        kit::table_frame(ui, |ui| {
            kit::table_header(ui, &cols, None);
            egui::ScrollArea::vertical().id_salt("storage-table").auto_shrink([false, false]).show(ui, |ui| {
                for it in items {
                    let (row, resp) = kit::table_row(ui, ("st", it.id), false);
                    let rs = kit::col_rects(row, &cols);
                    let glyph = if it.is_dir { icon::FOLDER } else { icon::FILE };
                    let name_rect = rs[0];
                    ui.painter().text(
                        Pos2::new(name_rect.left() + 10.0, name_rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        glyph,
                        egui::FontId::new(13.0, egui::FontFamily::Name("icons".into())),
                        if it.is_dir { p.primary } else { p.text_muted },
                    );
                    let text_rect = Rect::from_min_max(Pos2::new(name_rect.left() + 22.0, name_rect.top()), name_rect.max);
                    kit::cell(ui, text_rect, &it.name, theme::regular(13.0), p.text, false);
                    let frac = it.size as f32 / v.current_size.max(1) as f32;
                    kit::size_cell(ui, rs[1], frac, &bytes(it.size), p.primary);
                    let count = it.items.map_or(String::new(), |n| n.to_string());
                    kit::cell(ui, rs[2], &count, theme::mono(12.0), p.text_secondary, true);
                    kit::cell(ui, rs[3], &age(now_min, it.touched, self.lang), theme::regular(12.0), p.text_secondary, true);
                    if it.is_dir && resp.double_clicked() {
                        enter = Some(it.id);
                    }
                    path_menu(&resp, &Self::child_path(v, &it.name), self.lang);
                }
                if rest.0 > 0 {
                    let (row, _) = kit::table_row(ui, "st-rest", false);
                    let rs = kit::col_rects(row, &cols);
                    let more = format!("{} {}", rest.0, self.t("smaller objects", "объектов поменьше"));
                    kit::cell(ui, rs[0], &more, theme::regular(12.5), p.text_muted, false);
                    kit::cell(ui, rs[1], &bytes(rest.1), theme::mono(12.0), p.text_muted, true);
                }
            });
        });
        if let Some(id) = enter {
            self.enter(id);
        }
    }

    fn search(&mut self, ui: &mut Ui) {
        let p = pal();
        kit::page_header(ui, icon::SEARCH, self.t("Search", "Поиск"), self.t("Instant search by name over the index", "Мгновенный поиск по имени в индексе"), |_| {});
        if self.not_ready(ui) {
            return;
        }
        ui.horizontal(|ui| {
            let hint = self.t("*.iso   ext:log size:>100mb   path:project   age:<7d   folder:", "*.iso   ext:log size:>100mb   path:project   age:<7d   folder:");
            let edit = ui.add(egui::TextEdit::singleline(&mut self.query).hint_text(hint).desired_width(ui.available_width() - 180.0));
            if self.shot.is_none() && self.query.is_empty() {
                edit.request_focus();
            }
            let label = self.lang.t("fuzzy", "нечёткий");
            ui.checkbox(&mut self.fuzzy, label);
        });
        let key = (self.query.trim().to_string(), self.fuzzy);
        if key != self.searched {
            self.searched = key.clone();
            self.search_gen += 1;
            if let Some(w) = &self.worker {
                if !key.0.is_empty() {
                    w.send(Cmd::Search { query: key.0, fuzzy: key.1, gen: self.search_gen });
                }
            }
        }
        ui.add_space(6.0);
        let s = self.state();
        if self.query.trim().is_empty() {
            kit::empty_state(
                ui,
                icon::SEARCH,
                self.t("Type a name or a pattern", "Введите имя или шаблон"),
                self.t(
                    "Words match anywhere in the name; * and ? are wildcards; ext:, size:, age:, path:, file:, folder:, regex: narrow it down; ! excludes, | means or.",
                    "Слова ищутся в любом месте имени; * и ? — шаблоны; ext:, size:, age:, path:, file:, folder:, regex: сужают; ! исключает, | — «или».",
                ),
            );
            return;
        }
        let Some(r) = s.search.filter(|r| r.gen == self.search_gen) else {
            ui.spinner();
            return;
        };
        if let Some(e) = &r.error {
            ui.label(RichText::new(e).color(p.critical));
            return;
        }
        ui.label(RichText::new(format!("{} {} · {} ms", r.total, self.t("found", "найдено"), r.ms)).size(12.0).color(p.text_muted));
        let cols = [
            Col::new(self.t("Name", "Имя"), 260.0),
            Col::new(self.t("Folder", "Папка"), 0.0),
            Col::new(self.t("Size", "Размер"), 150.0).right().num(),
            Col::new(self.t("Changed", "Изменено"), 110.0).right().num(),
        ];
        let max = r.rows.iter().map(|x| x.size).max().unwrap_or(1).max(1);
        kit::table_frame(ui, |ui| {
            kit::table_header(ui, &cols, None);
            egui::ScrollArea::vertical().id_salt("search-table").auto_shrink([false, false]).show_rows(ui, 30.0, r.rows.len(), |ui, range| {
                for x in &r.rows[range] {
                    let (row, resp) = kit::table_row(ui, (&x.folder, &x.name), false);
                    let rs = kit::col_rects(row, &cols);
                    kit::cell(ui, rs[0], &x.name, theme::regular(13.0), if x.is_dir { p.primary } else { p.text }, false);
                    kit::cell(ui, rs[1], &x.folder, theme::regular(12.0), p.text_secondary, false);
                    kit::size_cell(ui, rs[2], x.size as f32 / max as f32, &bytes(x.size), p.primary);
                    kit::cell(ui, rs[3], &age(r.now_min, x.touched, self.lang), theme::regular(12.0), p.text_secondary, true);
                    let sep = if x.folder.ends_with(['\\', '/']) { "" } else { std::path::MAIN_SEPARATOR_STR };
                    path_menu(&resp, &format!("{}{sep}{}", x.folder, x.name), self.lang);
                }
            });
        });
    }

    fn dupes(&mut self, ui: &mut Ui) {
        let p = pal();
        kit::page_header(
            ui,
            icon::DUPES,
            self.t("Duplicates", "Дубликаты"),
            self.t("Identical files: same size, then the same content", "Одинаковые файлы: тот же размер, затем то же содержимое"),
            |_| {},
        );
        if self.not_ready(ui) {
            return;
        }
        let s = self.state();
        kit::toolbar(ui, |ui| {
            let mb: Vec<(u64, String)> = [1u64, 10, 100, 1000].iter().map(|m| (*m, format!("{} {}", self.t("from", "от"), if *m >= 1000 { format!("{} {}", m / 1000, self.t("GB", "ГБ")) } else { format!("{m} {}", self.t("MB", "МБ")) }))).collect();
            kit::group(ui, self.t("Size", "Размер"), |ui| {
                kit::segmented(ui, &mut self.dupes_min_mb, &mb);
            });
            let modes = [
                (sm_core::dupes::Mode::Hash, self.t("by content", "по содержимому").to_string()),
                (sm_core::dupes::Mode::ByName, self.t("name and size", "имя и размер").to_string()),
            ];
            kit::group(ui, self.t("Compare", "Сравнение"), |ui| {
                kit::segmented(ui, &mut self.dupes_mode, &modes);
            });
            if s.dupes_running {
                if kit::icon_button(ui, icon::STOP, self.t("Stop", "Остановить")).clicked() {
                    if let Some(w) = &self.worker {
                        w.dupes_control().cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            } else if kit::primary_button(ui, icon::PLAY, self.t("Find", "Найти")).clicked() || std::mem::take(&mut self.auto_dupes) {
                if let Some(w) = &self.worker {
                    let opts = sm_host_core::dupes::Options { mode: self.dupes_mode, min_size: self.dupes_min_mb << 20, budget: None };
                    w.send(Cmd::Dupes { opts });
                }
            }
        });
        if s.dupes_running {
            let f = self.worker.as_ref().map_or(0.0, |w| w.dupes_control().progress.fraction());
            kit::progress_bar(ui, Some(f), ui.available_width(), 6.0, p.primary);
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        let Some(r) = s.dupes else {
            kit::empty_state(
                ui,
                icon::DUPES,
                self.t("Find identical files", "Найти одинаковые файлы"),
                self.t(
                    "Files of the same size are compared by their first and last 64 KB, then in full. Cloud placeholders are never read; hard links are not duplicates. Nothing is deleted.",
                    "Файлы одного размера сравниваются по первым и последним 64 КБ, затем целиком. Облачные заглушки не читаются; жёсткие ссылки — не дубликаты. Ничего не удаляется.",
                ),
            );
            return;
        };
        let note = if r.complete() { "" } else { self.t(" (stopped early: not every group was checked)", " (остановлено: проверены не все группы)") };
        kit::summary(
            ui,
            &format!("{} {}", bytes(r.wasted()), self.t("in extra copies", "в лишних копиях")),
            &format!("{} {} · {:.1} s{note}", r.groups.len(), self.t("groups", "групп"), r.elapsed.as_secs_f32()),
        );
        ui.add_space(6.0);
        egui::ScrollArea::vertical().id_salt("dupes-list").auto_shrink([false, false]).show(ui, |ui| {
            for (gi, g) in r.groups.iter().take(300).enumerate() {
                kit::surface_auto(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{} × {}", g.paths.len(), bytes(g.size))).font(theme::semibold(13.0)).color(p.text));
                        ui.label(RichText::new(format!("{} {}", self.t("extra", "лишнее"), bytes(g.wasted))).size(12.0).color(p.warning));
                    });
                    for (pi, path) in g.paths.iter().enumerate() {
                        let resp = ui.add(egui::Label::new(RichText::new(path).font(theme::mono(12.0)).color(p.text_secondary)).sense(Sense::click()).truncate());
                        let resp = resp.on_hover_text(self.t("right-click: open, show, copy", "правый клик: открыть, показать, копировать"));
                        let _ = (gi, pi);
                        path_menu(&resp, path, self.lang);
                    }
                });
                ui.add_space(6.0);
            }
        });
    }

    fn about(&mut self, ui: &mut Ui) {
        let p = pal();
        kit::page_header(ui, icon::INFO, self.t("About", "О программе"), &format!("{APP_NAME} {}", env!("CARGO_PKG_VERSION")), |_| {});
        kit::surface_auto(ui, |ui| {
            ui.label(RichText::new(self.t(
                "Shows where the space on a drive or in a folder is, finds files by name instantly and finds duplicates. A whole NTFS drive is read from its file table (MFT) with administrator rights; any folder is walked without them. Read-only: nothing on the disk is changed.",
                "Показывает, где место на диске или в папке, мгновенно ищет файлы по имени и находит дубликаты. Весь диск NTFS читается из таблицы файлов (MFT) с правами администратора; любая папка обходится без них. Только чтение: на диске ничего не меняется.",
            )).color(p.text));
            ui.add_space(8.0);
            kit::kv(ui, self.t("Language", "Язык"), "");
            let mut l = self.lang;
            if kit::segmented(ui, &mut l, &[(Lang::Ru, "Русский".into()), (Lang::En, "English".into())]) {
                self.lang = l;
                crate::units::set_lang(l);
            }
            ui.add_space(6.0);
            let mut light = self.light;
            if kit::segmented(ui, &mut light, &[(false, self.t("Dark", "Тёмная").into()), (true, self.t("Light", "Светлая").into())]) {
                self.light = light;
                theme::set_light(ui.ctx(), light);
            }
        });
        ui.add_space(8.0);
        kit::surface_auto(ui, |ui| {
            ui.label(RichText::new(self.t("Licenses", "Лицензии")).font(theme::semibold(13.0)).color(p.text));
            ui.label(RichText::new(self.t(
                "This program: MIT or Apache-2.0, at your choice. Fonts: Inter and JetBrains Mono (SIL Open Font License 1.1). Icons: Lucide (ISC). Texts of the licenses are in the source repository.",
                "Программа: MIT или Apache-2.0 на выбор. Шрифты: Inter и JetBrains Mono (SIL Open Font License 1.1). Иконки: Lucide (ISC). Тексты лицензий лежат в репозитории.",
            )).color(p.text_secondary));
            ui.add_space(6.0);
            ui.label(RichText::new(self.t(
                "Built on the engine of SpaceMonitor, which also follows changes live, explains what builds and AI agents leave behind and cleans up safely:",
                "Сделано на движке SpaceMonitor. Полная версия следит за изменениями вживую, объясняет, что оставляют сборки и ИИ-агенты, и безопасно убирает:",
            )).color(p.text_secondary));
            ui.hyperlink("https://spacemonitor.duohuman.ai");
        });
    }

    /// `--screenshot`: captures the rendered frame to a BMP and exits.
    fn screenshot(&mut self, ctx: &egui::Context) {
        let Some((path, at, asked)) = &mut self.shot else { return };
        if !*asked {
            if Instant::now() >= *at {
                *asked = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            ctx.request_repaint_after(Duration::from_millis(250));
            return;
        }
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        match image {
            Some(img) => {
                let r = write_bmp(path, img.size, &img.pixels);
                tracing::info!(path = %path.display(), ok = r.is_ok(), "screenshot");
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            None => ctx.request_repaint_after(Duration::from_millis(100)),
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let p = pal();
        egui::Panel::left("nav")
            .resizable(false)
            .exact_size(theme::NAV_WIDTH)
            .frame(egui::Frame::new().fill(p.sidebar).inner_margin(egui::Margin::symmetric(8, 10)).stroke(Stroke::new(1.0, p.border)))
            .show(ui, |ui| self.nav(ui));
        egui::Panel::top("top").frame(egui::Frame::new().fill(p.background).inner_margin(egui::Margin::symmetric(14, 8))).show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("status")
            .frame(egui::Frame::new().fill(p.sidebar).inner_margin(egui::Margin::symmetric(14, 4)).stroke(Stroke::new(1.0, p.border)))
            .show(ui, |ui| self.status_line(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(p.background).inner_margin(egui::Margin { left: theme::PAGE_MARGIN, right: theme::PAGE_MARGIN, top: 6, bottom: 12 })).show(ui, |ui| match self.page {
            Page::Overview => self.overview(ui),
            Page::Storage => self.storage(ui),
            Page::Processes => self.processes(ui),
            Page::Search => self.search(ui),
            Page::Dupes => self.dupes(ui),
            Page::Mcp => self.mcp(ui),
            Page::About => self.about(ui),
        });
        if self.worker.as_ref().is_some_and(|w| matches!(w.state().phase, Phase::Indexing { .. })) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.screenshot(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.shot.is_some() {
            return;
        }
        storage.set_string("lang", if self.lang == Lang::Ru { "ru" } else { "en" }.into());
        storage.set_string("light", if self.light { "1" } else { "0" }.into());
        storage.set_string("scope", self.scope.clone());
    }
}

/// «3 min», «5 h», «12 d», «2 y» since `touched` (minutes since the epoch); empty when unknown.
fn age(now_min: u32, touched: u32, lang: Lang) -> String {
    if touched == 0 {
        return String::new();
    }
    let m = now_min.saturating_sub(touched);
    let (n, en, ru) = match m {
        0..=59 => (m, "min", "мин"),
        60..=1439 => (m / 60, "h", "ч"),
        1440..=525_599 => (m / 1440, "d", "дн."),
        _ => (m / 525_600, "y", "г."),
    };
    format!("{n} {}", lang.t(en, ru))
}

/// Right-click menu on a path: open, show in the file manager, copy.
fn path_menu(resp: &egui::Response, path: &str, lang: Lang) {
    resp.context_menu(|ui| {
        if ui.button(lang.t("Open", "Открыть")).clicked() {
            platform::open(path);
            ui.close();
        }
        if ui.button(lang.t("Show in the file manager", "Показать в проводнике")).clicked() {
            platform::reveal(path);
            ui.close();
        }
        if ui.button(lang.t("Copy path", "Копировать путь")).clicked() {
            ui.ctx().copy_text(path.to_string());
            ui.close();
        }
    });
}

/// Writes a 24-bit BMP (no extra dependency for a debugging aid).
fn write_bmp(path: &std::path::Path, size: [usize; 2], px: &[Color32]) -> std::io::Result<()> {
    let [w, h] = size;
    let row = (w * 3).div_ceil(4) * 4;
    let data = row * h;
    let mut b = Vec::with_capacity(54 + data);
    b.extend_from_slice(b"BM");
    b.extend_from_slice(&((54 + data) as u32).to_le_bytes());
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&54u32.to_le_bytes());
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&(w as i32).to_le_bytes());
    b.extend_from_slice(&(h as i32).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&(data as u32).to_le_bytes());
    b.extend_from_slice(&[0; 16]);
    for y in (0..h).rev() {
        let start = b.len();
        for c in &px[y * w..(y + 1) * w] {
            b.extend_from_slice(&[c.b(), c.g(), c.r()]);
        }
        b.resize(start + row, 0);
    }
    std::fs::write(path, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_read_as_people_say_them() {
        assert_eq!(age(100, 0, Lang::En), "");
        assert_eq!(age(100, 95, Lang::En), "5 min");
        assert_eq!(age(10_000, 10_000 - 180, Lang::Ru), "3 ч");
        assert_eq!(age(1_000_000, 1_000_000 - 3 * 1440, Lang::En), "3 d");
    }
}
