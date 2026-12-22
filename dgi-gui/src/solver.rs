use crate::intel_cat::{apply_process_affinity, configure_l3_cat, detect_cpu_topology};
use crate::model::{get_total_bounds, simplify_closed_polygon, AppSettings, CutItem};
use jagua_rs::io::import::Importer;
use jagua_rs::io::svg::s_layout_to_svg;
use jagua_rs::probs::spp::entities::SPSolution;
use jagua_rs::probs::spp::io::ext_repr::ExtSPInstance;
use rand::rngs::Xoshiro256PlusPlus;
use rand::SeedableRng;
use roxmltree::Document;
use sparrow::config::{ShrinkDecayStrategy, DEFAULT_SPARROW_CONFIG};
use sparrow::consts::{
    DRAW_OPTIONS, DEFAULT_COMPRESS_TIME_RATIO, DEFAULT_EXPLORE_TIME_RATIO,
    DEFAULT_FAIL_DECAY_RATIO_CMPR, DEFAULT_MAX_CONSEQ_FAILS_EXPL,
};
use sparrow::optimizer::optimize;
use sparrow::util::listener::{ReportType, SolutionListener};
use sparrow::util::terminator::Terminator;
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

struct GuiTerminator {
    stop_flag: Arc<AtomicBool>,
    timeout: Option<Instant>,
}

impl Terminator for GuiTerminator {
    fn kill(&self) -> bool {
        self.stop_flag.load(Ordering::Relaxed)
            || self.timeout.map_or(false, |t| Instant::now() >= t)
    }
    fn new_timeout(&mut self, timeout: Duration) {
        self.timeout = Some(Instant::now() + timeout);
    }
    fn timeout_at(&self) -> Option<Instant> {
        self.timeout
    }
}

struct LiveGuiListener {
    updates: usize,
}

impl SolutionListener for LiveGuiListener {
    fn report(&mut self, _report_type: ReportType, _solution: &SPSolution) {
        self.updates += 1;
    }
}

#[derive(Clone)]
pub struct NestingController {
    pub is_running: Arc<AtomicBool>,
    pub stop_flag: Arc<AtomicBool>,
    pub status: Arc<Mutex<String>>,
    pub result_items: Arc<Mutex<Option<Vec<CutItem>>>>,
}

