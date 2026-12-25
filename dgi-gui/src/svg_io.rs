use crate::geometry::split_paths_into_items;
use crate::model::{get_total_bounds, CutItem, Pt};
use roxmltree::{Document, Node};
use std::f64::consts::PI;

pub fn export_items_to_svg(items: &[CutItem], _sheet_w_mm: f64, _sheet_h_mm: f64, flip_x: bool) -> String {
    let b = get_total_bounds(items);
    let mm_to_pt = 72.0 / 25.4;
    let out_w_pt = (b.obj_w * mm_to_pt).max(1.0);
    let out_h_pt = (b.obj_h * mm_to_pt).max(1.0);

    let mut svg = format!(
        "<?xml version=\"1.0\" standalone=\"no\"?>\n\
        <!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://w3.org\">\n\
        <svg stroke-width=\"0.501\" stroke-linejoin=\"bevel\" fill-rule=\"evenodd\" xmlns:xlink=\"http://w3.org\" xmlns=\"http://w3.org\" version=\"1.1\" overflow=\"visible\" width=\"{:.3}pt\" height=\"{:.3}pt\" viewBox=\"0 0 {:.3} {:.3}\">\n\
        <g id=\"Layer 1\">\n",
        out_w_pt, out_h_pt, out_w_pt, out_h_pt
    );

    for obj in items {
        for poly in &obj.paths {
            if poly.len() < 2 {
                continue;
            }
            let mut d_str = String::new();
            for (i, pt) in poly.iter().enumerate() {
                let raw_x_pt = ((obj.x + pt.x) - b.min_x) * mm_to_pt;
                let raw_y_pt = ((obj.y + pt.y) - b.min_y) * mm_to_pt;
                let sx = if flip_x { out_w_pt - raw_x_pt } else { raw_x_pt };
                let sy = out_h_pt - raw_y_pt;
                d_str.push_str(&format!("{}{:.3} {:.3} ", if i == 0 { "M " } else { "L " }, sx, sy));
            }
            let first = poly[0];
            let last = *poly.last().unwrap();
            let is_closed = poly.len() >= 3 && (first.x - last.x).abs() < 0.05 && (first.y - last.y).abs() < 0.05;
            if is_closed {
                d_str.push_str("Z");
                svg.push_str(&format!(
                    "  <path d=\"{}\" fill=\"#000000\" stroke=\"none\"/>\n",
                    d_str.trim()
                ));
            } else {
                svg.push_str(&format!(
                    "  <path d=\"{}\" fill=\"none\" stroke=\"#000000\" stroke-width=\"0.5\"/>\n",
                    d_str.trim()
                ));
            }
        }
    }
    svg.push_str("</g>\n</svg>\n");
    svg
}





pub fn parse_svg_to_items(svg_text: &str) -> Result<Vec<CutItem>, String> {
    let cleaned = sanitize_svg_xml(svg_text);
    let opt = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = Document::parse_with_options(&cleaned, opt)
        .map_err(|e| format!("Ошибка разбора XML/SVG: {}", e))?;
    let root = doc.root_element();

    let mut scale_x = 25.4 / 96.0;
    let mut scale_y = 25.4 / 96.0;
    let (mut vb_min_x, mut vb_min_y, mut vb_w, mut vb_h) = (0.0, 0.0, 0.0, 0.0);

    let phys_w = root.attribute("width").map(parse_svg_length_to_mm).unwrap_or(0.0);
    let phys_h = root.attribute("height").map(parse_svg_length_to_mm).unwrap_or(0.0);

    if let Some(vb) = root.attribute("viewBox") {
        let nums = extract_svg_numbers(vb);
        if nums.len() >= 4 {
            vb_min_x = nums[0];
            vb_min_y = nums[1];
            vb_w = nums[2];
            vb_h = nums[3];
        }
    }

    if phys_w > 0.0 && vb_w > 0.0 {
        scale_x = phys_w / vb_w;
    }
    if phys_h > 0.0 && vb_h > 0.0 {
        scale_y = phys_h / vb_h;
    } else if phys_w > 0.0 && vb_w > 0.0 {
        scale_y = scale_x;
    } else if phys_h > 0.0 && vb_h > 0.0 {
        scale_x = scale_y;
    }

    let mut all_paths: Vec<Vec<Pt>> = Vec::new();
    let mut max_scene_y = if vb_h > 0.0 { vb_h * scale_y } else { 0.0 };
    let identity = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

    collect_node_paths(
        root,
        identity,
        vb_min_x,
        vb_min_y,
        scale_x,
        scale_y,
        &mut max_scene_y,
        &mut all_paths,
    );

    if all_paths.is_empty() {
        return Ok(vec![]);
    }

    for poly in &mut all_paths {
        for pt in poly {
            pt.y = max_scene_y - pt.y;
        }
    }

    Ok(split_paths_into_items(&all_paths, 0.0, 0.0, true))
}


