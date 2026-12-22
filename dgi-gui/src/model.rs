use std::f64::consts::PI;
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Debug)]
pub struct CutItem {
    pub paths: Vec<Vec<Pt>>,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub name: String,
}

#[derive(Clone, Copy, Debug)]
pub struct TotalBounds {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
    pub obj_w: f64,
    pub obj_h: f64,
}

#[derive(Clone, Debug)]
pub struct AppSettings {
    pub sheet_w_cm: f64,
    pub sheet_h_cm: f64,
    pub margin_mm: f64,
    pub rot_step_deg: i32,
    pub workers: usize,
    pub time_sec: u64,
    pub intel_cat: bool,
    pub simplify_enabled: bool,
    pub simplify_tol_mm: f64,

    pub com_port: String,
    pub baud_rate: u32,
    pub data_bits: u8,
    pub stop_bits: u8,
    pub parity: String,
    pub flow_control: String,

    pub software_offset: bool,
    pub offset_mm: f64,
    pub overcut_mm: f64,
    pub hpgl_scale: f64,
    pub flip_x: bool,
    pub plt_name: String,

    pub buf_svg: bool,
    pub buf_scale_x: f64,
    pub buf_scale_y: f64,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            sheet_w_cm: 20.0,
            sheet_h_cm: 4.0,
            margin_mm: 0.5,
            rot_step_deg: 15,
            workers: 13,
            time_sec: 15,
            intel_cat: true,
            simplify_enabled: true,
            simplify_tol_mm: 0.15,

            com_port: "COM1".to_string(),
            baud_rate: 9600,
            data_bits: 8,
            stop_bits: 1,
            parity: "None".to_string(),
            flow_control: "RTS/CTS".to_string(),

            software_offset: false,
            offset_mm: 0.30,
            overcut_mm: 0.20,
            hpgl_scale: 40.0,
            flip_x: true,
            plt_name: "rasklad_dgi.plt".to_string(),

            buf_svg: true,
            buf_scale_x: 100.0,
            buf_scale_y: 100.0,
        }
    }
}

