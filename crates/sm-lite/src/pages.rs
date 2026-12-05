//! Overview and Processes. A child of `app`, so it shares the app's state.

use std::time::Duration;

use eframe::egui::{self, RichText, Sense, Ui};
use sm_host_core::i18n::Lang;

use super::{age, path_menu, App, Page};
use crate::kit::{self, Metric};
use crate::procs::Program;
use crate::theme::{self, icon, pal};
use crate::units::bytes;
use crate::worker::{Phase, RECENT_DAYS};

/// The heaviest three of `values` at or above `floor`: their ranks (0 the heaviest).
pub(super) fn heavy_ranks(values: &[f64], floor: f64) -> Vec<Option<usize>> {
    let mut idx: Vec<usize> = (0..values.len()).filter(|i| values[*i] >= floor).collect();
    idx.sort_by(|a, b| values[*b].total_cmp(&values[*a]));
    let mut out = vec![None; values.len()];
    for (rank, i) in idx.into_iter().take(3).enumerate() {
        out[i] = Some(rank);
    }
    out
}

/// A name by its rank among the heaviest: the first in red, the next two in amber.
fn heavy_text(name: &str, rank: Option<usize>) -> RichText {
    let p = pal();
    match rank {
        Some(0) => RichText::new(name).color(p.critical).strong(),
        Some(_) => RichText::new(name).color(p.warning).strong(),
        None => RichText::new(name).color(p.text),
    }
}

fn rate(b: f64, lang: Lang) -> String {
    format!("{}/{}", bytes(b as u64), lang.t("s", "с"))
}