fn collect_node_paths(
    node: Node,
    parent_mat: [f64; 6],
    vb_min_x: f64,
    vb_min_y: f64,
    scale_x: f64,
    scale_y: f64,
    max_scene_y: &mut f64,
    out: &mut Vec<Vec<Pt>>,
) {
    if !node.is_element() {
        return;
    }
    let tag = node.tag_name().name().to_ascii_lowercase();
    if matches!(tag.as_str(), "defs" | "style" | "title" | "desc" | "metadata" | "clippath" | "mask") {
        return;
    }

    let mat = if let Some(tr) = node.attribute("transform") {
        mul_mat2d(parent_mat, parse_svg_transform(tr))
    } else {
        parent_mat
    };

    let raw_paths = extract_element_paths(&tag, node);
    for p in raw_paths {
        if p.len() < 2 {
            continue;
        }
        let mut mp = Vec::with_capacity(p.len());
        for pt in p {
            let tx = (pt.x * mat[0] + pt.y * mat[2] + mat[4] - vb_min_x) * scale_x;
            let ty = (pt.x * mat[1] + pt.y * mat[3] + mat[5] - vb_min_y) * scale_y;
            if ty > *max_scene_y {
                *max_scene_y = ty;
            }
            mp.push(Pt { x: tx, y: ty });
        }
        out.push(mp);
    }

    for child in node.children() {
        collect_node_paths(child, mat, vb_min_x, vb_min_y, scale_x, scale_y, max_scene_y, out);
    }
}
fn extract_element_paths(tag: &str, node: Node) -> Vec<Vec<Pt>> {
    let attr_f64 = |name: &str| -> f64 {
        node.attribute(name)
            .and_then(|v| extract_svg_numbers(v).into_iter().next())
            .unwrap_or(0.0)
    };

    match tag {
        "path" => node.attribute("d").map(parse_svg_path_full).unwrap_or_default(),
        "line" => vec![vec![
            Pt { x: attr_f64("x1"), y: attr_f64("y1") },
            Pt { x: attr_f64("x2"), y: attr_f64("y2") },
        ]],
        "rect" => {
            let (rx, ry, rw, rh) = (attr_f64("x"), attr_f64("y"), attr_f64("width"), attr_f64("height"));
            if rw > 0.0 && rh > 0.0 {
                vec![vec![
                    Pt { x: rx, y: ry },
                    Pt { x: rx + rw, y: ry },
                    Pt { x: rx + rw, y: ry + rh },
                    Pt { x: rx, y: ry + rh },
                    Pt { x: rx, y: ry },
                ]]
            } else {
                vec![]
            }
        }
        "circle" | "ellipse" => {
            let (cx, cy) = (attr_f64("cx"), attr_f64("cy"));
            let rx = if tag == "circle" { attr_f64("r") } else { attr_f64("rx") };
            let ry = if tag == "circle" { rx } else { attr_f64("ry") };
            if rx > 0.0 && ry > 0.0 {
                let mut poly = Vec::with_capacity(33);
                for i in 0..=32 {
                    let a = (i as f64 / 32.0) * 2.0 * PI;
                    poly.push(Pt { x: cx + a.cos() * rx, y: cy + a.sin() * ry });
                }
                vec![poly]
            } else {
                vec![]
            }
        }
        "polygon" | "polyline" => {
            if let Some(pts_str) = node.attribute("points") {
                let nums = extract_svg_numbers(pts_str);
                let mut poly = Vec::new();
                let mut i = 0;
                while i + 1 < nums.len() {
                    poly.push(Pt { x: nums[i], y: nums[i + 1] });
                    i += 2;
                }
                if tag == "polygon" && poly.len() >= 3 {
                    poly.push(poly[0]);
                }
                if poly.len() >= 2 { vec![poly] } else { vec![] }
            } else {
                vec![]
            }
        }
        _ => vec![],
    }
}