impl AppSettings {
    pub fn load_ini(path: &Path) -> Self {
        let mut s = Self::default();
        let Ok(content) = fs::read_to_string(path) else {
            return s;
        };
        let mut section = String::new();
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].to_string();
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                match (section.as_str(), key) {
                    ("Nesting", "SheetW") => if let Ok(n) = val.parse() { s.sheet_w_cm = n; },
                    ("Nesting", "SheetH") => if let Ok(n) = val.parse() { s.sheet_h_cm = n; },
                    ("Nesting", "Margin") => if let Ok(n) = val.parse() { s.margin_mm = n; },
                    ("Nesting", "RotStep") => if let Ok(n) = val.parse() { s.rot_step_deg = n; },
                    ("Nesting", "CpuThreads") => if let Ok(n) = val.parse() { s.workers = n; },
                    ("Nesting", "CpuTime") => if let Ok(n) = val.parse() { s.time_sec = n; },
                    ("Nesting", "IntelCat") => s.intel_cat = val == "1",
                    ("Nesting", "SimplifyEnabled") => s.simplify_enabled = val == "1",
                    ("Nesting", "SimplifyTol") => if let Ok(n) = val.parse() { s.simplify_tol_mm = n; },
                    ("COM", "Port") => s.com_port = val.to_string(),
                    ("COM", "Baud") => if let Ok(n) = val.parse() { s.baud_rate = n; },
                    ("COM", "DataBits") => if let Ok(n) = val.parse() { s.data_bits = n; },
                    ("COM", "StopBits") => if let Ok(n) = val.parse() { s.stop_bits = n; },
                    ("COM", "Parity") => s.parity = val.to_string(),
                    ("COM", "Flow") => s.flow_control = val.to_string(),

                    ("Plotter", "SoftwareOffset") => s.software_offset = val == "1",
                    ("Plotter", "Offset") => if let Ok(n) = val.parse() { s.offset_mm = n; },
                    ("Plotter", "Overcut") => if let Ok(n) = val.parse() { s.overcut_mm = n; },
                    ("Plotter", "Scale") => if let Ok(n) = val.parse() { s.hpgl_scale = n; },
                    ("Plotter", "FlipX") => s.flip_x = val == "1",
                    ("Plotter", "PltName") => s.plt_name = val.to_string(),
                    ("Plotter", "BufSvg") => s.buf_svg = val == "1",
                    ("Plotter", "BufScaleX") => if let Ok(n) = val.parse() { s.buf_scale_x = n; },
                    ("Plotter", "BufScaleY") => if let Ok(n) = val.parse() { s.buf_scale_y = n; },
                    _ => {}
                }
            }
        }
        s
    }

    pub fn save_ini(&self, path: &Path) -> std::io::Result<()> {
        let ini = format!(
            "[Nesting]\r\n\
            SheetW={}\r\n\
            SheetH={}\r\n\
            Margin={}\r\n\
            RotStep={}\r\n\
            CpuThreads={}\r\n\
            CpuTime={}\r\n\
            IntelCat={}\r\n\
            SimplifyEnabled={}\r\n\
            SimplifyTol={}\r\n\r\n\
            [COM]\r\n\
            Port={}\r\n\
            Baud={}\r\n\
            DataBits={}\r\n\
            StopBits={}\r\n\
            Parity={}\r\n\
            Flow={}\r\n\r\n\
            [Plotter]\r\n\
            SoftwareOffset={}\r\n\
            Offset={}\r\n\
            Overcut={}\r\n\
            Scale={}\r\n\
            FlipX={}\r\n\
            PltName={}\r\n\
            BufSvg={}\r\n\
            BufScaleX={}\r\n\
            BufScaleY={}\r\n",
            self.sheet_w_cm,
            self.sheet_h_cm,
            self.margin_mm,
            self.rot_step_deg,
            self.workers,
            self.time_sec,
            if self.intel_cat { 1 } else { 0 },
            if self.simplify_enabled { 1 } else { 0 },
            self.simplify_tol_mm,
            self.com_port,
            self.baud_rate,
            self.data_bits,
            self.stop_bits,
            self.parity,
            self.flow_control,
            if self.software_offset { 1 } else { 0 },
            self.offset_mm,
            self.overcut_mm,
            self.hpgl_scale,
            if self.flip_x { 1 } else { 0 },
            self.plt_name,
            if self.buf_svg { 1 } else { 0 },
            self.buf_scale_x,
            self.buf_scale_y
        );
        fs::write(path, ini)
    }
}

pub fn normalize_paths_to_mm(mut paths: Vec<Vec<Pt>>) -> CutItem {
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for poly in &paths {
        for pt in poly {
            min_x = min_x.min(pt.x);
            min_y = min_y.min(pt.y);
            max_x = max_x.max(pt.x);
            max_y = max_y.max(pt.y);
        }
    }
    if !min_x.is_finite() {
        return CutItem { paths: vec![], x: 0.0, y: 0.0, w: 0.0, h: 0.0, name: String::new() };
    }
    for poly in &mut paths {
        for pt in poly {
            pt.x -= min_x;
            pt.y -= min_y;
        }
    }
    CutItem {
        paths,
        x: 0.0,
        y: 0.0,
        w: (max_x - min_x).max(0.0),
        h: (max_y - min_y).max(0.0),
        name: String::new(),
    }
}
pub fn rotate_item_copy(src: &CutItem, deg: f64) -> CutItem {
    let mut copy = src.clone();
    if deg.abs() < 1e-9 {
        return copy;
    }
    let rad = deg * PI / 180.0;
    let (c, s) = (rad.cos(), rad.sin());
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);

    for poly in &mut copy.paths {
        for pt in poly {
            let nx = pt.x * c - pt.y * s;
            let ny = pt.x * s + pt.y * c;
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
        copy.w = (max_x - min_x).max(0.0);
        copy.h = (max_y - min_y).max(0.0);
    }
    copy
}

pub fn apply_default_orientation(mut obj: CutItem) -> CutItem {
    for poly in &mut obj.paths {
        for pt in poly {
            pt.x = obj.w - pt.x;
        }
    }
    rotate_item_copy(&obj, 180.0)
}

