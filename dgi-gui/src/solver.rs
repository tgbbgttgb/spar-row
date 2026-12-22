use crate::intel_cat::{apply_process_affinity, configure_l3_cat, detect_cpu_topology};
use crate::model::{get_total_bounds, simplify_closed_polygon, AppSettings, CutItem, Pt};
use jagua_rs::io::import::Importer;
use jagua_rs::io::svg::s_layout_to_svg;
use jagua_rs::probs::spp::entities::SPSolution;
use jagua_rs::probs::spp::io::ext_repr::ExtSPInstance;
use log::{LevelFilter, Metadata, Record};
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

static LAST_EVAL_RATE: OnceLock<Mutex<String>> = OnceLock::new();

struct SparrowLogCapture;

impl log::Log for SparrowLogCapture {
    fn enabled(&self, _metadata: &Metadata) -> bool {
        true
    }
    fn log(&self, record: &Record) {
        let msg = record.args().to_string();
        if let Some(idx) = msg.find("evals/s") {
            let prefix = msg[..idx].trim_end();
            let token = prefix.split_whitespace().last().unwrap_or("");
            if !token.is_empty() {
                if let Some(lock) = LAST_EVAL_RATE.get() {
                    *lock.lock().unwrap() = format!("{} evals/s", token);
                }
            }
        }
    }
    fn flush(&self) {}
}

fn init_sparrow_logger() {
    LAST_EVAL_RATE.get_or_init(|| {
        let _ = log::set_boxed_logger(Box::new(SparrowLogCapture));
        log::set_max_level(LevelFilter::Info);
        Mutex::new(String::new())
    });
}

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

struct SilentListener;
impl SolutionListener for SilentListener {
    fn report(&mut self, _report_type: ReportType, _solution: &SPSolution) {}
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
        init_sparrow_logger();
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
        if let Some(lock) = LAST_EVAL_RATE.get() {
            lock.lock().unwrap().clear();
        }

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
            let mut sent_polys: Vec<Vec<Pt>> = Vec::new();