/// The last part of a path.
fn leaf(path: &str) -> &str {
    path.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Right-click menu of a program: its folder, the file's properties, copy. Lite never stops
/// a process.
fn program_menu(resp: &egui::Response, p: &Program, lang: Lang) {
    resp.context_menu(|ui| {
        let has_exe = std::path::Path::new(&p.exe).is_absolute();
        if ui.add_enabled(has_exe, egui::Button::new(lang.t("Open the program folder", "Открыть папку программы"))).clicked() {
            crate::platform::reveal(&p.exe);
            ui.close();
        }
        if ui.add_enabled(has_exe, egui::Button::new(lang.t("File properties", "Свойства файла"))).clicked() {
            crate::platform::properties(&p.exe);
            ui.close();
        }
        ui.separator();
        if ui.add_enabled(has_exe, egui::Button::new(lang.t("Copy path", "Копировать путь"))).clicked() {
            ui.ctx().copy_text(p.exe.clone());
            ui.close();
        }
        if ui.button(lang.t("Copy name", "Копировать имя")).clicked() {
            ui.ctx().copy_text(p.name.clone());
            ui.close();
        }
        if ui.button(lang.t("Copy PIDs", "Копировать PID")).clicked() {
            ui.ctx().copy_text(p.pids.iter().map(u32::to_string).collect::<Vec<_>>().join(", "));
            ui.close();
        }
    });
}

impl App {
    pub(super) fn overview(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let p = pal();
        kit::page_header(ui, icon::OVERVIEW, lang.t("Overview", "Обзор"), lang.t("The drive, what takes the space, what runs", "Диск, что занимает место, что запущено"), |_| {});
        let s = self.state();
        let procs = self.procs.view();
        egui::ScrollArea::vertical().id_salt("overview").auto_shrink([false, false]).show(ui, |ui| {
            if matches!(s.phase, Phase::Ready) {
                let free = s.disk.map(|(_, f)| f);
                let low = free.is_some_and(|f| f < 15 << 30);
                let top = s.largest.iter().find(|(p, _)| !p.is_empty());
                let dupes = s.dupes.as_ref().map(|r| r.wasted());
                let cards = [
                    Metric {
                        glyph: icon::DISK,
                        accent: if low { p.critical } else { p.primary },
                        title: lang.t("Free space", "Свободно"),
                        value: free.map_or("—".into(), bytes),
                        value_color: if low { p.critical } else { p.text },
                        context: s.disk.map_or(String::new(), |(t, _)| format!("{} {}", lang.t("of", "из"), bytes(t))),
                        highlight: low,
                    },
                    Metric {
                        glyph: icon::STORAGE,
                        accent: p.primary,
                        title: lang.t("Indexed", "В индексе"),
                        value: bytes(s.total),
                        value_color: p.text,
                        context: format!("{} {} · {}", s.nodes, lang.t("objects", "объектов"), s.target_label),
                        highlight: false,
                    },
                    Metric {
                        glyph: icon::FOLDER,
                        accent: p.growth,
                        title: lang.t("Largest folder", "Самая большая папка"),
                        value: top.map_or("—".into(), |(_, b)| bytes(*b)),
                        value_color: p.text,
                        context: top.map_or(String::new(), |(path, _)| leaf(path).to_string()),
                        highlight: false,
                    },
                    Metric {
                        glyph: icon::DUPES,
                        accent: p.warning,
                        title: lang.t("Duplicates", "Дубликаты"),
                        value: dupes.map_or("—".into(), bytes),
                        value_color: p.text,
                        context: if dupes.is_some() { lang.t("in extra copies", "в лишних копиях").into() } else { lang.t("not searched yet", "ещё не искали").into() },
                        highlight: false,
                    },
                ];
                let mut go: Option<Page> = None;
                kit::grid_row(ui, 82.0, &[1.0; 4], 200.0, |i, ui| {
                    let c = &cards[i];
                    let m = Metric { glyph: c.glyph, accent: c.accent, title: c.title, value: c.value.clone(), value_color: c.value_color, context: c.context.clone(), highlight: c.highlight };
                    let r = kit::metric_card(ui, c.title, m).interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                    if r.clicked() {
                        go = Some(if i == 3 { Page::Dupes } else { Page::Storage });
                    }
                });
                if let Some(g) = go {
                    self.page = g;
                }
                ui.add_space(6.0);
                ui.columns(2, |cols| {
                    kit::surface_auto(&mut cols[0], |ui| {
                        kit::section_header(ui, icon::FOLDER, lang.t("Largest folders", "Крупнейшие папки"), |_| {});
                        let max = s.largest.first().map_or(1, |x| x.1).max(1);
                        for (path, size) in s.largest.iter().take(8) {
                            ui.horizontal(|ui| {
                                kit::hbar(ui, *size as f32 / max as f32, 50.0, 6.0, p.primary);
                                ui.label(RichText::new(bytes(*size)).font(theme::mono(12.0)).color(p.text));
                                let r = ui.add(egui::Label::new(RichText::new(path).size(12.5).color(p.text_secondary)).sense(Sense::click()).truncate());
                                path_menu(&r, path, lang);
                            });
                        }
                    });
                    kit::surface_auto(&mut cols[1], |ui| {
                        let title = match lang {
                            Lang::En => format!("Large files of the last {RECENT_DAYS} days"),
                            Lang::Ru => format!("Большие файлы за {RECENT_DAYS} дней"),
                        };
                        kit::section_header(ui, icon::FILE, &title, |_| {});
                        if s.recent.is_empty() {
                            ui.label(RichText::new(lang.t("No new file of 500 MB or more.", "Новых файлов от 500 МБ нет.")).size(12.5).color(p.text_muted));
                        }
                        let now = sm_core::Touched::from_unix_secs(sm_host_core::unix_now());
                        for (path, size, ago) in s.recent.iter().take(8) {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(bytes(*size)).font(theme::mono(12.0)).color(p.text));
                                ui.label(RichText::new(age(now, now.saturating_sub(*ago), lang)).size(11.5).color(p.text_muted));
                                let r = ui.add(egui::Label::new(RichText::new(path).size(12.5).color(p.text_secondary)).sense(Sense::click()).truncate());
                                path_menu(&r, path, lang);
                            });
                        }
                    });
                });
            } else {
                self.not_ready(ui);
            }
            ui.add_space(6.0);
            kit::surface_auto(ui, |ui| {
                kit::section_header(ui, icon::MONITOR, lang.t("Programs using the most memory", "Больше всего памяти у программ"), |_| {});
                let top: Vec<&Program> = procs.programs.iter().take(5).collect();
                let ranks = heavy_ranks(&top.iter().map(|x| x.commit as f64).collect::<Vec<_>>(), (1u64 << 30) as f64);
                for (x, rank) in top.into_iter().zip(ranks) {
                    ui.horizontal(|ui| {
                        let r = ui.add(egui::Label::new(heavy_text(&x.name, rank)).sense(Sense::click()));
                        program_menu(&r, x, lang);
                        ui.label(RichText::new(format!("{} · {} {:.0} %", bytes(x.commit), lang.t("CPU", "ЦП"), x.cpu)).font(theme::mono(12.0)).color(p.text_secondary));
                    });
                }
                if kit::link(ui, lang.t("All programs", "Все программы")).clicked() {
                    self.page = Page::Processes;
                }
            });
        });
        ui.ctx().request_repaint_after(Duration::from_secs(2));
    }

    pub(super) fn processes(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let p = pal();
        kit::page_header(ui, icon::MONITOR, lang.t("Processes", "Процессы"), lang.t("Memory, CPU and disk of running programs", "Память, процессор и диск запущенных программ"), |_| {});
        let v = self.procs.view();
        let l = &v.load;
        ui.horizontal(|ui| {
            let gauge = |ui: &mut Ui, title: &str, pct: f32, text: String| {
                ui.vertical(|ui| {
                    ui.set_width(220.0);
                    ui.label(RichText::new(title).size(12.5).color(p.text_secondary));
                    let c = if pct >= 90.0 { p.critical } else if pct >= 75.0 { p.warning } else { p.primary };
                    kit::progress_bar(ui, Some(pct / 100.0), 200.0, 8.0, c);
                    ui.label(RichText::new(text).font(theme::mono(12.0)).color(p.text));
                });
            };
            gauge(ui, lang.t("Committed memory", "Выделенная память"), l.commit_pct(), format!("{} / {}", bytes(l.commit), bytes(l.commit_limit)));
            gauge(ui, lang.t("RAM in use", "Занято ОЗУ"), l.phys_used_pct(), format!("{} / {}", bytes(l.phys_total.saturating_sub(l.phys_avail)), bytes(l.phys_total)));
            let cpu = l.cpu_pct.unwrap_or(0.0);
            gauge(ui, lang.t("CPU", "Процессор"), cpu, format!("{cpu:.0} %"));
        });
        ui.add_space(6.0);
        if v.denied > 0 {
            let note = match (crate::platform::is_elevated(), lang) {
                (true, Lang::En) => format!("{} of {} processes are protected by Windows (the system, the antivirus): nobody can read them, administrators included.", v.denied, v.total),
                (true, Lang::Ru) => format!("{} из {} процессов защищены Windows (система, антивирус): их не читает никто, даже администратор.", v.denied, v.total),
                (false, Lang::En) => format!("{} of {} processes cannot be read without administrator rights (other users, services).", v.denied, v.total),
                (false, Lang::Ru) => format!("{} из {} процессов недоступны без прав администратора (другие пользователи, службы).", v.denied, v.total),
            };
            ui.label(RichText::new(note).size(12.0).color(p.text_muted));
        }
        let sorts = [(0usize, lang.t("memory", "памяти").to_string()), (1, lang.t("CPU", "процессору").to_string()), (2, lang.t("disk", "диску").to_string())];
        ui.horizontal(|ui| {
            ui.label(RichText::new(lang.t("Programs (their processes summed), by", "Программы (их процессы вместе), по")).size(12.5).color(p.text_secondary));
            kit::segmented(ui, &mut self.procs_sort, &sorts);
        });
        let mut rows: Vec<Program> = v.programs.clone();
        let key = |x: &Program, s: usize| match s {
            1 => x.cpu as f64,
            2 => x.read_bps + x.write_bps,
            _ => x.commit as f64,
        };
        let sort = self.procs_sort;
        rows.sort_by(|a, b| key(b, sort).total_cmp(&key(a, sort)));
        rows.truncate(60);
        let floor = match sort {
            1 => 10.0,
            2 => (1u64 << 20) as f64,
            _ => (1u64 << 30) as f64,
        };
        let ranks = heavy_ranks(&rows.iter().map(|x| key(x, sort)).collect::<Vec<_>>(), floor);
        let cols = [
            kit::Col::new(lang.t("Program", "Программа"), 0.0),
            kit::Col::new(lang.t("Committed", "Выделено"), 110.0).right(),
            kit::Col::new(lang.t("In RAM", "В ОЗУ"), 100.0).right(),
            kit::Col::new(lang.t("CPU", "ЦП"), 70.0).right(),
            kit::Col::new(lang.t("Disk", "Диск"), 130.0).right(),
            kit::Col::new(lang.t("Processes", "Процессов"), 90.0).right(),
        ];
        kit::table_frame(ui, |ui| {
            kit::table_header(ui, &cols, None);
            egui::ScrollArea::vertical().id_salt("procs").auto_shrink([false, false]).show(ui, |ui| {
                for (x, rank) in rows.iter().zip(ranks) {
                    let (row, resp) = kit::table_row(ui, ("pr", &x.exe, &x.name), false);
                    let rs = kit::col_rects(row, &cols);
                    let color = match rank {
                        Some(0) => p.critical,
                        Some(_) => p.warning,
                        None => p.text,
                    };
                    kit::cell(ui, rs[0], &x.name, if rank.is_some() { theme::semibold(13.0) } else { theme::regular(13.0) }, color, false);
                    kit::cell(ui, rs[1], &bytes(x.commit), theme::mono(12.0), p.text, true);
                    kit::cell(ui, rs[2], &bytes(x.working_set), theme::mono(12.0), p.text_secondary, true);
                    kit::cell(ui, rs[3], &format!("{:.1} %", x.cpu), theme::mono(12.0), p.text_secondary, true);
                    kit::cell(ui, rs[4], &rate(x.read_bps + x.write_bps, lang), theme::mono(12.0), p.text_secondary, true);
                    kit::cell(ui, rs[5], &x.pids.len().to_string(), theme::mono(12.0), p.text_secondary, true);
                    let resp = resp.on_hover_text(if x.exe.is_empty() { x.name.clone() } else { x.exe.clone() });
                    program_menu(&resp, x, lang);
                }
            });
        });
        ui.ctx().request_repaint_after(Duration::from_secs(2));
    }
}