pub fn transform_item_by_sparrow(src: &CutItem, dx: f64, dy: f64, rot_rad: f64) -> CutItem {
    let mut copy = src.clone();
    let (c, s) = (rot_rad.cos(), rot_rad.sin());
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);

    // Поворачиваем и сдвигаем в точные мировые координаты, вычисленные Sparrow
    for poly in &mut copy.paths {
        for pt in poly {
            let nx = pt.x * c - pt.y * s + dx;
            let ny = pt.x * s + pt.y * c + dy;
            pt.x = nx;
            pt.y = ny;
            min_x = min_x.min(nx);
            min_y = min_y.min(ny);
            max_x = max_x.max(nx);
            max_y = max_y.max(ny);
        }
    }

    // Приводим локальные координаты детали к её реальному левому-нижнему углу (min_x, min_y),
    // сохраняя абсолютную позицию (copy.x + pt.x == nx) на 100% идентичной сетке Sparrow!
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

pub fn get_total_bounds(items: &[CutItem]) -> TotalBounds {
    if items.is_empty() {
        return TotalBounds { min_x: 0.0, min_y: 0.0, max_x: 0.0, max_y: 0.0, obj_w: 0.0, obj_h: 0.0 };
    }
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for obj in items {
        min_x = min_x.min(obj.x);
        min_y = min_y.min(obj.y);
        max_x = max_x.max(obj.x + obj.w);
        max_y = max_y.max(obj.y + obj.h);
    }
    TotalBounds {
        min_x,
        min_y,
        max_x,
        max_y,
        obj_w: (max_x - min_x).max(0.0),
        obj_h: (max_y - min_y).max(0.0),
    }
}

pub fn simplify_closed_polygon(pts: &[Pt], tol: f64) -> Vec<Pt> {
    let n = pts.len();
    if n <= 6 || tol <= 0.0 {
        return pts.to_vec();
    }
    let (mut idx1, mut idx2, mut max_d2) = (0usize, 1usize, -1.0f64);
    for i in 0..n {
        for j in (i + 1)..n {
            let dx = pts[j].x - pts[i].x;
            let dy = pts[j].y - pts[i].y;
            let d2 = dx * dx + dy * dy;
            if d2 > max_d2 {
                max_d2 = d2;
                idx1 = i;
                idx2 = j;
            }
        }
    }
    let chain1: Vec<Pt> = pts[idx1..=idx2].to_vec();
    let mut chain2: Vec<Pt> = pts[idx2..n].to_vec();
    chain2.extend_from_slice(&pts[0..=idx1]);

    let s1 = douglas_peucker_open(&chain1, tol);
    let s2 = douglas_peucker_open(&chain2, tol);

    let mut res = Vec::with_capacity(s1.len() + s2.len());
    if s1.len() > 1 {
        res.extend_from_slice(&s1[..s1.len() - 1]);
    }
    if s2.len() > 1 {
        res.extend_from_slice(&s2[..s2.len() - 1]);
    }
    if res.len() >= 4 { res } else { pts.to_vec() }
}

fn douglas_peucker_open(pts: &[Pt], tol: f64) -> Vec<Pt> {
    let n = pts.len();
    if n <= 2 {
        return pts.to_vec();
    }
    let (p_start, p_end) = (pts[0], pts[n - 1]);
    let (dx, dy) = (p_end.x - p_start.x, p_end.y - p_start.y);
    let len_sq = dx * dx + dy * dy;

    let (mut max_d2, mut max_idx) = (-1.0f64, 0usize);
    for (i, p) in pts.iter().enumerate().take(n - 1).skip(1) {
        let d2 = if len_sq <= 1e-7 {
            (p.x - p_start.x).powi(2) + (p.y - p_start.y).powi(2)
        } else {
            let t = (((p.x - p_start.x) * dx + (p.y - p_start.y) * dy) / len_sq).clamp(0.0, 1.0);
            let px = p_start.x + t * dx;
            let py = p_start.y + t * dy;
            (p.x - px).powi(2) + (p.y - py).powi(2)
        };
        if d2 > max_d2 {
            max_d2 = d2;
            max_idx = i;
        }
    }

    if max_d2 > tol * tol && max_idx > 0 {
        let mut out = douglas_peucker_open(&pts[0..=max_idx], tol);
        out.pop();
        out.extend(douglas_peucker_open(&pts[max_idx..n], tol));
        out
    } else {
        vec![p_start, p_end]
    }
}
