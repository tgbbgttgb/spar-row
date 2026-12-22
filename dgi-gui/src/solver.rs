use crate::intel_cat::{apply_process_affinity, configure_l3_cat, detect_cpu_topology};
use crate::model::{get_total_bounds, simplify_closed_polygon, AppSettings, CutItem};
use jagua_rs::entities::Instance;
use jagua_rs::geometry::primitives::Point;
use jagua_rs::geometry::Transformation;
use jagua_rs::io::import::Importer;
use jagua_rs::probs::spp::entities::SPSolution;
use jagua_rs::probs::spp::io::ext_repr::ExtSPInstance;
use rand::rngs::Xoshiro256PlusPlus;
use rand::SeedableRng;
use sparrow::config::{ShrinkDecayStrategy, DEFAULT_SPARROW_CONFIG};
use sparrow::consts::{
    DEFAULT_COMPRESS_TIME_RATIO, DEFAULT_EXPLORE_TIME_RATIO, DEFAULT_FAIL_DECAY_RATIO_CMPR,
    DEFAULT_MAX_CONSEQ_FAILS_EXPL,
};
use sparrow::optimizer::optimize;
use sparrow::util::listener::{ReportType, SolutionListener};
use sparrow::util::terminator::Terminator;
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
                        instance.clone(),
                        rng,
                        &mut listener,
                        &mut terminator,
                        &config.expl_cfg,
                        &config.cmpr_cfg,
                        None,
                    ) {
                        Ok(solution) => {
                            let snap = solution.layout_snapshot();
                            let mut new_items = Vec::new();
                            let mut used = vec![false; items.len()];

                            for (_pk, pi) in snap.placed_items.iter() {
                                let v_idx = pi.item_id;
                                if let Some(&orig_idx) = valid_indices.get(v_idx) {
                                    let item_def = instance.item(v_idx);
                                    let pre_t = item_def.pre_transform.compose();
                                    let place_t = pi.d_transf.compose();

                                    let mut placed = transform_item_via_jagua(&items[orig_idx], &pre_t, &place_t);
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

                            let b = get_total_bounds(&new_items);
                            let dens = (solution.density() * 100.0) as f64;
                            let elapsed = t_start.elapsed().as_secs_f64();
                            let rate = if elapsed > 0.0 { listener.updates as f64 / elapsed } else { 0.0 };
                            *ctrl.status.lock().unwrap() = format!(
                                "Sparrow{}: {} дет. | {:.2} см | Плотн: {:.1}% | {:.0} шагов/с ({:.1} с)",
                                mode_tag, snap.placed_items.len(), b.max_x / 10.0, dens, rate, elapsed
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

fn transform_item_via_jagua(
    src: &CutItem,
    pre_t: &Transformation,
    place_t: &Transformation,
) -> CutItem {
    let mut copy = src.clone();
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);

    for poly in &mut copy.paths {
        for pt in poly {
            let p1 = pre_t.transform_point(Point(pt.x as f32, pt.y as f32));
            let p2 = place_t.transform_point(p1);
            let nx = p2.0 as f64;
            let ny = p2.1 as f64;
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