fn parse_svg_path_full(d: &str) -> Vec<Vec<Pt>> {
    let mut paths: Vec<Vec<Pt>> = Vec::new();
    let mut cur_poly: Vec<Pt> = Vec::new();
    let (mut cx, mut cy, mut sx, mut sy) = (0.0, 0.0, 0.0, 0.0);
    let (mut last_ctrl_x, mut last_ctrl_y) = (0.0, 0.0);
    let mut prev_cmd = '\0';

    let mut tokens: Vec<(char, String)> = Vec::new();
    let mut cur_cmd = '\0';
    let mut cur_buf = String::new();
    for ch in d.chars() {
        if matches!(ch.to_ascii_uppercase(), 'M' | 'L' | 'H' | 'V' | 'C' | 'S' | 'Q' | 'T' | 'A' | 'Z') {
            if cur_cmd != '\0' {
                tokens.push((cur_cmd, std::mem::take(&mut cur_buf)));
            }
            cur_cmd = ch;
        } else if cur_cmd != '\0' {
            cur_buf.push(ch);
        }
    }
    if cur_cmd != '\0' {
        tokens.push((cur_cmd, cur_buf));
    }

    for (cmd, arg_str) in tokens {
        let rel = cmd.is_ascii_lowercase();
        let c = cmd.to_ascii_uppercase();
        let nums = extract_svg_numbers(&arg_str);

        match c {
            'Z' => {
                if cur_poly.len() >= 2 {
                    let last = *cur_poly.last().unwrap();
                    if (last.x - sx).abs() > 0.0001 || (last.y - sy).abs() > 0.0001 {
                        cur_poly.push(Pt { x: sx, y: sy });
                    }
                    paths.push(std::mem::take(&mut cur_poly));
                } else {
                    cur_poly.clear();
                }
                cx = sx;
                cy = sy;
                last_ctrl_x = cx;
                last_ctrl_y = cy;
            }
            'M' => {
                let mut i = 0;
                while i + 1 < nums.len() {
                    let nx = if rel { cx + nums[i] } else { nums[i] };
                    let ny = if rel { cy + nums[i + 1] } else { nums[i + 1] };
                    if i == 0 {
                        if cur_poly.len() >= 2 {
                            paths.push(std::mem::take(&mut cur_poly));
                        }
                        cur_poly = vec![Pt { x: nx, y: ny }];
                        sx = nx;
                        sy = ny;
                    } else {
                        cur_poly.push(Pt { x: nx, y: ny });
                    }
                    cx = nx;
                    cy = ny;
                    i += 2;
                }
                last_ctrl_x = cx;
                last_ctrl_y = cy;
            }
            'L' => {
                let mut i = 0;
                while i + 1 < nums.len() {
                    cx = if rel { cx + nums[i] } else { nums[i] };
                    cy = if rel { cy + nums[i + 1] } else { nums[i + 1] };
                    cur_poly.push(Pt { x: cx, y: cy });
                    i += 2;
                }
                last_ctrl_x = cx;
                last_ctrl_y = cy;
            }
            'H' => {
                for v in &nums {
                    cx = if rel { cx + v } else { *v };
                    cur_poly.push(Pt { x: cx, y: cy });
                }
                last_ctrl_x = cx;
                last_ctrl_y = cy;
            }
            'V' => {
                for v in &nums {
                    cy = if rel { cy + v } else { *v };
                    cur_poly.push(Pt { x: cx, y: cy });
                }
                last_ctrl_x = cx;
                last_ctrl_y = cy;
            }
            'C' => {
                let mut i = 0;
                while i + 5 < nums.len() {
                    let (x1, y1) = (if rel { cx + nums[i] } else { nums[i] }, if rel { cy + nums[i + 1] } else { nums[i + 1] });
                    let (x2, y2) = (if rel { cx + nums[i + 2] } else { nums[i + 2] }, if rel { cy + nums[i + 3] } else { nums[i + 3] });
                    let (x3, y3) = (if rel { cx + nums[i + 4] } else { nums[i + 4] }, if rel { cy + nums[i + 5] } else { nums[i + 5] });
                    append_bezier(&mut cur_poly, cx, cy, x1, y1, x2, y2, x3, y3, 14);
                    cx = x3;
                    cy = y3;
                    last_ctrl_x = x2;
                    last_ctrl_y = y2;
                    i += 6;
                }
            }
            'S' => {
                let mut i = 0;
                while i + 3 < nums.len() {
                    let x1 = if prev_cmd == 'C' || prev_cmd == 'S' { 2.0 * cx - last_ctrl_x } else { cx };
                    let y1 = if prev_cmd == 'C' || prev_cmd == 'S' { 2.0 * cy - last_ctrl_y } else { cy };
                    let (x2, y2) = (if rel { cx + nums[i] } else { nums[i] }, if rel { cy + nums[i + 1] } else { nums[i + 1] });
                    let (x3, y3) = (if rel { cx + nums[i + 2] } else { nums[i + 2] }, if rel { cy + nums[i + 3] } else { nums[i + 3] });
                    append_bezier(&mut cur_poly, cx, cy, x1, y1, x2, y2, x3, y3, 14);
                    cx = x3;
                    cy = y3;
                    last_ctrl_x = x2;
                    last_ctrl_y = y2;
                    prev_cmd = 'S';
                    i += 4;
                }
            }
            'Q' => {
                let mut i = 0;
                while i + 3 < nums.len() {
                    let (x1, y1) = (if rel { cx + nums[i] } else { nums[i] }, if rel { cy + nums[i + 1] } else { nums[i + 1] });
                    let (x2, y2) = (if rel { cx + nums[i + 2] } else { nums[i + 2] }, if rel { cy + nums[i + 3] } else { nums[i + 3] });
                    append_bezier(
                        &mut cur_poly,
                        cx,
                        cy,
                        (cx + 2.0 * x1) / 3.0,
                        (cy + 2.0 * y1) / 3.0,
                        (x2 + 2.0 * x1) / 3.0,
                        (y2 + 2.0 * y1) / 3.0,
                        x2,
                        y2,
                        10,
                    );
                    cx = x2;
                    cy = y2;
                    last_ctrl_x = x1;
                    last_ctrl_y = y1;
                    i += 4;
                }
            }
            'T' => {
                let mut i = 0;
                while i + 1 < nums.len() {
                    let x1 = if prev_cmd == 'Q' || prev_cmd == 'T' { 2.0 * cx - last_ctrl_x } else { cx };
                    let y1 = if prev_cmd == 'Q' || prev_cmd == 'T' { 2.0 * cy - last_ctrl_y } else { cy };
                    let (x2, y2) = (if rel { cx + nums[i] } else { nums[i] }, if rel { cy + nums[i + 1] } else { nums[i + 1] });
                    append_bezier(
                        &mut cur_poly,
                        cx,
                        cy,
                        (cx + 2.0 * x1) / 3.0,
                        (cy + 2.0 * y1) / 3.0,
                        (x2 + 2.0 * x1) / 3.0,
                        (y2 + 2.0 * y1) / 3.0,
                        x2,
                        y2,
                        10,
                    );
                    cx = x2;
                    cy = y2;
                    last_ctrl_x = x1;
                    last_ctrl_y = y1;
                    prev_cmd = 'T';
                    i += 2;
                }
            }
            'A' => {
                let mut i = 0;
                while i + 6 < nums.len() {
                    let (rx, ry, rot) = (nums[i].abs(), nums[i + 1].abs(), nums[i + 2]);
                    let (large_arc, sweep) = (nums[i + 3] != 0.0, nums[i + 4] != 0.0);
                    let (ex, ey) = (if rel { cx + nums[i + 5] } else { nums[i + 5] }, if rel { cy + nums[i + 6] } else { nums[i + 6] });
                    append_svg_arc(&mut cur_poly, cx, cy, rx, ry, rot, large_arc, sweep, ex, ey, 16);
                    cx = ex;
                    cy = ey;
                    last_ctrl_x = cx;
                    last_ctrl_y = cy;
                    i += 7;
                }
            }
            _ => {}
        }
        prev_cmd = c;
    }

    if cur_poly.len() >= 2 {
        paths.push(cur_poly);
    }
    paths
}