            for (idx, obj) in items.iter().enumerate() {
                // Выбираем внешний контур по максимальной площади габарита, а не по количеству точек!
                let Some(outer) = obj
                    .paths
                    .iter()
                    .filter(|p| p.len() >= 3)
                    .max_by(|a, b| poly_bbox_area(a).total_cmp(&poly_bbox_area(b)))
                else {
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
                ensure_ccw(&mut pts);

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
                sent_polys.push(pts);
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
                    let mut listener = SilentListener;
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
                            let svg_str = s_layout_to_svg(snap, 0, DRAW_OPTIONS, "dgi").to_string();
                            let placed_polys = extract_placed_svg_polys(&svg_str);

                            let mut new_items = Vec::new();
                            let mut used = vec![false; items.len()];

                            for (v_idx, dst_poly) in placed_polys {
                                if let Some(&orig_idx) = valid_indices.get(v_idx) {
                                    let src_poly = &sent_polys[v_idx];
                                    let mat = solve_rigid_transform(src_poly, &dst_poly);
                                    let mut placed = apply_affine_to_item(&items[orig_idx], mat);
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
                            let rate_str = LAST_EVAL_RATE
                                .get()
                                .map(|m| m.lock().unwrap().clone())
                                .unwrap_or_default();
                            let rate_part = if rate_str.is_empty() {
                                format!("{:.1} с", elapsed)
                            } else {
                                format!("{} | {:.1} с", rate_str, elapsed)
                            };

                            *ctrl.status.lock().unwrap() = format!(
                                "Sparrow{}: {}/{} дет. | {:.2} см | Плотн: {:.1}% | {}",
                                mode_tag, placed_count, valid_indices.len(), b.max_x / 10.0, dens, rate_part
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
fn poly_bbox_area(poly: &[Pt]) -> f64 {
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in poly {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    if min_x.is_finite() {
        (max_x - min_x).max(0.0) * (max_y - min_y).max(0.0)
    } else {
        0.0
    }
}

fn ensure_ccw(pts: &mut [Pt]) {
    if pts.len() < 3 {
        return;
    }
    let mut area2 = 0.0;
    for i in 0..pts.len() {
        let j = (i + 1) % pts.len();
        area2 += pts[i].x * pts[j].y - pts[j].x * pts[i].y;
    }
    if area2 < 0.0 {
        pts.reverse();
    }
}

fn extract_placed_svg_polys(svg_text: &str) -> Vec<(usize, Vec<Pt>)> {
    let mut res = Vec::new();
    let Ok(doc) = Document::parse(svg_text) else {
        return res;
    };

    let mut defs_polys: std::collections::HashMap<String, Vec<Pt>> = std::collections::HashMap::new();
    for node in doc.descendants() {
        if node.tag_name().name() == "path" {
            if let (Some(id), Some(d)) = (node.attribute("id"), node.attribute("d")) {
                let pts = parse_simple_path_d(d);
                if pts.len() >= 3 {
                    defs_polys.insert(id.to_string(), pts);
                }
            }
        }
    }

    for node in doc.descendants() {
        if node.tag_name().name() == "use" {
            let href_val = node.attributes().find(|a| a.name().ends_with("href")).map(|a| a.value());
            let Some(val) = href_val else { continue };
            let key = val.trim_start_matches('#');
            let digits: String = key.chars().filter(|c| c.is_ascii_digit()).collect();
            let Ok(item_id) = digits.parse::<usize>() else { continue };

            if let Some(base_pts) = defs_polys.get(key) {
                let mut mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                let mut ancestors = Vec::new();
                let mut cur = node.parent();
                while let Some(p) = cur {
                    if let Some(tr) = p.attribute("transform") {
                        ancestors.push(parse_svg_tr(tr));
                    }
                    cur = p.parent();
                }
                for m in ancestors.into_iter().rev() {
                    mat = mul_m(mat, m);
                }
                if let Some(tr) = node.attribute("transform") {
                    mat = mul_m(mat, parse_svg_tr(tr));
                }
                let transformed: Vec<Pt> = base_pts
                    .iter()
                    .map(|p| Pt {
                        x: p.x * mat[0] + p.y * mat[2] + mat[4],
                        y: p.x * mat[1] + p.y * mat[3] + mat[5],
                    })
                    .collect();
                res.push((item_id, transformed));
            }
        }
    }
    res
}

fn parse_simple_path_d(d: &str) -> Vec<Pt> {
    let mut pts = Vec::new();
    let nums: Vec<f64> = d
        .split(|c: char| !c.is_ascii_digit() && c != '.' && c != '-' && c != '+' && c != 'e' && c != 'E')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f64>().ok())
        .collect();
    let mut i = 0;
    while i + 1 < nums.len() {
        pts.push(Pt { x: nums[i], y: nums[i + 1] });
        i += 2;
    }
    pts
}

fn solve_rigid_transform(src: &[Pt], dst: &[Pt]) -> [f64; 6] {
    let n = src.len().min(dst.len());
    if n < 2 {
        return [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    }
    let (mut sx, mut sy, mut dx, mut dy) = (0.0, 0.0, 0.0, 0.0);
    for i in 0..n {
        sx += src[i].x;
        sy += src[i].y;
        dx += dst[i].x;
        dy += dst[i].y;
    }
    sx /= n as f64;
    sy /= n as f64;
    dx /= n as f64;
    dy /= n as f64;

    let (mut num_c, mut num_s) = (0.0, 0.0);
    for i in 0..n {
        let (ax, ay) = (src[i].x - sx, src[i].y - sy);
        let (bx, by) = (dst[i].x - dx, dst[i].y - dy);
        num_c += ax * bx + ay * by;
        num_s += ax * by - ay * bx;
    }
    let norm = (num_c * num_c + num_s * num_s).sqrt();
    let (c, s) = if norm > 1e-9 { (num_c / norm, num_s / norm) } else { (1.0, 0.0) };
    let tx = dx - (c * sx - s * sy);
    let ty = dy - (s * sx + c * sy);
    [c, s, -s, c, tx, ty]
}

fn apply_affine_to_item(src: &CutItem, m: [f64; 6]) -> CutItem {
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

fn parse_svg_tr(tr: &str) -> [f64; 6] {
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
            "matrix" if nums.len() >= 6 => mat = mul_m(mat, [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]]),
            "translate" if !nums.is_empty() => mat = mul_m(mat, [1.0, 0.0, 0.0, 1.0, nums[0], *nums.get(1).unwrap_or(&0.0)]),
            "scale" if !nums.is_empty() => mat = mul_m(mat, [nums[0], 0.0, 0.0, *nums.get(1).unwrap_or(&nums[0]), 0.0, 0.0]),
            "rotate" if !nums.is_empty() => {
                let rad = nums[0] * std::f64::consts::PI / 180.0;
                let (c, s) = (rad.cos(), rad.sin());
                let (cx, cy) = (*nums.get(1).unwrap_or(&0.0), *nums.get(2).unwrap_or(&0.0));
                mat = mul_m(mat, [c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy]);
            }
            _ => {}
        }
        pos += open + 1 + close + 1;
    }
    mat
}

fn mul_m(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}
