mod scan;
mod tools;

use eframe::egui::{self, Align2, Color32, RichText, Sense, Vec2};
use scan::{Group, Scan};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Freedom")
            .with_inner_size([1180.0, 780.0])
            .with_min_inner_size([860.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native("Freedom", options, Box::new(|_| Ok(Box::new(App::new()))))
}

/// Decimal units, like Finder.
fn human(b: u64) -> String {
    let g = b as f64 / 1e9;
    if g >= 1.0 { format!("{g:.1} GB") } else { format!("{:.0} MB", b as f64 / 1e6) }
}

/// `~/…` paths in flat lists, bare names when browsing inside a folder.
fn display_name(p: &Path, home: &Path, full: bool) -> String {
    if !full {
        return p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
    }
    match p.strip_prefix(home) {
        Ok(rel) if rel.as_os_str().is_empty() => "~ (tu carpeta)".into(),
        Ok(rel) => format!("~/{}", rel.display()),
        Err(_) => p.display().to_string(),
    }
}

fn color(g: Group) -> Color32 {
    let [r, gg, b] = g.rgb();
    Color32::from_rgb(r, gg, b)
}

enum Job {
    Scanned(Scan),
    Removed { done: Vec<PathBuf>, to_trash: bool, errors: Vec<String> },
    Pruned { tool: usize, log: String },
    ToolSizes(Vec<(usize, Option<u64>)>),
}

#[derive(Clone, Copy, PartialEq)]
enum Confirm {
    Trash,
    Delete,
    EmptyTrash,
    Prune(usize),
}

struct Row {
    path: PathBuf,
    size: u64,
    group: Group,
    deletable: bool,
    is_dir: bool,
}

struct App {
    home: PathBuf,
    path_env: String,
    include_system: bool,
    scan: Option<Scan>,
    progress: Arc<AtomicU64>,
    scanning: bool,
    jobs: Vec<JoinHandle<Job>>,
    cwd: Option<PathBuf>,
    filter: Option<Group>,
    rows: Vec<Row>,
    rows_dirty: bool,
    selected: HashSet<PathBuf>,
    /// (index into TOOLS, cache size) for installed tools only.
    tools: Vec<(usize, Option<u64>)>,
    pruning: HashSet<usize>,
    log: String,
    confirm: Option<Confirm>,
    understood: bool,
}

impl App {
    fn new() -> Self {
        let home = scan::home();
        let path_env = tools::search_path(&home);
        let tools = tools::TOOLS
            .iter()
            .enumerate()
            .filter(|(_, t)| t.installed(&home, &path_env))
            .map(|(i, _)| (i, None))
            .collect();
        let mut app = App {
            home,
            path_env,
            include_system: false,
            scan: None,
            progress: Arc::default(),
            scanning: false,
            jobs: Vec::new(),
            cwd: None,
            filter: None,
            rows: Vec::new(),
            rows_dirty: true,
            selected: HashSet::new(),
            tools,
            pruning: HashSet::new(),
            log: String::new(),
            confirm: None,
            understood: false,
        };
        app.start_scan();
        app.measure_tools();
        app
    }

    fn start_scan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.progress.store(0, Ordering::Relaxed);
        let (sys, progress) = (self.include_system, self.progress.clone());
        self.jobs.push(thread::spawn(move || Job::Scanned(scan::scan(sys, &progress))));
    }

    fn measure_tools(&mut self) {
        let home = self.home.clone();
        let ids: Vec<usize> = self.tools.iter().map(|t| t.0).collect();
        self.jobs.push(thread::spawn(move || {
            Job::ToolSizes(
                ids.into_iter()
                    .map(|i| {
                        let dirs = tools::TOOLS[i].cache_dirs(&home);
                        (i, (!tools::TOOLS[i].caches.is_empty()).then(|| dirs.iter().map(|d| scan::tree_size(d)).sum()))
                    })
                    .collect(),
            )
        }));
    }

    fn remove(&mut self, paths: Vec<PathBuf>, to_trash: bool) {
        let home = self.home.clone();
        self.jobs.push(thread::spawn(move || {
            let (mut done, mut errors) = (Vec::new(), Vec::new());
            for p in paths {
                match scan::remove(&p, &home, to_trash) {
                    Ok(()) => done.push(p),
                    Err(e) => errors.push(e),
                }
            }
            Job::Removed { done, to_trash, errors }
        }));
    }

    fn poll_jobs(&mut self) {
        let (done, running): (Vec<_>, Vec<_>) = std::mem::take(&mut self.jobs).into_iter().partition(|h| h.is_finished());
        self.jobs = running;
        for h in done {
            let Ok(job) = h.join() else {
                self.log += "Una tarea falló inesperadamente\n";
                continue;
            };
            match job {
                Job::Scanned(s) => {
                    self.scanning = false;
                    if s.errors > 0 {
                        self.log += &format!(
                            "{} elementos sin permiso de lectura. Da Acceso total al disco a Freedom en Ajustes > Privacidad y seguridad.\n",
                            s.errors
                        );
                    }
                    self.scan = Some(s);
                    self.cwd = None;
                    self.selected.clear();
                    self.rows_dirty = true;
                }
                Job::Removed { done, to_trash, errors } => {
                    let trash_dir = self.home.join(".Trash");
                    if let Some(s) = &mut self.scan {
                        for p in &done {
                            let size = s.size(p);
                            s.forget(p, &self.home);
                            if to_trash {
                                // Moved, not freed: the bytes now live in the Trash.
                                s.groups[Group::Trash.idx()] += size;
                                s.disk_free = s.disk_free.saturating_sub(size);
                                *s.dirs.entry(trash_dir.clone()).or_default() += size;
                            }
                        }
                        s.recompute_system();
                    }
                    let verb = if to_trash { "movidos a la Papelera" } else { "borrados definitivamente" };
                    self.log += &format!("{} elementos {verb}\n", done.len());
                    for e in errors {
                        self.log += &format!("{e}\n");
                    }
                    self.selected.clear();
                    self.rows_dirty = true;
                }
                Job::Pruned { tool, log } => {
                    self.pruning.remove(&tool);
                    self.log += &format!("── {} ──\n{log}", tools::TOOLS[tool].name);
                    self.log += "Pulsa «Escanear» para actualizar el gráfico.\n";
                    self.measure_tools();
                }
                Job::ToolSizes(v) => self.tools = v,
            }
        }
    }

    fn rebuild_rows(&mut self) {
        self.rows_dirty = false;
        let Some(s) = &self.scan else { return self.rows.clear() };
        let items = match (self.filter, &self.cwd) {
            (Some(g), _) => s.group_items(g, &self.home, 300),
            (None, Some(d)) => s.children(d),
            (None, None) => s.roots.iter().map(|r| (r.clone(), s.size(r))).collect(),
        };
        self.rows = items
            .into_iter()
            .map(|(path, size)| Row {
                group: scan::classify(&path, &self.home),
                deletable: scan::can_delete(&path, &self.home),
                is_dir: path.is_dir(),
                path,
                size,
            })
            .collect();
    }

    fn selected_size(&self) -> u64 {
        self.scan.as_ref().map_or(0, |s| self.selected.iter().map(|p| s.size(p)).sum())
    }

    fn trash_size(&self) -> u64 {
        self.scan.as_ref().map_or(0, |s| s.groups[Group::Trash.idx()])
    }

    fn display_name(&self, p: &Path) -> String {
        display_name(p, &self.home, self.filter.is_some() || self.cwd.is_none())
    }

    // ── UI pieces ─────────────────────────────────────────────

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Freedom").strong());
            if let Some(s) = &self.scan {
                ui.label(format!("{} libres de {}", human(s.disk_free), human(s.disk_total)));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.scanning {
                    ui.spinner();
                    ui.label(format!("Escaneando… {}", human(self.progress.load(Ordering::Relaxed))));
                } else if ui.button("Escanear").clicked() {
                    self.start_scan();
                }
                let r = ui
                    .checkbox(&mut self.include_system, "Mostrar carpetas de sistema")
                    .on_hover_text("Incluye /System, /Library, etc. en el escaneo. Siguen protegidas: solo lectura.");
                if r.changed() {
                    self.start_scan();
                }
            });
        });
    }

    /// GitHub-contributions-style grid: 7 rows, filled column by column, one colour per group.
    fn grid(&mut self, ui: &mut egui::Ui) {
        let Some(s) = &self.scan else {
            ui.label("Escaneando el disco…");
            return;
        };
        let total: u64 = s.groups.iter().sum();
        if total == 0 {
            return;
        }
        let (rows, cell, gap) = (7usize, 13.0f32, 3.0f32);
        let cols = (((ui.available_width() + gap) / (cell + gap)).floor() as usize).max(10);
        let n = rows * cols;
        let per = total as f64 / n as f64;
        let mut clicked = None;

        // Cumulative rounding so the cells always add up to n.
        let mut cells = Vec::with_capacity(n);
        let mut acc = 0.0;
        for g in Group::ALL {
            acc += s.groups[g.idx()] as f64 / per;
            let upto = (acc.round() as usize).min(n);
            cells.resize(upto.max(cells.len()), g);
        }
        cells.resize(n, Group::Free);

        let size = Vec2::new(cols as f32 * (cell + gap) - gap, rows as f32 * (cell + gap) - gap);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let painter = ui.painter_at(rect);
        let hovered = resp.hover_pos().and_then(|pos| {
            let rel = pos - rect.min;
            let (c, r) = ((rel.x / (cell + gap)) as usize, (rel.y / (cell + gap)) as usize);
            (c < cols && r < rows).then(|| cells[c * rows + r])
        });
        for (i, g) in cells.iter().enumerate() {
            let min = rect.min + Vec2::new((i / rows) as f32 * (cell + gap), (i % rows) as f32 * (cell + gap));
            let mut c = color(*g);
            let dim = self.filter.is_some_and(|f| f != *g) || hovered.is_some_and(|h| h != *g);
            if dim {
                c = c.gamma_multiply(0.35);
            }
            painter.rect_filled(egui::Rect::from_min_size(min, Vec2::splat(cell)), 2.5, c);
        }
        if let Some(g) = hovered {
            let bytes = s.groups[g.idx()];
            let pct = bytes as f64 / total as f64 * 100.0;
            let resp = resp.on_hover_text(format!("{}: {} ({pct:.0}%)", g.label(), human(bytes)));
            if resp.clicked() {
                clicked = Some(g);
            }
        }

        ui.add_space(6.0);
        let groups = s.groups;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("Cada cuadro ≈ {}", human(per as u64))).weak());
            for g in Group::ALL {
                if groups[g.idx()] == 0 {
                    continue;
                }
                let (r, _) = ui.allocate_exact_size(Vec2::splat(11.0), Sense::hover());
                ui.painter().rect_filled(r, 2.0, color(g));
                let text = format!("{} {}", g.label(), human(groups[g.idx()]));
                if ui.selectable_label(self.filter == Some(g), text).clicked() {
                    clicked = Some(g);
                }
            }
        });
        if let Some(g) = clicked {
            self.toggle_filter(g);
        }
    }

    fn toggle_filter(&mut self, g: Group) {
        if matches!(g, Group::Free) || (g == Group::System && !self.include_system) {
            return; // nothing scanned to list
        }
        self.filter = if self.filter == Some(g) { None } else { Some(g) };
        self.rows_dirty = true;
    }

    fn list(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(g) = self.filter {
                ui.label(RichText::new(format!("Lo más grande en «{}»", g.label())).strong());
                if ui.button("Quitar filtro").clicked() {
                    self.filter = None;
                    self.rows_dirty = true;
                }
            } else {
                let up = ui.add_enabled(self.cwd.is_some(), egui::Button::new("Subir"));
                if up.clicked() {
                    let roots = self.scan.as_ref().map(|s| s.roots.clone()).unwrap_or_default();
                    self.cwd = self.cwd.take().and_then(|c| {
                        if roots.contains(&c) { None } else { c.parent().map(Path::to_path_buf) }
                    });
                    self.rows_dirty = true;
                }
                let here = self.cwd.as_ref().map_or("Inicio".into(), |c| c.display().to_string());
                ui.label(RichText::new(here).strong());
            }
        });
        ui.separator();

        if self.rows_dirty {
            self.rebuild_rows();
        }
        let max = self.rows.first().map_or(1, |r| r.size.max(1));
        let mut open: Option<PathBuf> = None;
        let (home, full) = (self.home.clone(), self.filter.is_some() || self.cwd.is_none());
        let row_h = 24.0;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, row_h, self.rows.len(), |ui, range| {
            for i in range {
                let row = &self.rows[i];
                ui.horizontal(|ui| {
                    ui.set_height(row_h);
                    let mut checked = self.selected.contains(&row.path);
                    let cb = ui.add_enabled(row.deletable, egui::Checkbox::without_text(&mut checked));
                    if cb.changed() {
                        if checked {
                            self.selected.insert(row.path.clone());
                        } else {
                            self.selected.remove(&row.path);
                        }
                    }
                    if !row.deletable {
                        ui.label("🔒").on_hover_text("Protegido: borrarlo puede romper macOS o perder datos de iCloud/cuentas");
                    }
                    let (sw, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                    ui.painter().rect_filled(sw, 2.0, color(row.group));

                    // Size bar, then the size, right-aligned.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Finder").on_hover_text("Mostrar en Finder").clicked() {
                            let _ = std::process::Command::new("open").arg("-R").arg(&row.path).spawn();
                        }
                        ui.add_sized([72.0, row_h], egui::Label::new(human(row.size)));
                        let (bar, _) = ui.allocate_exact_size(Vec2::new(140.0, 8.0), Sense::hover());
                        ui.painter().rect_filled(bar, 3.0, ui.visuals().faint_bg_color);
                        let mut fill = bar;
                        fill.set_width(bar.width() * (row.size as f32 / max as f32));
                        ui.painter().rect_filled(fill, 3.0, color(row.group));

                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let name = display_name(&row.path, &home, full);
                            let label = if row.is_dir { format!("📁 {name}") } else { name };
                            let r = ui.add(egui::Label::new(label).truncate().sense(Sense::click()));
                            if row.is_dir && r.on_hover_text("Doble clic para entrar").double_clicked() {
                                open = Some(row.path.clone());
                            }
                        });
                    });
                });
            }
        });
        if let Some(p) = open {
            self.filter = None;
            self.cwd = Some(p);
            self.rows_dirty = true;
        }
    }

    fn tools_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Lenguajes y herramientas");
        ui.label(RichText::new("Detectados en este Mac. «Prune» limpia cachés que se vuelven a descargar solas.").weak());
        ui.separator();
        if self.tools.is_empty() {
            ui.label("No se encontró ninguno.");
        }
        let mut ask = None;
        egui::Grid::new("tools").num_columns(3).striped(true).show(ui, |ui| {
            for &(i, size) in &self.tools {
                let t = &tools::TOOLS[i];
                ui.label(t.name);
                ui.label(size.map_or("—".into(), human));
                if self.pruning.contains(&i) {
                    ui.spinner();
                } else if ui.button("Prune").on_hover_text(t.describe()).clicked() {
                    ask = Some(i);
                }
                ui.end_row();
            }
        });
        if let Some(i) = ask {
            self.ask(Confirm::Prune(i));
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Registro").strong());
            if ui.small_button("Limpiar").clicked() {
                self.log.clear();
            }
        });
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink(false).show(ui, |ui| {
            ui.label(RichText::new(&self.log).monospace().small());
        });
    }

    fn actions(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let n = self.selected.len();
            ui.label(format!("{n} seleccionados · {}", human(self.selected_size())));
            let busy = !self.jobs.is_empty() && self.scanning;
            if ui.add_enabled(n > 0 && !busy, egui::Button::new("Mover a Papelera")).clicked() {
                self.ask(Confirm::Trash);
            }
            let del = egui::Button::new(RichText::new("Borrar definitivamente").color(Color32::WHITE))
                .fill(Color32::from_rgb(0xcf, 0x22, 0x2e));
            if ui.add_enabled(n > 0 && !busy, del).clicked() {
                self.ask(Confirm::Delete);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let t = self.trash_size();
                if ui.add_enabled(t > 0, egui::Button::new("Vaciar Papelera")).clicked() {
                    self.ask(Confirm::EmptyTrash);
                }
                ui.label(format!("Papelera: {}", human(t)));
            });
        });
    }

    fn ask(&mut self, c: Confirm) {
        self.confirm = Some(c);
        self.understood = false;
    }

    fn confirm_window(&mut self, ctx: &egui::Context) {
        let Some(c) = self.confirm else { return };
        let permanent = matches!(c, Confirm::Delete | Confirm::EmptyTrash);
        let mut close = false;
        let mut go = false;
        egui::Window::new("Confirmar")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                match c {
                    Confirm::Trash | Confirm::Delete => {
                        let verb = if c == Confirm::Trash { "Mover a la Papelera" } else { "Borrar definitivamente" };
                        ui.label(format!("{verb} {} elementos ({}):", self.selected.len(), human(self.selected_size())));
                        for p in self.selected.iter().take(8) {
                            ui.label(RichText::new(self.display_name(p)).monospace().small());
                        }
                        if self.selected.len() > 8 {
                            ui.label(format!("… y {} más", self.selected.len() - 8));
                        }
                    }
                    Confirm::EmptyTrash => {
                        ui.label(format!("Vaciar la Papelera ({}).", human(self.trash_size())));
                    }
                    Confirm::Prune(i) => {
                        let t = &tools::TOOLS[i];
                        ui.label(format!("Limpiar las cachés de {}. Se ejecutará:", t.name));
                        ui.label(RichText::new(t.describe()).monospace());
                        if t.bin == "docker" {
                            ui.colored_label(
                                Color32::from_rgb(0xe1, 0x6f, 0x24),
                                "Borra contenedores detenidos, redes sin uso e imágenes huérfanas.",
                            );
                        }
                    }
                }
                if permanent {
                    ui.add_space(6.0);
                    ui.checkbox(&mut self.understood, "Entiendo que esto no se puede deshacer");
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancelar").clicked() {
                        close = true;
                    }
                    if ui.add_enabled(!permanent || self.understood, egui::Button::new("Confirmar")).clicked() {
                        go = true;
                    }
                });
            });
        if go {
            match c {
                Confirm::Trash => self.remove(self.selected.iter().cloned().collect(), true),
                Confirm::Delete => self.remove(self.selected.iter().cloned().collect(), false),
                Confirm::EmptyTrash => {
                    let items = std::fs::read_dir(self.home.join(".Trash"))
                        .map(|rd| rd.flatten().map(|e| e.path()).collect())
                        .unwrap_or_else(|e| {
                            self.log += &format!("No se pudo leer la Papelera ({e}). Da Acceso total al disco a Freedom.\n");
                            Vec::new()
                        });
                    self.remove(items, false);
                }
                Confirm::Prune(i) => {
                    self.pruning.insert(i);
                    let (home, path) = (self.home.clone(), self.path_env.clone());
                    self.jobs.push(thread::spawn(move || Job::Pruned { tool: i, log: tools::TOOLS[i].prune(&home, &path) }));
                }
            }
        }
        if go || close {
            self.confirm = None;
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_jobs();
        if !self.jobs.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        egui::Panel::top("header").show(ui, |ui| {
            ui.add_space(6.0);
            self.header(ui);
            ui.add_space(8.0);
            self.grid(ui);
            ui.add_space(8.0);
        });
        egui::Panel::bottom("actions").show(ui, |ui| {
            ui.add_space(4.0);
            self.actions(ui);
            ui.add_space(4.0);
        });
        egui::Panel::right("tools").default_size(330.0).show(ui, |ui| self.tools_panel(ui));
        egui::CentralPanel::default().show(ui, |ui| self.list(ui));
        self.confirm_window(&ctx);
    }
}
