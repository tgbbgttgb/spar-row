use crate::model::{apply_default_orientation, CutItem, Pt};

pub fn merge_connected_polylines(paths: &[Vec<Pt>], tol: f64) -> Vec<Vec<Pt>> {
    let mut segs: Vec<Vec<Pt>> = paths.iter().filter(|p| p.len() >= 2).cloned().collect();
    if segs.len() <= 1 {
        return segs;
    }

    let mut merged = true;
    while merged {
        merged = false;
        let mut i = 0;
        while i < segs.len() {
            let p1_start = segs[i][0];
            let p1_end = *segs[i].last().unwrap();
            if (p1_start.x - p1_end.x).abs() <= tol
                && (p1_start.y - p1_end.y).abs() <= tol
                && segs[i].len() >= 4
            {
                i += 1;
                continue;
            }

            let mut j = i + 1;
            while j < segs.len() {
                let p2_start = segs[j][0];
                let p2_end = *segs[j].last().unwrap();

                if (p1_end.x - p2_start.x).abs() <= tol && (p1_end.y - p2_start.y).abs() <= tol {
                    let tail: Vec<Pt> = segs[j].iter().skip(1).copied().collect();
                    segs[i].extend(tail);
                    segs.remove(j);
                    merged = true;
                    break;
                }
                if (p1_end.x - p2_end.x).abs() <= tol && (p1_end.y - p2_end.y).abs() <= tol {
                    let rev_tail: Vec<Pt> = segs[j].iter().rev().skip(1).copied().collect();
                    segs[i].extend(rev_tail);
                    segs.remove(j);
                    merged = true;
                    break;
                }
                if (p1_start.x - p2_end.x).abs() <= tol && (p1_start.y - p2_end.y).abs() <= tol {
                    let mut new_s = segs[j].clone();
                    new_s.extend(segs[i].iter().skip(1).copied());
                    segs[i] = new_s;
                    segs.remove(j);
                    merged = true;
                    break;
                }
                if (p1_start.x - p2_start.x).abs() <= tol && (p1_start.y - p2_start.y).abs() <= tol {
                    let mut new_s: Vec<Pt> = segs[j].iter().rev().copied().collect();
                    new_s.extend(segs[i].iter().skip(1).copied());
                    segs[i] = new_s;
                    segs.remove(j);
                    merged = true;
                    break;
                }
                j += 1;
            }
            if merged {
                break;
            }
            i += 1;
        }
    }
    segs
}

