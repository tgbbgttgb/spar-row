#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[cfg(not(windows))]
fn main() {
    println!("Nester поддерживается только в Windows.");
}

#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod geometry;
#[cfg(windows)]
mod intel_cat;
#[cfg(windows)]
mod model;
#[cfg(windows)]
mod plotter_com;
#[cfg(windows)]
mod solver;
#[cfg(windows)]
mod svg_io;

#[cfg(windows)]
fn main() -> eframe::Result<()> {
    app_win::run()
}

#[cfg(windows)]
mod app_win {
    use crate::clipboard::{read_emf_from_clipboard, write_layout_to_clipboard};
    use crate::geometry::{generate_hpgl, split_paths_into_items};
    use crate::model::{
        apply_default_orientation, get_total_bounds, normalize_paths_to_mm, rotate_item_copy,
        AppSettings, CutItem, Pt,
    };
    use crate::plotter_com::PlotterController;
    use crate::solver::NestingController;
    use crate::svg_io::{export_items_to_svg, parse_svg_to_items};
    use eframe::egui::{self, Color32, FontId, Pos2, Rect, Stroke, Vec2};
    use std::collections::{HashSet, VecDeque};
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    pub fn run() -> eframe::Result<()> {
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1240.0, 680.0])
                .with_min_inner_size([1040.0, 580.0])
                .with_title("Компоновщик + Sparrow Rust (Intel CAT L3)"),
            ..Default::default()
        };

        eframe::run_native(
            "Plotter Nester",
            options,
            Box::new(|cc| {
                cc.egui_ctx.set_visuals(egui::Visuals::light());
                Ok(Box::new(NesterApp::new()))
            }),
        )
    }

    #[derive(Clone, Copy, PartialEq)]
    enum DragMode {
        None,
        Pan,
        MoveItems,
        BoxSelect,
    }

    struct NesterApp {
        ini_path: PathBuf,
        settings: AppSettings,
        items: Vec<CutItem>,
        selected: HashSet<usize>,
        undo_stack: VecDeque<Vec<CutItem>>,

        view_zoom: f32,
        pan_x: f32,
        pan_y: f32,

        drag_mode: DragMode,
        drag_start_pos: Pos2,
        drag_cur_pos: Pos2,
        drag_saved_undo: bool,

        nester: NestingController,
        plotter: PlotterController,
        available_ports: Vec<String>,
        ui_msg: String,
    }

    impl NesterApp {
        fn new() -> Self {
            let ini_path = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("START.INI")))
                .unwrap_or_else(|| PathBuf::from("START.INI"));

            let settings = AppSettings::load_ini(&ini_path);
            let available_ports = PlotterController::available_ports();

            let mut app = Self {
                ini_path,
                settings,
                items: Vec::new(),
                selected: HashSet::new(),
                undo_stack: VecDeque::with_capacity(12),
                view_zoom: 1.0,
                pan_x: 0.0,
                pan_y: 0.0,
                drag_mode: DragMode::None,
                drag_start_pos: Pos2::ZERO,
                drag_cur_pos: Pos2::ZERO,
                drag_saved_undo: false,
                nester: NestingController::new(),
                plotter: PlotterController::new(),
                available_ports,
                ui_msg: "Готов к работе".to_string(),
            };

            let args: Vec<String> = std::env::args().collect();
            if args.len() > 1 {
                if args[1].eq_ignore_ascii_case("--paste") || args[1].eq_ignore_ascii_case("/auto") {
                    app.paste_from_clipboard(true);
                } else {
                    let p = PathBuf::from(&args[1]);
                    if p.exists() {
                        if let Ok(bytes) = std::fs::read(&p) {
                            let svg_text = String::from_utf8_lossy(&bytes);
                            if let Ok(loaded) = parse_svg_to_items(&svg_text) {
                                app.items = loaded;
                                if !app.items.is_empty() {
                                    app.selected.insert(0);
                                }
                            }
                        }
                    }
                }
            }
            app
        }
        fn push_undo(&mut self) {
            if self.undo_stack.len() >= 10 {
                self.undo_stack.pop_front();
            }
            self.undo_stack.push_back(self.items.clone());
        }

        fn undo(&mut self) {
            if let Some(prev) = self.undo_stack.pop_back() {
                self.items = prev;
                self.selected.clear();
                self.ui_msg = format!("Откат действия (осталось шагов: {})", self.undo_stack.len());
            } else {
                self.ui_msg = "Нет действий для отката".to_string();
            }
        }

        fn primary_selected(&self) -> Option<usize> {
            self.selected.iter().copied().min()
        }

        fn toggle_group_ungroup(&mut self) {
            if self.selected.is_empty() {
                return;
            }
            if self.selected.len() >= 2 {
                // Группируем все выделенные объекты в единый монолитный объект
                self.push_undo();
                let mut indices: Vec<usize> = self.selected.iter().copied().collect();
                indices.sort_unstable();

                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;

                for &idx in &indices {
                    let obj = &self.items[idx];
                    min_x = min_x.min(obj.x);
                    min_y = min_y.min(obj.y);
                    max_x = max_x.max(obj.x + obj.w);
                    max_y = max_y.max(obj.y + obj.h);
                }

                let mut merged_paths: Vec<Vec<Pt>> = Vec::new();
                for &idx in &indices {
                    let obj = &self.items[idx];
                    for poly in &obj.paths {
                        let shifted: Vec<Pt> = poly
                            .iter()
                            .map(|p| Pt {
                                x: (obj.x + p.x) - min_x,
                                y: (obj.y + p.y) - min_y,
                            })
                            .collect();
                        merged_paths.push(shifted);
                    }
                }

                let w = (max_x - min_x).max(0.0);
                let h = (max_y - min_y).max(0.0);
                let grouped = CutItem {
                    name: format!("Группа ({:.1}×{:.1} мм)", w, h),
                    paths: merged_paths,
                    x: min_x,
                    y: min_y,
                    w,
                    h,
                };

                for &idx in indices.iter().rev() {
                    self.items.remove(idx);
                }
                let insert_pos = indices[0].min(self.items.len());
                self.items.insert(insert_pos, grouped);
                self.selected.clear();
                self.selected.insert(insert_pos);
                self.ui_msg = format!("Сгруппировано объектов: {}", indices.len());
            } else if self.selected.len() == 1 {
                // Разгруппируем выделенный составной объект на отдельные контуры
                let idx = *self.selected.iter().next().unwrap();
                let parts = split_paths_into_items(&self.items[idx].paths, self.items[idx].x, self.items[idx].y, false);
                if parts.len() > 1 {
                    self.push_undo();
                    self.items.remove(idx);
                    self.selected.clear();
                    let count = parts.len();
                    for (offset, mut p) in parts.into_iter().enumerate() {
                        p.name = format!("Деталь #{} ({:.1}×{:.1} мм)", idx + offset + 1, p.w, p.h);
                        self.items.insert(idx + offset, p);
                        self.selected.insert(idx + offset);
                    }
                    self.ui_msg = format!("Разгруппировано на деталей: {}", count);
                } else {
                    self.ui_msg = "Объект уже состоит из одного контура".to_string();
                }
            }
        }

        fn paste_from_clipboard(&mut self, auto_split: bool) {
            match read_emf_from_clipboard(48) {
                Ok(paths) if !paths.is_empty() => {
                    self.push_undo();
                    let mut obj = normalize_paths_to_mm(paths);
                    obj = apply_default_orientation(obj);
                    let base_x = if let Some(last) = self.items.last() {
                        (last.x + last.w + 3.0).round()
                    } else {
                        0.0
                    };
                    if auto_split {
                        let parts = split_paths_into_items(&obj.paths, base_x, 0.0, false);
                        if !parts.is_empty() {
                            let start_i = self.items.len();
                            self.items.extend(parts);
                            self.selected.clear();
                            for i in start_i..self.items.len() {
                                self.selected.insert(i);
                            }
                            self.ui_msg = format!("Вставлено и разбито: {} дет.", self.items.len() - start_i);
                            return;
                        }
                    }
                    obj.x = base_x;
                    obj.y = 0.0;
                    obj.name = format!("Буфер #{} ({:.1}×{:.1} мм)", self.items.len() + 1, obj.w, obj.h);
                    self.items.push(obj);
                    self.selected.clear();
                    self.selected.insert(self.items.len() - 1);
                    self.ui_msg = "Вставлено из буфера обмена".to_string();
                }
                Ok(_) => self.ui_msg = "В буфере нет векторных контуров".to_string(),
                Err(e) => self.ui_msg = e,
            }
        }

        fn load_svg_dialog(&mut self) {
            if let Some(path) = rfd::FileDialog::new().add_filter("SVG файлы", &["svg"]).pick_file() {
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        let svg_text = String::from_utf8_lossy(&bytes);
                        match parse_svg_to_items(&svg_text) {
                            Ok(loaded) if !loaded.is_empty() => {
                                self.push_undo();
                                let min_x = loaded.iter().map(|o| o.x).fold(f64::INFINITY, f64::min);
                                let min_y = loaded.iter().map(|o| o.y).fold(f64::INFINITY, f64::min);
                                let base_x = if self.items.is_empty() { 0.0 } else { get_total_bounds(&self.items).max_x + 3.0 };
                                let start_i = self.items.len();
                                let count = loaded.len();
                                for mut obj in loaded {
                                    obj.x = ((base_x + (obj.x - min_x)) * 100.0).round() / 100.0;
                                    obj.y = ((obj.y - min_y) * 100.0).round() / 100.0;
                                    obj.name = format!("SVG #{} ({:.1}×{:.1} мм)", self.items.len() + 1, obj.w, obj.h);
                                    self.items.push(obj);
                                }
                                self.selected.clear();
                                for i in start_i..self.items.len() {
                                    self.selected.insert(i);
                                }
                                self.ui_msg = format!("Загружено из SVG: {} дет.", count);
                            }
                            Ok(_) => self.ui_msg = "В SVG не найдено контуров".to_string(),
                            Err(e) => self.ui_msg = e,
                        }
                    }
                    Err(e) => self.ui_msg = format!("Ошибка чтения файла: {}", e),
                }
            }
        }
        fn save_plt_dialog(&mut self) {
            if self.items.is_empty() {
                return;
            }
            let mut fname = self.settings.plt_name.trim().to_string();
            if fname.is_empty() {
                fname = "rasklad.plt".to_string();
            }
            if !fname.to_ascii_lowercase().ends_with(".plt") {
                fname.push_str(".plt");
            }
            if let Some(path) = rfd::FileDialog::new().set_file_name(&fname).add_filter("HP-GL Plotter", &["plt"]).save_file() {
                let off = if self.settings.software_offset { self.settings.offset_mm } else { 0.0 };
                let hpgl = generate_hpgl(&self.items, self.settings.hpgl_scale, off, self.settings.overcut_mm, self.settings.flip_x);
                match std::fs::write(&path, hpgl.as_bytes()) {
                    Ok(_) => self.ui_msg = format!("Сохранено: {}", path.display()),
                    Err(e) => self.ui_msg = format!("Ошибка сохранения .plt: {}", e),
                }
            }
        }

        fn save_svg_dialog(&mut self) {
            if self.items.is_empty() {
                return;
            }
            let base = self.settings.plt_name.trim().trim_end_matches(".plt").trim_end_matches(".svg");
            let fname = format!("{}.svg", if base.is_empty() { "rasklad" } else { base });
            if let Some(path) = rfd::FileDialog::new().set_file_name(&fname).add_filter("SVG файлы", &["svg"]).save_file() {
                let svg = export_items_to_svg(
                    &self.items,
                    (self.settings.sheet_w_cm * 10.0).max(10.0),
                    (self.settings.sheet_h_cm * 10.0).max(5.0),
                    self.settings.flip_x,
                );
                match std::fs::write(&path, svg.as_bytes()) {
                    Ok(_) => self.ui_msg = format!("Выгружено в SVG: {} дет.", self.items.len()),
                    Err(e) => self.ui_msg = format!("Ошибка сохранения SVG: {}", e),
                }
            }
        }

        fn split_all_items(&mut self) {
            if self.items.is_empty() {
                return;
            }
            self.push_undo();
            let mut new_items = Vec::new();
            for obj in &self.items {
                let parts = split_paths_into_items(&obj.paths, obj.x, obj.y, false);
                if parts.is_empty() {
                    new_items.push(obj.clone());
                } else {
                    new_items.extend(parts);
                }
            }
            for (i, it) in new_items.iter_mut().enumerate() {
                it.name = format!("Деталь #{} ({:.1}×{:.1} мм)", i + 1, it.w, it.h);
            }
            self.items = new_items;
            self.selected.clear();
            if !self.items.is_empty() {
                self.selected.insert(0);
            }
            self.ui_msg = format!("Разбито на деталей: {}", self.items.len());
        }
    }

    impl eframe::App for NesterApp {
        fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            let nest_res = self.nester.result_items.lock().unwrap().take();
            if let Some(res) = nest_res {
                self.push_undo();
                self.items = res;
                self.selected.clear();
                for i in 0..self.items.len() {
                    self.selected.insert(i);
                }
            }
            if self.nester.is_running.load(Ordering::Relaxed) {
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            } else if self.plotter.is_sending.load(Ordering::Relaxed) {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }

            // Глобальные горячие клавиши: Ctrl+Z, Ctrl+G, Ctrl+A, Delete
            if !ctx.wants_keyboard_input() {
                let (ctrl_z, ctrl_g, ctrl_a, del_pressed) = ctx.input(|i| {
                    (
                        i.modifiers.command && i.key_pressed(egui::Key::Z),
                        i.modifiers.command && i.key_pressed(egui::Key::G),
                        i.modifiers.command && i.key_pressed(egui::Key::A),
                        i.key_pressed(egui::Key::Delete),
                    )
                });
                if ctrl_z {
                    self.undo();
                }
                if ctrl_g {
                    self.toggle_group_ungroup();
                }
                if ctrl_a && !self.items.is_empty() {
                    self.selected = (0..self.items.len()).collect();
                    self.ui_msg = format!("Выделено объектов: {}", self.selected.len());
                }
                if del_pressed && !self.selected.is_empty() {
                    self.push_undo();
                    let mut to_del: Vec<usize> = self.selected.iter().copied().collect();
                    to_del.sort_unstable();
                    let cnt = to_del.len();
                    for &idx in to_del.iter().rev() {
                        if idx < self.items.len() {
                            self.items.remove(idx);
                        }
                    }
                    self.selected.clear();
                    self.ui_msg = format!("Удалено объектов: {}", cnt);
                }
            }

            // Нижняя панель: Экспорт и Калибровка буфера обмена
            egui::TopBottomPanel::bottom("bottom_panel").show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Файл:");
                    ui.add(egui::TextEdit::singleline(&mut self.settings.plt_name).desired_width(170.0));
                    if ui.button("Записать .plt").clicked() {
                        self.save_plt_dialog();
                    }
                    if ui.button("Выгрузить .svg").clicked() {
                        self.save_svg_dialog();
                    }
                    if ui.button("📋 В буфер (Xara / Corel)").clicked() {
                        match write_layout_to_clipboard(
                            &self.items,
                            self.settings.flip_x,
                            self.settings.buf_svg,
                            self.settings.buf_scale_x,
                            self.settings.buf_scale_y,
                        ) {
                            Ok(_) => self.ui_msg = format!(
                                "В буфере (X:{:.1}%, Y:{:.1}%)",
                                self.settings.buf_scale_x, self.settings.buf_scale_y
                            ),
                            Err(e) => self.ui_msg = e,
                        }
                    }
                    ui.separator();
                    ui.checkbox(&mut self.settings.buf_svg, "Нативный SVG");
                    ui.label("Калибр. X (%):");
                    ui.add(egui::DragValue::new(&mut self.settings.buf_scale_x).speed(0.1).range(50.0..=200.0));
                    ui.label("Y (%):");
                    ui.add(egui::DragValue::new(&mut self.settings.buf_scale_y).speed(0.1).range(50.0..=200.0));
                });
                ui.add_space(4.0);
            });
            // Правая панель: Раскладка Sparrow, Буфер/детали, COM-порт каттера
            egui::SidePanel::right("right_panel").exact_width(530.0).show(ctx, |ui| {
                ui.columns(2, |cols| {
                    // Колонка 1: Раскладка Sparrow и детали
                    cols[0].group(|ui| {
                        ui.heading("1. Раскладка Sparrow (Rust)");
                        ui.horizontal(|ui| {
                            if ui.button("📂 Файл (SVG)...").clicked() {
                                self.load_svg_dialog();
                            }
                            if ui.button("Разбить всё").clicked() {
                                self.split_all_items();
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Лист Д/В (см):");
                            ui.add(egui::DragValue::new(&mut self.settings.sheet_w_cm).speed(0.5).range(1.0..=500.0));
                            ui.add(egui::DragValue::new(&mut self.settings.sheet_h_cm).speed(0.5).range(0.5..=200.0));
                        });
                        ui.horizontal(|ui| {
                            ui.label("Отступ (мм) / Шаг °:");
                            ui.add(egui::DragValue::new(&mut self.settings.margin_mm).speed(0.1).range(0.0..=50.0));
                            ui.add(egui::DragValue::new(&mut self.settings.rot_step_deg).speed(1).range(-1..=180));
                        });
                        ui.horizontal(|ui| {
                            ui.label("Физ. ядер / Время (с):");
                            ui.add(egui::DragValue::new(&mut self.settings.workers).speed(1).range(1..=64));
                            ui.add(egui::DragValue::new(&mut self.settings.time_sec).speed(1).range(1..=600));
                        });
                        ui.checkbox(&mut self.settings.intel_cat, "Ускорение Xeon L3 (Intel CAT 90%)");
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.settings.simplify_enabled, "Упрощение контуров (мм):");
                            ui.add_enabled(
                                self.settings.simplify_enabled,
                                egui::DragValue::new(&mut self.settings.simplify_tol_mm).speed(0.01).range(0.0..=5.0),
                            );
                        });

                        let running = self.nester.is_running.load(Ordering::Relaxed);
                        ui.horizontal(|ui| {
                            if ui.add_enabled(!running, egui::Button::new("⚡ Запустить раскладку")).clicked() {
                                self.nester.start_sparrow(self.items.clone(), self.settings.clone());
                            }
                            if ui.add_enabled(running, egui::Button::new("Стоп")).clicked() {
                                self.nester.stop_flag.store(true, Ordering::Relaxed);
                            }
                        });
                        let nest_st = self.nester.status.lock().unwrap().clone();
                        ui.colored_label(Color32::DARK_BLUE, nest_st);
                    });

                    cols[0].add_space(6.0);
                    cols[0].group(|ui| {
                        ui.heading("2. Буфер и детали");
                        ui.horizontal(|ui| {
                            if ui.button("📋 Вставить из буфера").clicked() {
                                self.paste_from_clipboard(false);
                            }
                            if ui.button("Очистить").clicked() && !self.items.is_empty() {
                                self.push_undo();
                                self.items.clear();
                                self.selected.clear();
                            }
                        });

                        ui.horizontal(|ui| {
                            if ui.add_enabled(!self.selected.is_empty(), egui::Button::new("🔗 Групп. / Разгрупп. (Ctrl+G)")).clicked() {
                                self.toggle_group_ungroup();
                            }
                            if ui.add_enabled(!self.undo_stack.is_empty(), egui::Button::new("↩ (Ctrl+Z)")).clicked() {
                                self.undo();
                            }
                        });

                        let prim_idx = self.primary_selected();
                        let cur_name = if self.selected.len() > 1 {
                            format!("Выделено объектов: {}", self.selected.len())
                        } else {
                            prim_idx
                                .and_then(|i| self.items.get(i))
                                .map(|o| o.name.clone())
                                .unwrap_or_else(|| "(Нет объектов)".into())
                        };
                        egui::ComboBox::from_id_salt("obj_combo").selected_text(cur_name).width(235.0).show_ui(ui, |ui| {
                            for (i, it) in self.items.iter().enumerate() {
                                let is_s = self.selected.contains(&i);
                                if ui.selectable_label(is_s, &it.name).clicked() {
                                    self.selected.clear();
                                    self.selected.insert(i);
                                }
                            }
                        });
                        if let Some(idx) = prim_idx {
                            if self.selected.len() == 1 {
                                if let Some(obj) = self.items.get_mut(idx) {
                                    ui.horizontal(|ui| {
                                        ui.label("X:");
                                        ui.add(egui::DragValue::new(&mut obj.x).speed(0.5));
                                        ui.label("Y:");
                                        ui.add(egui::DragValue::new(&mut obj.y).speed(0.5));
                                    });
                                }
                            }
                            ui.horizontal(|ui| {
                                if ui.button("Дубль").clicked() {
                                    self.push_undo();
                                    let mut c = self.items[idx].clone();
                                    c.x = (c.x + c.w + 3.0).round();
                                    c.name = format!("Копия ({:.1}×{:.1} мм)", c.w, c.h);
                                    self.items.push(c);
                                    self.selected.clear();
                                    self.selected.insert(self.items.len() - 1);
                                }
                                if ui.button("Поворот 90°").clicked() {
                                    self.push_undo();
                                    let mut r = rotate_item_copy(&self.items[idx], 90.0);
                                    r.name = format!("Деталь #{} ({:.1}×{:.1} мм)", idx + 1, r.w, r.h);
                                    self.items[idx] = r;
                                }
                                if ui.button("Удалить").clicked() {
                                    self.push_undo();
                                    let mut to_del: Vec<usize> = self.selected.iter().copied().collect();
                                    to_del.sort_unstable();
                                    for &i in to_del.iter().rev() {
                                        if i < self.items.len() {
                                            self.items.remove(i);
                                        }
                                    }
                                    self.selected.clear();
                                }
                            });
                            ui.horizontal(|ui| {
                                if ui.button("Зеркало X").clicked() {
                                    self.push_undo();
                                    let w = self.items[idx].w;
                                    for poly in &mut self.items[idx].paths {
                                        for pt in poly {
                                            pt.x = w - pt.x;
                                        }
                                    }
                                }
                                if ui.button("Авто-ряд (X+)").clicked() {
                                    self.push_undo();
                                    let mut cx = 0.0_f64;
                                    for it in &mut self.items {
                                        it.x = cx;
                                        it.y = 0.0;
                                        cx = (cx + it.w + 3.0).round();
                                    }
                                }
                            });
                        }
                    });

                    // Колонка 2: COM-порт каттера, Оффсет, Отправка
                    cols[1].group(|ui| {
                        ui.heading("3. COM-порт каттера");
                        ui.horizontal(|ui| {
                            ui.label("Порт:");
                            egui::ComboBox::from_id_salt("port_cb").selected_text(&self.settings.com_port).width(75.0).show_ui(ui, |ui| {
                                for p in &self.available_ports {
                                    ui.selectable_value(&mut self.settings.com_port, p.clone(), p);
                                }
                            });
                            ui.label("Бод:");
                            egui::ComboBox::from_id_salt("baud_cb").selected_text(self.settings.baud_rate.to_string()).width(70.0).show_ui(ui, |ui| {
                                for b in [9600u32, 19200, 38400, 57600, 115200] {
                                    ui.selectable_value(&mut self.settings.baud_rate, b, b.to_string());
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            ui.label("Чётн:");
                            egui::ComboBox::from_id_salt("par_cb").selected_text(&self.settings.parity).width(65.0).show_ui(ui, |ui| {
                                for p in ["None", "Even", "Odd"] {
                                    ui.selectable_value(&mut self.settings.parity, p.to_string(), p);
                                }
                            });
                            ui.label("Поток:");
                            egui::ComboBox::from_id_salt("flow_cb").selected_text(&self.settings.flow_control).width(75.0).show_ui(ui, |ui| {
                                for f in ["None", "RTS/CTS"] {
                                    ui.selectable_value(&mut self.settings.flow_control, f.to_string(), f);
                                }
                            });
                        });
                    });

                    cols[1].add_space(6.0);
                    cols[1].group(|ui| {
                        ui.heading("4. Параметры резки");
                        ui.radio_value(&mut self.settings.software_offset, false, "Hardware (плоттер)");
                        ui.radio_value(&mut self.settings.software_offset, true, "Software (расчёт в коде)");
                        ui.horizontal(|ui| {
                            ui.label("Оффсет / Перерез (мм):");
                            ui.add(egui::DragValue::new(&mut self.settings.offset_mm).speed(0.05).range(0.0..=5.0));
                            ui.add(egui::DragValue::new(&mut self.settings.overcut_mm).speed(0.05).range(0.0..=5.0));
                        });
                        ui.horizontal(|ui| {
                            ui.label("Масштаб HPGL (ед./мм):");
                            ui.add(egui::DragValue::new(&mut self.settings.hpgl_scale).speed(0.5).range(1.0..=200.0));
                        });
                        ui.label("Точка старта ножа (0,0):");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut self.settings.flip_x, false, "Слева внизу");
                            ui.radio_value(&mut self.settings.flip_x, true, "Справа внизу");
                        });
                        if ui.button("💾 Сохранить настройки (START.INI)").clicked() {
                            match self.settings.save_ini(&self.ini_path) {
                                Ok(_) => self.ui_msg = "Настройки сохранены в START.INI".to_string(),
                                Err(e) => self.ui_msg = format!("Ошибка сохранения INI: {}", e),
                            }
                        }
                    });
                    cols[1].add_space(6.0);
                    cols[1].group(|ui| {
                        ui.heading("5. Отправка на каттер");
                        ui.horizontal(|ui| {
                            if ui.button("Квадрат 2×2 см").clicked() {
                                let s = (20.0_f64 * self.settings.hpgl_scale).round() as i64;
                                self.plotter.send_hpgl(format!("IN;SP1;PU0,0;PD{},0,{},{},0,{},0,0;PU0,0;", s, s, s, s), self.settings.clone());
                            }
                            if ui.button("Обводка габаритов").clicked() && !self.items.is_empty() {
                                let b = get_total_bounds(&self.items);
                                let sc = self.settings.hpgl_scale;
                                let (x0, y0, x1, y1) = ((b.min_x * sc).round() as i64, (b.min_y * sc).round() as i64, (b.max_x * sc).round() as i64, (b.max_y * sc).round() as i64);
                                self.plotter.send_hpgl(format!("IN;PU{},{};PU{},{};PU{},{};PU{},{};PU{},{};PU0,0;", x0, y0, x1, y0, x1, y1, x0, y1, x0, y0), self.settings.clone());
                            }
                        });
                        let sending = self.plotter.is_sending.load(Ordering::Relaxed);
                        if ui.add_enabled(!sending && !self.items.is_empty(), egui::Button::new("🚀 ОТПРАВИТЬ НА КАТТЕР")).clicked() {
                            let off = if self.settings.software_offset { self.settings.offset_mm } else { 0.0 };
                            let hpgl = generate_hpgl(&self.items, self.settings.hpgl_scale, off, self.settings.overcut_mm, self.settings.flip_x);
                            self.plotter.send_hpgl(hpgl, self.settings.clone());
                        }
                        ui.horizontal(|ui| {
                            let paused = self.plotter.is_paused.load(Ordering::Relaxed);
                            if ui.add_enabled(sending, egui::Button::new(if paused { "Продолжить" } else { "Пауза" })).clicked() {
                                self.plotter.is_paused.store(!paused, Ordering::Relaxed);
                            }
                            if ui.add_enabled(sending, egui::Button::new("Стоп")).clicked() {
                                self.plotter.is_aborted.store(true, Ordering::Relaxed);
                            }
                        });
                        let prog = *self.plotter.progress.lock().unwrap();
                        ui.add(egui::ProgressBar::new(prog).show_percentage());
                        ui.label(self.plotter.status.lock().unwrap().clone());
                    });
                });
                ui.separator();
                ui.colored_label(Color32::from_rgb(30, 100, 180), &self.ui_msg);
            });

            // Центральная панель: Векторный холст
            egui::CentralPanel::default().show(ctx, |ui| {
                let b = get_total_bounds(&self.items);
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "Все объекты: {:.2} × {:.2} см | Лист: {:.1} × {:.1} см | ЛКМ: выбор/перенос, ПКМ: холст",
                        b.obj_w / 10.0, b.obj_h / 10.0, self.settings.sheet_w_cm, self.settings.sheet_h_cm
                    ));
                    if ui.button("100%").clicked() {
                        self.view_zoom = 1.0;
                        self.pan_x = 0.0;
                        self.pan_y = 0.0;
                    }
                });

                let (rect, resp) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                if resp.hovered() {
                    let scroll = ctx.input(|i| i.raw_scroll_delta.y);
                    if scroll.abs() > 0.1 {
                        let factor = if scroll > 0.0 { 1.15 } else { 1.0 / 1.15 };
                        self.view_zoom = (self.view_zoom * factor).clamp(0.2, 25.0);
                    }
                }

                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 0.0, Color32::WHITE);

                let pad_r = 32.0f32;
                let pad_b = 22.0f32;
                let pad_l = 12.0f32;
                let pad_t = 12.0f32;
                let draw_w = (rect.width() - pad_l - pad_r).max(10.0);
                let draw_h = (rect.height() - pad_t - pad_b).max(10.0);

                let target_w = (self.settings.sheet_w_cm * 10.0).max(10.0) as f32;
                let target_h = (self.settings.sheet_h_cm * 10.0).max(5.0) as f32;
                let sheet_w = (target_w + 10.0).max(b.max_x as f32 + 10.0).max(50.0);
                let sheet_h = (target_h + 10.0).max(b.max_y as f32 + 10.0).max(40.0);
                let v_scale = (draw_w / sheet_w).min(draw_h / sheet_h) * self.view_zoom;
                let flip_x = self.settings.flip_x;

                                let pan_x = self.pan_x;
                let pan_y = self.pan_y;

                let map_pt = |dist_x_mm: f64, dist_y_mm: f64| -> Pos2 {
                    let sx = if flip_x {
                        rect.right() - pad_r + pan_x - (dist_x_mm as f32) * v_scale
                    } else {
                        rect.left() + pad_l + pan_x + (dist_x_mm as f32) * v_scale
                    };
                    let sy = rect.bottom() - pad_b + pan_y - (dist_y_mm as f32) * v_scale;
                    Pos2::new(sx, sy)
                };


                               let obj_to_screen = |wx: f64, wy: f64| -> Pos2 {
                    map_pt(wx, wy)
                };


                if resp.drag_started_by(egui::PointerButton::Secondary) || resp.drag_started_by(egui::PointerButton::Middle) {
                    self.drag_mode = DragMode::Pan;
                } else if resp.drag_started_by(egui::PointerButton::Primary) {
                    if let Some(pos) = resp.interact_pointer_pos() {
                        self.drag_start_pos = pos;
                        self.drag_cur_pos = pos;
                        self.drag_saved_undo = false;
                        let mut hit = None;
                        let mut best_area = f64::INFINITY;
                        for (idx, obj) in self.items.iter().enumerate() {
                            let b1 = obj_to_screen(obj.x, obj.y);
                            let b2 = obj_to_screen(obj.x + obj.w, obj.y + obj.h);
                            if Rect::from_two_pos(b1, b2).expand(3.0).contains(pos) {
                                let area = obj.w * obj.h;
                                if area < best_area {
                                    best_area = area;
                                    hit = Some(idx);
                                }
                            }
                        }
                        if let Some(h_idx) = hit {
                            if !self.selected.contains(&h_idx) {
                                self.selected.clear();
                                self.selected.insert(h_idx);
                            }
                            self.drag_mode = DragMode::MoveItems;
                        } else {
                            self.drag_mode = DragMode::BoxSelect;
                        }
                    }
                }
                if resp.dragged() {
                    let delta = resp.drag_delta();
                    match self.drag_mode {
                        DragMode::Pan => {
                            self.pan_x += delta.x;
                            self.pan_y += delta.y;
                        }
                                                DragMode::MoveItems => {
                            if !self.drag_saved_undo {
                                self.push_undo();
                                self.drag_saved_undo = true;
                            }
                            // В режиме flip_x экранная ось X идёт справа налево, поэтому сдвиг мыши вправо (delta.x > 0)
                            // приближает объект к правому краю (уменьшает dist_x), а сдвиг влево (delta.x < 0) — удаляет (увеличивает dist_x).
                            // В результате на экране объект всегда движется 1-в-1 за курсором мыши!
                            let sign_x = if flip_x { -1.0 } else { 1.0 };
                            let dx_mm = sign_x * (delta.x / v_scale) as f64;
                            let dy_mm = -(delta.y / v_scale) as f64;
                            for &idx in &self.selected {
                                if let Some(obj) = self.items.get_mut(idx) {
                                    obj.x = (obj.x + dx_mm).max(0.0);
                                    obj.y = (obj.y + dy_mm).max(0.0);
                                }
                            }
                        }

                        DragMode::BoxSelect => {
                            if let Some(pos) = resp.interact_pointer_pos() {
                                self.drag_cur_pos = pos;
                            }
                        }
                        DragMode::None => {}
                    }
                }

                if resp.drag_stopped() {
                    if self.drag_mode == DragMode::BoxSelect {
                        let sel_rect = Rect::from_two_pos(self.drag_start_pos, self.drag_cur_pos);
                        let shift = ctx.input(|i| i.modifiers.shift);
                        if !shift {
                            self.selected.clear();
                        }
                        for (idx, obj) in self.items.iter().enumerate() {
                            let b1 = obj_to_screen(obj.x, obj.y);
                            let b2 = obj_to_screen(obj.x + obj.w, obj.y + obj.h);
                            if sel_rect.intersects(Rect::from_two_pos(b1, b2)) {
                                self.selected.insert(idx);
                            }
                        }
                    }
                    self.drag_mode = DragMode::None;
                }

                if resp.clicked_by(egui::PointerButton::Primary) {
                    if let Some(click_pos) = resp.interact_pointer_pos() {
                        let shift = ctx.input(|i| i.modifiers.shift);
                        let mut hit_idx = None;
                        let mut best_area = f64::INFINITY;
                        for (idx, obj) in self.items.iter().enumerate() {
                            let b1 = obj_to_screen(obj.x, obj.y);
                            let b2 = obj_to_screen(obj.x + obj.w, obj.y + obj.h);
                            if Rect::from_two_pos(b1, b2).expand(3.0).contains(click_pos) {
                                let area = obj.w * obj.h;
                                if area < best_area {
                                    best_area = area;
                                    hit_idx = Some(idx);
                                }
                            }
                        }
                        if !shift {
                            self.selected.clear();
                        }
                        if let Some(h) = hit_idx {
                            if shift && self.selected.contains(&h) {
                                self.selected.remove(&h);
                            } else {
                                self.selected.insert(h);
                            }
                        }
                    }
                }

                let grid_pen = Stroke::new(1.0_f32, Color32::from_rgb(240, 240, 240));
                let max_vis_x = sheet_w.max((rect.width() + self.pan_x.abs()) / v_scale) as f64;
                let max_vis_y = sheet_h.max((rect.height() + self.pan_y.abs()) / v_scale) as f64;
                let mut gx = 10.0;
                while gx <= max_vis_x {
                    let p1 = map_pt(gx, 0.0);
                    painter.line_segment([Pos2::new(p1.x, rect.top()), Pos2::new(p1.x, rect.bottom() - pad_b)], grid_pen);
                    gx += 10.0;
                }
                let mut gy = 10.0;
                while gy <= max_vis_y {
                    let p1 = map_pt(0.0, gy);
                    painter.line_segment([Pos2::new(rect.left(), p1.y), Pos2::new(rect.right() - pad_r, p1.y)], grid_pen);
                    gy += 10.0;
                }

                let s_p1 = map_pt(0.0, 0.0);
                let s_p2 = map_pt(target_w as f64, target_h as f64);
                painter.rect_stroke(Rect::from_two_pos(s_p1, s_p2), 0.0_f32, Stroke::new(1.2_f32, Color32::from_rgb(30, 136, 229)), egui::StrokeKind::Inside);

                let pen_norm = Stroke::new(1.3_f32, Color32::from_rgb(21, 101, 192));
                let pen_sel = Stroke::new(2.0_f32, Color32::from_rgb(229, 57, 53));
                for (idx, obj) in self.items.iter().enumerate() {
                    let is_sel = self.selected.contains(&idx);
                    let pen = if is_sel { pen_sel } else { pen_norm };
                    let b1 = obj_to_screen(obj.x, obj.y);
                    let b2 = obj_to_screen(obj.x + obj.w, obj.y + obj.h);
                    let box_rect = Rect::from_two_pos(b1, b2);
                    painter.rect_stroke(box_rect, 0.0_f32, Stroke::new(1.0_f32, if is_sel { Color32::from_rgba_unmultiplied(229, 57, 53, 140) } else { Color32::from_rgba_unmultiplied(21, 101, 192, 60) }), egui::StrokeKind::Inside);
                    if self.items.len() > 1 {
                        painter.text(box_rect.left_top() + Vec2::new(2.0, 1.0), egui::Align2::LEFT_TOP, format!("#{}", idx + 1), FontId::proportional(11.0), Color32::from_rgb(21, 101, 192));
                    }
                    for poly in &obj.paths {
                        for w in poly.windows(2) {
                            painter.line_segment([obj_to_screen(obj.x + w[0].x, obj.y + w[0].y), obj_to_screen(obj.x + w[1].x, obj.y + w[1].y)], pen);
                        }
                    }
                }

                if self.drag_mode == DragMode::BoxSelect {
                    let sel_rect = Rect::from_two_pos(self.drag_start_pos, self.drag_cur_pos);
                    painter.rect_filled(sel_rect, 0.0, Color32::from_rgba_unmultiplied(30, 136, 229, 25));
                    painter.rect_stroke(sel_rect, 0.0_f32, Stroke::new(1.2_f32, Color32::from_rgb(30, 136, 229)), egui::StrokeKind::Inside);
                }

                let origin = map_pt(0.0, 0.0);
                let red_pen = Stroke::new(2.2_f32, Color32::RED);
                let dir_x = if flip_x { -18.0 } else { 18.0 };
                painter.circle_filled(origin, 4.5, Color32::RED);
                painter.line_segment([origin, Pos2::new(origin.x + dir_x, origin.y)], red_pen);
                painter.line_segment([origin, Pos2::new(origin.x, origin.y - 18.0)], red_pen);
                painter.text(
                    Pos2::new(origin.x + if flip_x { -6.0 } else { 6.0 }, origin.y - 20.0),
                    if flip_x { egui::Align2::RIGHT_BOTTOM } else { egui::Align2::LEFT_BOTTOM },
                    "0,0 СТАРТ",
                    FontId::proportional(11.0),
                    Color32::RED,
                );

                painter.rect_filled(Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - pad_b), rect.max), 0.0, Color32::from_rgb(245, 245, 245));
                painter.rect_filled(Rect::from_min_max(Pos2::new(rect.right() - pad_r, rect.top()), rect.max), 0.0, Color32::from_rgb(245, 245, 245));
                let mut rx = 0.0;
                while rx <= max_vis_x {
                    let px = map_pt(rx, 0.0).x;
                    if px >= rect.left() && px <= rect.right() - pad_r {
                        painter.line_segment([Pos2::new(px, rect.bottom() - pad_b), Pos2::new(px, rect.bottom() - pad_b + 5.0)], Stroke::new(1.0_f32, Color32::DARK_GRAY));
                        painter.text(Pos2::new(px, rect.bottom() - pad_b + 6.0), egui::Align2::CENTER_TOP, format!("{:.0}", rx / 10.0), FontId::proportional(10.0), Color32::BLACK);
                    }
                    rx += 10.0;
                }
                let mut ry = 10.0;
                while ry <= max_vis_y {
                    let py = map_pt(0.0, ry).y;
                    if py >= rect.top() && py <= rect.bottom() - pad_b {
                        painter.line_segment([Pos2::new(rect.right() - pad_r, py), Pos2::new(rect.right() - pad_r + 5.0, py)], Stroke::new(1.0_f32, Color32::DARK_GRAY));
                        painter.text(Pos2::new(rect.right() - pad_r + 7.0, py), egui::Align2::LEFT_CENTER, format!("{:.0}", ry / 10.0), FontId::proportional(10.0), Color32::BLACK);
                    }
                    ry += 10.0;
                }
            });
        }
    }
}