/// The MCP server next to this executable.
fn mcp_exe() -> std::path::PathBuf {
    let name = if cfg!(windows) { "spacemonitor-lite-mcp.exe" } else { "spacemonitor-lite-mcp" };
    std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(name))).unwrap_or_else(|| name.into())
}

/// Ready-to-paste setups: (title, text). The target is the scope chosen at the top.
pub(super) fn mcp_snippets(exe: &str, target: &str) -> Vec<(&'static str, String)> {
    let json_exe = exe.replace('\\', "\\\\");
    let json_target = target.replace('\\', "\\\\");
    vec![
        ("Claude Code", format!("claude mcp add spacemonitor-lite -- \"{exe}\" --target \"{target}\"")),
        ("Codex (~/.codex/config.toml)", format!("[mcp_servers.spacemonitor-lite]\ncommand = '{exe}'\nargs = [\"--target\", '{target}']")),
        (
            "JSON (Cursor, Windsurf, Cline, Claude Desktop…)",
            format!("{{\n  \"mcpServers\": {{\n    \"spacemonitor-lite\": {{\n      \"command\": \"{json_exe}\",\n      \"args\": [\"--target\", \"{json_target}\"]\n    }}\n  }}\n}}"),
        ),
    ]
}

impl App {
    pub(super) fn mcp(&mut self, ui: &mut Ui) {
        let lang = self.lang;
        let p = pal();
        kit::page_header(ui, icon::MCP, "MCP", lang.t("Let your AI agents ask where the space went", "Пусть ИИ-агенты сами спрашивают, куда ушло место"), |_| {});
        let exe = mcp_exe();
        let target = if self.scope.trim().is_empty() { lang.t("D:\\", "D:\\").to_string() } else { self.scope.trim().to_string() };
        egui::ScrollArea::vertical().id_salt("mcp").auto_shrink([false, false]).show(ui, |ui| {
            kit::surface_auto(ui, |ui| {
                ui.label(RichText::new(lang.t(
                    "spacemonitor-lite-mcp is a small server an agent (Claude Code, Codex, Cursor and others) starts by itself. It answers with paths and sizes only, never file contents, and changes nothing. It reads SpaceMonitor Lite's saved index when it is fresh, or builds its own.",
                    "spacemonitor-lite-mcp — небольшой сервер, который агент (Claude Code, Codex, Cursor и другие) запускает сам. Отвечает только путями и размерами, не содержимым файлов, и ничего не меняет. Берёт сохранённый индекс SpaceMonitor Lite, если он свежий, или строит свой.",
                )).color(p.text));
                ui.add_space(6.0);
                for (name, en, ru) in [
                    ("status", "the target, its index and its age, free space", "цель, индекс и его возраст, свободное место"),
                    ("largest_dirs", "the largest folders", "крупнейшие папки"),
                    ("folder_summary", "one folder: size, files, largest children", "одна папка: размер, файлы, крупнейшее внутри"),
                    ("search_files", "search by name, as on the Search page", "поиск по имени, как на странице «Поиск»"),
                    ("find_duplicates", "identical files, with a read budget", "одинаковые файлы, с лимитом чтения"),
                    ("top_processes", "programs by memory or CPU", "программы по памяти или процессору"),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(name).font(theme::mono(12.0)).color(p.primary));
                        ui.label(RichText::new(lang.t(en, ru)).size(12.5).color(p.text_secondary));
                    });
                }
                if !exe.exists() {
                    ui.add_space(4.0);
                    ui.label(RichText::new(lang.t("spacemonitor-lite-mcp was not found next to this program.", "spacemonitor-lite-mcp не найден рядом с программой.")).color(p.warning));
                }
                ui.add_space(4.0);
                ui.label(RichText::new(lang.t(
                    "A whole drive (D:) needs administrator rights, which agents rarely have: open the drive here once as administrator (the server then uses the saved index), or give the drive as a folder (D:\\).",
                    "Целый диск (D:) требует прав администратора, которых у агентов обычно нет: откройте диск здесь один раз от администратора (сервер возьмёт сохранённый индекс) или укажите диск как папку (D:\\).",
                )).size(12.0).color(p.text_muted));
            });
            ui.add_space(8.0);
            ui.label(RichText::new(lang.t("Add it to your agent (the target is the one chosen at the top):", "Добавьте в агента (цель — выбранная вверху):")).color(p.text_secondary));
            for (title, text) in mcp_snippets(&exe.display().to_string(), &target) {
                ui.add_space(6.0);
                kit::surface_auto(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(title).font(theme::semibold(13.0)).color(p.text));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if kit::icon_button(ui, icon::FILE, lang.t("Copy", "Копировать")).clicked() {
                                ui.ctx().copy_text(text.clone());
                            }
                        });
                    });
                    ui.label(RichText::new(&text).font(theme::mono(12.0)).color(p.text_secondary));
                });
            }
            ui.add_space(6.0);
            ui.label(RichText::new(lang.t("Nothing is written into your agents' settings: copy the line and add it yourself.", "В настройки агентов ничего не записывается: скопируйте строку и добавьте сами.")).size(12.0).color(p.text_muted));
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn snippets_quote_windows_paths() {
        let v = super::mcp_snippets(r"C:\Apps\SpaceMonitorLite\spacemonitor-lite-mcp.exe", r"D:\");
        assert!(v[0].1.contains(r#"-- "C:\Apps\SpaceMonitorLite\spacemonitor-lite-mcp.exe" --target "D:\""#), "{}", v[0].1);
        assert!(v[1].1.contains(r"command = 'C:\Apps\SpaceMonitorLite\spacemonitor-lite-mcp.exe'"), "{}", v[1].1);
        // JSON doubles every backslash.
        assert!(v[2].1.contains(r#""command": "C:\\Apps\\SpaceMonitorLite\\spacemonitor-lite-mcp.exe""#), "{}", v[2].1);
        assert!(v[2].1.contains(r#""args": ["--target", "D:\\"]"#), "{}", v[2].1);
    }

    #[test]
    fn the_three_heaviest_above_the_floor_are_ranked() {
        let r = super::heavy_ranks(&[5.0, 50.0, 0.5, 20.0, 30.0, 1.0], 1.0);
        assert_eq!(r, vec![None, Some(0), None, Some(2), Some(1), None]);
        assert_eq!(super::leaf(r"C:\a\b\"), "b");
    }
}