impl NestingController {
    pub fn new() -> Self {
        Self {
            is_running: Arc::new(AtomicBool::new(false)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            status: Arc::new(Mutex::new("Готов к раскладке (Sparrow + Intel CAT L3)".to_string())),
            result_items: Arc::new(Mutex::new(None)),
        }
    }

    pub fn start_sparrow(&self, items: Vec<CutItem>, settings: AppSettings) {
        if self.is_running.load(Ordering::Relaxed) || items.is_empty() {
            return;
        }
        self.is_running.store(true, Ordering::Relaxed);
        self.stop_flag.store(false, Ordering::Relaxed);
        *self.result_items.lock().unwrap() = None;

        let ctrl = self.clone();
        thread::spawn(move || {
            let topo = detect_cpu_topology(settings.workers);
            let mut cat_applied = false;
            let mut mode_tag = String::new();

            if settings.intel_cat {
                match configure_l3_cat(true, &topo, 18) {
                    Ok(_) => {
                        cat_applied = true;
                        mode_tag = " [L3 CAT]".to_string();
                    }
                    Err(_) => {
                        mode_tag = " [Ядра]".to_string();
                    }
                }
                apply_process_affinity(&topo, true);
            }

            let strip_h = (settings.sheet_h_cm * 10.0).max(5.0);
            let spacing = settings.margin_mm.max(0.0);
            let simpl_tol = if settings.simplify_enabled { settings.simplify_tol_mm.max(0.0) } else { 0.0 };

            let rot_json = if settings.rot_step_deg == 0 {
                r#"{"mode": "fixed", "angle": 0}"#.to_string()
            } else if settings.rot_step_deg < 0 {
                r#"{"mode": "continuous"}"#.to_string()
            } else {
                format!(r#"{{"mode": "stepped", "step": {}}}"#, settings.rot_step_deg.max(1))
            };

            let mut items_json = String::new();
            let mut valid_indices = Vec::new();

            for (idx, obj) in items.iter().enumerate() {
                let Some(outer) = obj.paths.iter().filter(|p| p.len() >= 3).max_by(|a, b| a.len().cmp(&b.len())) else {
                    continue;
                };
                let mut pts = outer.clone();
                if pts.len() > 3 && (pts[0].x - pts.last().unwrap().x).abs() < 1e-4 && (pts[0].y - pts.last().unwrap().y).abs() < 1e-4 {
                    pts.pop();
                }
                if pts.len() < 3 {
                    continue;
                }
                if simpl_tol > 0.0 && pts.len() > 8 {
                    pts = simplify_closed_polygon(&pts, simpl_tol);
                }

                let mut pts_str = String::new();
                for (i, p) in pts.iter().enumerate() {
                    if i > 0 {
                        pts_str.push_str(", ");
                    }
                    pts_str.push_str(&format!("[{:.4}, {:.4}]", p.x, p.y));
                }

                if !valid_indices.is_empty() {
                    items_json.push_str(",\n");
                }
                items_json.push_str(&format!(
                    r#"    {{ "id": {}, "demand": 1, "shape": {{ "type": "simple_polygon", "data": [{}] }}, "orientation": {{ "rotation": {} }} }}"#,
                    valid_indices.len(),
                    pts_str,
                    rot_json
                ));
                valid_indices.push(idx);
            }

            if valid_indices.is_empty() {
                *ctrl.status.lock().unwrap() = "Ошибка: нет замкнутых контуров для раскладки".to_string();
                if cat_applied { let _ = configure_l3_cat(false, &topo, 18); }
                apply_process_affinity(&topo, false);
                ctrl.is_running.store(false, Ordering::Relaxed);
                return;
            }
            let in_memory_json = format!(
                "{{\n  \"name\": \"dgi_task\",\n  \"strip_height\": {:.4},\n  \"min_item_separation\": {:.4},\n  \"items\": [\n{}\n  ]\n}}",
                strip_h, spacing, items_json
            );

            *ctrl.status.lock().unwrap() = format!("Sparrow ({} физ. яд.{}): расчёт {} с...", topo.workers, mode_tag, settings.time_sec);

            let ext_instance: ExtSPInstance = match serde_json::from_str(&in_memory_json) {
                Ok(inst) => inst,
                Err(e) => {
                    *ctrl.status.lock().unwrap() = format!("Ошибка формата задачи: {}", e);
                    if cat_applied { let _ = configure_l3_cat(false, &topo, 18); }
                    apply_process_affinity(&topo, false);
                    ctrl.is_running.store(false, Ordering::Relaxed);
                    return;
                }
            };

            let mut config = DEFAULT_SPARROW_CONFIG;
            config.expl_cfg.separator_config.n_workers = topo.workers;
            config.cmpr_cfg.separator_config.n_workers = topo.workers;
            config.expl_cfg.time_limit = Duration::from_secs(settings.time_sec).mul_f32(DEFAULT_EXPLORE_TIME_RATIO);
            config.cmpr_cfg.time_limit = Duration::from_secs(settings.time_sec).mul_f32(DEFAULT_COMPRESS_TIME_RATIO);
            config.expl_cfg.max_conseq_failed_attempts = Some(DEFAULT_MAX_CONSEQ_FAILS_EXPL);
            config.cmpr_cfg.shrink_decay = ShrinkDecayStrategy::FailureBased(DEFAULT_FAIL_DECAY_RATIO_CMPR);

            let mut importer = Importer::new(config.cde_config, config.poly_simpl_tolerance, config.narrow_concavity_cutoff_ratio);
            if spacing > 0.0 {
                if let Ok(imp) = importer.with_min_item_separation(spacing as f32) {
                    importer = imp;
                }
            }

            let t_start = Instant::now();
            match jagua_rs::probs::spp::io::import_instance(&importer, &ext_instance) {
                Ok(instance) => {
                    let rng = Xoshiro256PlusPlus::seed_from_u64(rand::random());
                    let mut listener = LiveGuiListener { updates: 0 };
                    let mut terminator = GuiTerminator { stop_flag: ctrl.stop_flag.clone(), timeout: None };

                    match optimize(
                        instance,
                        rng,
                        &mut listener,
                        &mut terminator,
                        &config.expl_cfg,
                        &config.cmpr_cfg,
                        None,
                    ) {
                        Ok(solution) => {
                            let snap = solution.layout_snapshot();
                            let svg_doc = s_layout_to_svg(snap, 0, DRAW_OPTIONS, "dgi");
                            let svg_str = svg_doc.to_string();
                            let placements = extract_svg_placements(&svg_str);

                            let mut new_items = Vec::new();
                            let mut used = vec![false; items.len()];

                            for (v_idx, mat) in placements {
                                if let Some(&orig_idx) = valid_indices.get(v_idx) {
                                    let mut placed = apply_matrix_to_item(&items[orig_idx], mat);
                                    placed.name = format!("Sparrow #{} ({:.1}×{:.1} мм)", new_items.len() + 1, placed.w, placed.h);
                                    new_items.push(placed);
                                    used[orig_idx] = true;
                                }
                            }
                            for (idx, obj) in items.into_iter().enumerate() {
                                if !used[idx] {
                                    new_items.push(obj);
                                }
                            }

                            let placed_count = used.iter().filter(|&&u| u).count();
                            let b = get_total_bounds(&new_items);
                            let dens = (solution.density() * 100.0) as f64;
                            let elapsed = t_start.elapsed().as_secs_f64();
                            let rate = if elapsed > 0.0 { listener.updates as f64 / elapsed } else { 0.0 };
                            *ctrl.status.lock().unwrap() = format!(
                                "Sparrow{}: {}/{} дет. | {:.2} см | Плотн: {:.1}% | {:.0} шагов/с ({:.1} с)",
                                mode_tag, placed_count, valid_indices.len(), b.max_x / 10.0, dens, rate, elapsed
                            );
                            *ctrl.result_items.lock().unwrap() = Some(new_items);
                        }
                        Err(e) => {
                            *ctrl.status.lock().unwrap() = format!("Ошибка расчёта Sparrow: {}", e);
                        }
                    }
                }
                Err(e) => {
                    *ctrl.status.lock().unwrap() = format!("Ошибка импорта геометрии: {}", e);
                }
            }

            if cat_applied {
                let _ = configure_l3_cat(false, &topo, 18);
            }
            apply_process_affinity(&topo, false);
            ctrl.is_running.store(false, Ordering::Relaxed);
        });
    }
}

fn extract_svg_placements(svg_text: &str) -> Vec<(usize, [f64; 6])> {
    let mut res = Vec::new();
    let Ok(doc) = Document::parse(svg_text) else {
        return res;
    };

    for node in doc.descendants() {
        let tag = node.tag_name().name();
        if tag == "use" {
            let href_val = node
                .attributes()
                .find(|a| a.name().ends_with("href"))
                .map(|a| a.value());
            let Some(val) = href_val else { continue };
            let digits: String = val.chars().filter(|c| c.is_ascii_digit()).collect();
            let Ok(item_id) = digits.parse::<usize>() else { continue };

            let mut mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            if let Some(parent) = node.parent() {
                if let Some(ptr) = parent.attribute("transform") {
                    mat = mul_mat(mat, parse_transform_str(ptr));
                }
            }
            if let Some(tr) = node.attribute("transform") {
                mat = mul_mat(mat, parse_transform_str(tr));
            }
            res.push((item_id, mat));
        }
    }
    res
}

fn apply_matrix_to_item(src: &CutItem, m: [f64; 6]) -> CutItem {
    let mut copy = src.clone();
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);

    for poly in &mut copy.paths {
        for pt in poly {
            let nx = pt.x * m[0] + pt.y * m[2] + m[4];
            let ny = pt.x * m[1] + pt.y * m[3] + m[5];
            pt.x = nx;
            pt.y = ny;
            min_x = min_x.min(nx);
            min_y = min_y.min(ny);
            max_x = max_x.max(nx);
            max_y = max_y.max(ny);
        }
    }

    if min_x.is_finite() {
        for poly in &mut copy.paths {
            for pt in poly {
                pt.x -= min_x;
                pt.y -= min_y;
            }
        }
        copy.x = min_x;
        copy.y = min_y;
        copy.w = (max_x - min_x).max(0.0);
        copy.h = (max_y - min_y).max(0.0);
    }
    copy
}

fn parse_transform_str(tr: &str) -> [f64; 6] {
    let mut mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut pos = 0;
    while let Some(open) = tr[pos..].find('(') {
        let fn_key = tr[pos..pos + open].trim().split_whitespace().last().unwrap_or("").to_ascii_lowercase();
        let rest = &tr[pos + open + 1..];
        let Some(close) = rest.find(')') else { break };
        let nums: Vec<f64> = rest[..close]
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f64>().ok())
            .collect();
        match fn_key.as_str() {
            "matrix" if nums.len() >= 6 => {
                mat = mul_mat(mat, [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]]);
            }
            "translate" if !nums.is_empty() => {
                mat = mul_mat(mat, [1.0, 0.0, 0.0, 1.0, nums[0], *nums.get(1).unwrap_or(&0.0)]);
            }
            "scale" if !nums.is_empty() => {
                mat = mul_mat(mat, [nums[0], 0.0, 0.0, *nums.get(1).unwrap_or(&nums[0]), 0.0, 0.0]);
            }
            "rotate" if !nums.is_empty() => {
                let rad = nums[0] * PI / 180.0;
                let (c, s) = (rad.cos(), rad.sin());
                let (cx, cy) = (*nums.get(1).unwrap_or(&0.0), *nums.get(2).unwrap_or(&0.0));
                mat = mul_mat(mat, [c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy]);
            }
            _ => {}
        }
        pos += open + 1 + close + 1;
    }
    mat
}

fn mul_mat(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}