pub fn split_paths_into_items(paths: &[Vec<Pt>], base_x: f64, base_y: f64, default_orient: bool) -> Vec<CutItem> {
    let merged = merge_connected_polylines(paths, 0.25);
    if merged.is_empty() {
        return vec![];
    }

    struct SubBound {
        poly: Vec<Pt>,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
        area: f64,
    }

    let mut sub_bounds = Vec::with_capacity(merged.len());
    for poly in merged {
        let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
        let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for pt in &poly {
            min_x = min_x.min(pt.x);
            min_y = min_y.min(pt.y);
            max_x = max_x.max(pt.x);
            max_y = max_y.max(pt.y);
        }
        let area = (max_x - min_x).max(0.0) * (max_y - min_y).max(0.0);
        sub_bounds.push(SubBound { poly, min_x, min_y, max_x, max_y, area });
    }

    let mut parent_idx = vec![None; sub_bounds.len()];
    for i in 0..sub_bounds.len() {
        let mut best_parent = None;
        let mut best_area = f64::INFINITY;
        for j in 0..sub_bounds.len() {
            if i != j
                && sub_bounds[j].area > sub_bounds[i].area
                && sub_bounds[i].min_x >= sub_bounds[j].min_x - 0.1
                && sub_bounds[i].max_x <= sub_bounds[j].max_x + 0.1
                && sub_bounds[i].min_y >= sub_bounds[j].min_y - 0.1
                && sub_bounds[i].max_y <= sub_bounds[j].max_y + 0.1
                && sub_bounds[j].area < best_area
            {
                best_area = sub_bounds[j].area;
                best_parent = Some(j);
            }
        }
        parent_idx[i] = best_parent;
    }
    let mut res = Vec::new();
    for (i, sb) in sub_bounds.iter().enumerate() {
        if parent_idx[i].is_some() {
            continue;
        }
        let mut group_polys = vec![sb.poly.clone()];
        let (g_min_x, g_min_y, g_max_x, g_max_y) = (sb.min_x, sb.min_y, sb.max_x, sb.max_y);
        for (k, p_idx) in parent_idx.iter().enumerate() {
            if *p_idx == Some(i) {
                group_polys.push(sub_bounds[k].poly.clone());
            }
        }
        let mut norm_polys = Vec::with_capacity(group_polys.len());
        for p in group_polys {
            let np: Vec<Pt> = p.into_iter().map(|pt| Pt { x: pt.x - g_min_x, y: pt.y - g_min_y }).collect();
            norm_polys.push(np);
        }
        let part_w = g_max_x - g_min_x;
        let part_h = g_max_y - g_min_y;
        if part_w > 0.05 || part_h > 0.05 {
            let mut obj = CutItem {
                paths: norm_polys,
                x: ((base_x + g_min_x) * 100.0).round() / 100.0,
                y: ((base_y + g_min_y) * 100.0).round() / 100.0,
                w: part_w,
                h: part_h,
                name: format!("Деталь #{} ({:.1}×{:.1} мм)", res.len() + 1, part_w, part_h),
            };
            if default_orient {
                obj = apply_default_orientation(obj);
            }
            res.push(obj);
        }
    }
    res
}

pub fn generate_hpgl(items: &[CutItem], scale: f64, offset_mm: f64, overcut_mm: f64, flip_x: bool) -> String {
    if items.is_empty() {
        return "IN;".to_string();
    }
    let b = crate::model::get_total_bounds(items);
    let max_x = b.max_x;
    let mut out = String::from("IN;SP1;");

    for obj in items {
        for poly in &obj.paths {
            if poly.len() < 2 {
                continue;
            }
            let mut work = poly.clone();
            if offset_mm.abs() > 1e-5 && work.len() >= 3 {
                work = offset_closed_polygon(&work, offset_mm);
            }
            if overcut_mm > 1e-5 && work.len() >= 3 {
                let first = work[0];
                let last = *work.last().unwrap();
                if (first.x - last.x).abs() < 0.05 && (first.y - last.y).abs() < 0.05 {
                    let dx = work[1].x - first.x;
                    let dy = work[1].y - first.y;
                    let len = (dx * dx + dy * dy).sqrt();
                    if len > 1e-5 {
                        let k = (overcut_mm / len).min(1.0);
                        work.push(crate::model::Pt {
                            x: first.x + dx * k,
                            y: first.y + dy * k,
                        });
                    }
                }
            }

            let map_x = |pt_x: f64| -> i64 {
                let wx = obj.x + pt_x;
                let fx = if flip_x { (max_x - wx).max(0.0) } else { wx };
                (fx * scale).round() as i64
            };
            let map_y = |pt_y: f64| -> i64 {
                ((obj.y + pt_y) * scale).round() as i64
            };

            out.push_str(&format!("PU{},{};", map_x(work[0].x), map_y(work[0].y)));
            out.push_str("PD");
            for (i, pt) in work.iter().skip(1).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&format!("{},{}", map_x(pt.x), map_y(pt.y)));
            }
            out.push(';');
        }
    }
    out.push_str("PU0,0;");
    out
}


