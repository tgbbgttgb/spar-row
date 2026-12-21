use crate::geometry::split_paths_into_items;
use crate::model::{get_total_bounds, CutItem, Pt};
use roxmltree::{Document, Node};
use std::f64::consts::PI;

pub fn export_items_to_svg(items: &[CutItem], sheet_w_mm: f64, sheet_h_mm: f64, flip_x: bool) -> String {
    let b = get_total_bounds(items);
    let out_w = sheet_w_mm.max(b.max_x).max(1.0);
    let out_h = sheet_h_mm.max(b.max_y).max(1.0);
    let rect_x = if flip_x { out_w - sheet_w_mm } else { 0.0 };

    let mut svg = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n\
        <svg xmlns=\"http://w3.org\" width=\"{:.3}mm\" height=\"{:.3}mm\" viewBox=\"0 0 {:.3} {:.3}\">\n\
          <rect x=\"{:.3}\" y=\"{:.3}\" width=\"{:.3}\" height=\"{:.3}\" fill=\"none\" stroke=\"#1E88E5\" stroke-width=\"0.2\" stroke-dasharray=\"2,2\"/>\n",
        out_w, out_h, out_w, out_h,
        rect_x, out_h - sheet_h_mm, sheet_w_mm, sheet_h_mm
    );

    for (idx, obj) in items.iter().enumerate() {
        let mut d_str = String::new();
        for poly in &obj.paths {
            if poly.len() < 2 {
                continue;
            }
            for (i, pt) in poly.iter().enumerate() {
                let raw_x = obj.x + pt.x;
                let raw_y = obj.y + pt.y;
                let sx = if flip_x { out_w - raw_x } else { raw_x };
                let sy = out_h - raw_y;
                d_str.push_str(&format!("{}{:.4} {:.4} ", if i == 0 { "M " } else { "L " }, sx, sy));
            }
            let first = poly[0];
            let last = *poly.last().unwrap();
            if poly.len() >= 3 && (first.x - last.x).abs() < 0.05 && (first.y - last.y).abs() < 0.05 {
                d_str.push_str("Z ");
            }
        }
        if !d_str.is_empty() {
            svg.push_str(&format!(
                "  <path id=\"part_{}\" d=\"{}\" fill=\"none\" fill-rule=\"evenodd\" stroke=\"#000000\" stroke-width=\"0.15\"/>\n",
                idx + 1,
                d_str.trim()
            ));
        }
    }
    svg.push_str("</svg>\n");
    svg
}

pub fn parse_svg_to_items(svg_text: &str) -> Result<Vec<CutItem>, String> {
    let doc = Document::parse(svg_text).map_err(|e| format!("Ошибка разбора XML/SVG: {}", e))?;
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