pub fn append_bezier(poly: &mut Vec<Pt>, x0: f64, y0: f64, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64, steps: usize) {
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let u = 1.0 - t;
        poly.push(Pt {
            x: u * u * u * x0 + 3.0 * u * u * t * x1 + 3.0 * u * t * t * x2 + t * t * t * x3,
            y: u * u * u * y0 + 3.0 * u * u * t * y1 + 3.0 * u * t * t * y2 + t * t * t * y3,
        });
    }
}
fn append_svg_arc(poly: &mut Vec<Pt>, x1: f64, y1: f64, mut rx: f64, mut ry: f64, phi_deg: f64, fa: bool, fs: bool, x2: f64, y2: f64, segs: usize) {
    if rx <= 0.0001 || ry <= 0.0001 || ((x1 - x2).abs() < 0.0001 && (y1 - y2).abs() < 0.0001) {
        poly.push(Pt { x: x2, y: y2 });
        return;
    }
    let phi = phi_deg * PI / 180.0;
    let (c_phi, s_phi) = (phi.cos(), phi.sin());
    let (dx2, dy2) = ((x1 - x2) / 2.0, (y1 - y2) / 2.0);
    let x1p = c_phi * dx2 + s_phi * dy2;
    let y1p = -s_phi * dx2 + c_phi * dy2;
    let lam = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lam > 1.0 {
        let s_lam = lam.sqrt();
        rx *= s_lam;
        ry *= s_lam;
    }
    let num = ((rx * rx) * (ry * ry) - (rx * rx) * (y1p * y1p) - (ry * ry) * (x1p * x1p)).max(0.0);
    let den = ((rx * rx) * (y1p * y1p) + (ry * ry) * (x1p * x1p)).max(1e-6);
    let coef = (if fa == fs { -1.0 } else { 1.0 }) * (num / den).sqrt();
    let (cxp, cyp) = (coef * ((rx * y1p) / ry), coef * (-(ry * x1p) / rx));
    let cx = c_phi * cxp - s_phi * cyp + (x1 + x2) / 2.0;
    let cy = s_phi * cxp + c_phi * cyp + (y1 + y2) / 2.0;
    let (ux, uy) = ((x1p - cxp) / rx, (y1p - cyp) / ry);
    let (vx, vy) = ((-x1p - cxp) / rx, (-y1p - cyp) / ry);
    let theta1 = uy.atan2(ux);
    let mut d_theta = (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    if !fs && d_theta > 0.0 {
        d_theta -= 2.0 * PI;
    } else if fs && d_theta < 0.0 {
        d_theta += 2.0 * PI;
    }
    for i in 1..=segs {
        let ang = theta1 + d_theta * (i as f64 / segs as f64);
        let (px, py) = (rx * ang.cos(), ry * ang.sin());
        poly.push(Pt { x: c_phi * px - s_phi * py + cx, y: s_phi * px + c_phi * py + cy });
    }
}

fn extract_svg_numbers(s: &str) -> Vec<f64> {
    let mut nums = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() || b == b'-' || b == b'+' || b == b'.' {
            let start = i;
            if b == b'-' || b == b'+' {
                i += 1;
            }
            let mut has_dot = false;
            while i < bytes.len() {
                if bytes[i].is_ascii_digit() {
                    i += 1;
                } else if bytes[i] == b'.' && !has_dot {
                    has_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                i += 1;
                if i < bytes.len() && (bytes[i] == b'-' || bytes[i] == b'+') {
                    i += 1;
                }
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if let Ok(val) = s[start..i].parse::<f64>() {
                nums.push(val);
            }
        } else {
            i += 1;
        }
    }
    nums
}

fn parse_svg_length_to_mm(val_str: &str) -> f64 {
    let trimmed = val_str.trim();
    let num_end = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != '-' && c != '+' && c != 'e' && c != 'E')
        .unwrap_or(trimmed.len());
    let num: f64 = trimmed[..num_end].parse().unwrap_or(0.0);
    match trimmed[num_end..].trim().to_ascii_lowercase().as_str() {
        "mm" => num,
        "cm" => num * 10.0,
        "in" => num * 25.4,
        "pt" => num * 25.4 / 72.0,
        "pc" => num * 25.4 / 6.0,
        _ => num * 25.4 / 96.0,
    }
}

fn parse_svg_transform(tr: &str) -> [f64; 6] {
    let mut mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut pos = 0;
    while let Some(open) = tr[pos..].find('(') {
        let fn_name = tr[pos..pos + open].trim().to_ascii_lowercase();
        let fn_key = fn_name.split_whitespace().last().unwrap_or("");
        let rest = &tr[pos + open + 1..];
        let Some(close) = rest.find(')') else { break };
        let nums = extract_svg_numbers(&rest[..close]);
        match fn_key {
            "matrix" if nums.len() >= 6 => {
                mat = mul_mat2d(mat, [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]]);
            }
            "translate" if !nums.is_empty() => {
                mat = mul_mat2d(mat, [1.0, 0.0, 0.0, 1.0, nums[0], *nums.get(1).unwrap_or(&0.0)]);
            }
            "scale" if !nums.is_empty() => {
                mat = mul_mat2d(mat, [nums[0], 0.0, 0.0, *nums.get(1).unwrap_or(&nums[0]), 0.0, 0.0]);
            }
            "rotate" if !nums.is_empty() => {
                let rad = nums[0] * PI / 180.0;
                let (c, s) = (rad.cos(), rad.sin());
                let (cx, cy) = (*nums.get(1).unwrap_or(&0.0), *nums.get(2).unwrap_or(&0.0));
                mat = mul_mat2d(mat, [c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy]);
            }
            _ => {}
        }
        pos += open + 1 + close + 1;
    }
    mat
}

fn mul_mat2d(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

fn sanitize_svg_xml(raw: &str) -> String {
    let mut s = raw.trim_start_matches('\u{feff}').to_string();
    while let Some(start) = s.find("<!DOCTYPE") {
        if let Some(end_rel) = s[start..].find('>') {
            s.replace_range(start..=start + end_rel, "");
        } else {
            break;
        }
    }
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let rest = &s[i..];
            let is_entity = rest.starts_with("&amp;")
                || rest.starts_with("&lt;")
                || rest.starts_with("&gt;")
                || rest.starts_with("&quot;")
                || rest.starts_with("&apos;")
                || rest.starts_with("&#");
            if is_entity {
                out.push('&');
            } else {
                out.push_str("&amp;");
            }
        } else {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        i += 1;
    }
    out
}