fn apply_overcut(poly: &[Pt], overcut_mm: f64) -> Vec<Pt> {
    let first = poly[0];
    let last = *poly.last().unwrap();
    if (first.x - last.x).abs() > 0.05 || (first.y - last.y).abs() > 0.05 {
        return poly.to_vec();
    }
    let mut res = poly.to_vec();
    let mut rem = overcut_mm;
    let mut idx = 0;
    while rem > 0.0 && idx + 1 < poly.len() {
        let (p1, p2) = (poly[idx], poly[idx + 1]);
        let (dx, dy) = (p2.x - p1.x, p2.y - p1.y);
        let seg_len = (dx * dx + dy * dy).sqrt();
        if seg_len <= 0.0001 {
            idx += 1;
            continue;
        }
        if seg_len >= rem {
            let t = rem / seg_len;
            res.push(Pt { x: p1.x + dx * t, y: p1.y + dy * t });
            break;
        }
        res.push(p2);
        rem -= seg_len;
        idx += 1;
    }
    res
}

fn apply_knife_offset(poly: &[Pt], r: f64) -> Vec<Pt> {
    let mut res = Vec::new();
    let (dx0, dy0) = (poly[1].x - poly[0].x, poly[1].y - poly[0].y);
    let len0 = (dx0 * dx0 + dy0 * dy0).sqrt();
    if len0 > 0.0001 {
        res.push(Pt { x: poly[0].x - (dx0 / len0) * r, y: poly[0].y - (dy0 / len0) * r });
    }
    for i in 0..poly.len() - 1 {
        let (p1, p2) = (poly[i], poly[i + 1]);
        let (dx, dy) = (p2.x - p1.x, p2.y - p1.y);
        let seg_len = (dx * dx + dy * dy).sqrt();
        if seg_len < 0.0001 {
            continue;
        }
        let (ux, uy) = (dx / seg_len, dy / seg_len);
        res.push(Pt { x: p1.x + ux * r, y: p1.y + uy * r });
        res.push(Pt { x: p2.x + ux * r, y: p2.y + uy * r });
    }
    if res.len() >= 2 { res } else { poly.to_vec() }
}
fn offset_closed_polygon(poly: &[crate::model::Pt], offset_mm: f64) -> Vec<crate::model::Pt> {
    let mut pts = poly.to_vec();
    let is_closed = pts.len() >= 3
        && (pts[0].x - pts.last().unwrap().x).abs() < 0.05
        && (pts[0].y - pts.last().unwrap().y).abs() < 0.05;
    if is_closed {
        pts.pop();
    }
    let n = pts.len();
    if n < 3 {
        return poly.to_vec();
    }

    let mut area2 = 0.0;
    for i in 0..n {
        let j = (i + 1) % n;
        area2 += pts[i].x * pts[j].y - pts[j].x * pts[i].y;
    }
    let sign = if area2 >= 0.0 { 1.0 } else { -1.0 };

    let mut out = Vec::with_capacity(n + 1);
    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let curr = pts[i];
        let next = pts[(i + 1) % n];

        let (dx1, dy1) = (curr.x - prev.x, curr.y - prev.y);
        let len1 = (dx1 * dx1 + dy1 * dy1).sqrt().max(1e-9);
        let (nx1, ny1) = (sign * dy1 / len1, -sign * dx1 / len1);

        let (dx2, dy2) = (next.x - curr.x, next.y - curr.y);
        let len2 = (dx2 * dx2 + dy2 * dy2).sqrt().max(1e-9);
        let (nx2, ny2) = (sign * dy2 / len2, -sign * dx2 / len2);

        let (mut bx, mut by) = (nx1 + nx2, ny1 + ny2);
        let blen = (bx * bx + by * by).sqrt();
        if blen > 1e-6 {
            bx /= blen;
            by /= blen;
            let dot = (bx * nx1 + by * ny1).max(0.25);
            let dist = (offset_mm / dot).clamp(-offset_mm.abs() * 4.0, offset_mm.abs() * 4.0);
            out.push(crate::model::Pt {
                x: curr.x + bx * dist,
                y: curr.y + by * dist,
            });
        } else {
            out.push(crate::model::Pt {
                x: curr.x + nx1 * offset_mm,
                y: curr.y + ny1 * offset_mm,
            });
        }
    }
    if is_closed && !out.is_empty() {
        out.push(out[0]);
    }
    out
}
