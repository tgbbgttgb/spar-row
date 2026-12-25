use crate::model::{get_total_bounds, CutItem, Pt};
use std::ptr;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CloseEnhMetaFile, CreateEnhMetaFileW, CreatePen, DeleteEnhMetaFile, DeleteObject, GetDC,
    GetDeviceCaps, GetEnhMetaFileBits, GetStockObject, Polygon, Polyline, ReleaseDC, SelectObject,
    SetMapMode, SetViewportExtEx, SetWindowExtEx, ENHMETAHEADER, HENHMETAFILE, LOGPIXELSX,
    LOGPIXELSY, MM_ANISOTROPIC, NULL_BRUSH, PS_SOLID,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND};

const CF_ENHMETAFILE_ID: u32 = 14;

pub fn read_emf_from_clipboard(bezier_steps: usize) -> Result<Vec<Vec<Pt>>, String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_ENHMETAFILE_ID).is_err() {
            return Err("В буфере обмена нет векторного рисунка (EMF). Скопируйте объект в CorelDRAW или Xara.".to_string());
        }
        if OpenClipboard(HWND::default()).is_err() {
            return Err("Не удалось открыть буфер обмена Windows.".to_string());
        }
        let res = read_emf_inner(bezier_steps);
        let _ = CloseClipboard();
        res
    }
}

unsafe fn read_emf_inner(bezier_steps: usize) -> Result<Vec<Vec<Pt>>, String> {
    let handle = unsafe { GetClipboardData(CF_ENHMETAFILE_ID) }
        .map_err(|_| "Не удалось прочитать дескриптор EMF из буфера.".to_string())?;
    if handle.0.is_null() {
        return Err("Пустой дескриптор EMF в буфере обмена.".to_string());
    }
    let hemf = HENHMETAFILE(handle.0);
    let size = unsafe { GetEnhMetaFileBits(hemf, None) };
    if size < 88 {
        return Err("Некорректный размер метафайла EMF.".to_string());
    }

    let mut buf = vec![0u8; size as usize];
    let copied = unsafe { GetEnhMetaFileBits(hemf, Some(&mut buf)) };
    if copied == 0 {
        return Err("Ошибка чтения байтов EMF.".to_string());
    }

    let mut win_org = (0.0f64, 0.0f64);
    let mut win_ext = (1.0f64, 1.0f64);
    let mut vp_org = (0.0f64, 0.0f64);
    let mut vp_ext = (1.0f64, 1.0f64);
    let mut use_map = false;

    let mut frame_mm = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let mut dev_px = (1.0f64, 1.0f64);
    let mut dev_mm = (1.0f64, 1.0f64);

    if buf.len() >= std::mem::size_of::<ENHMETAHEADER>() {
        let hdr = unsafe { ptr::read_unaligned(buf.as_ptr() as *const ENHMETAHEADER) };
        frame_mm = (
            hdr.rclFrame.left as f64 / 100.0,
            hdr.rclFrame.top as f64 / 100.0,
            hdr.rclFrame.right as f64 / 100.0,
            hdr.rclFrame.bottom as f64 / 100.0,
        );
        dev_px = (hdr.szlDevice.cx.max(1) as f64, hdr.szlDevice.cy.max(1) as f64);
        dev_mm = (hdr.szlMillimeters.cx.max(1) as f64, hdr.szlMillimeters.cy.max(1) as f64);
    }

    let mut xform = [1.0f64, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut paths: Vec<Vec<Pt>> = Vec::new();
    let mut cur_path: Vec<Pt> = Vec::new();
    let mut in_path = false;
    let mut cur_pos = Pt { x: 0.0, y: 0.0 };

    let map_pt = |lx: f64, ly: f64, wf: [f64; 6], u_map: bool, wo: (f64, f64), we: (f64, f64), vo: (f64, f64), ve: (f64, f64)| -> Pt {
        let tx = lx * wf[0] + ly * wf[2] + wf[4];
        let ty = lx * wf[1] + ly * wf[3] + wf[5];
        if u_map && we.0.abs() > 1e-9 && we.1.abs() > 1e-9 {
            let vx = (tx - wo.0) * (ve.0 / we.0) + vo.0;
            let vy = (ty - wo.1) * (ve.1 / we.1) + vo.1;
            Pt {
                x: vx * (dev_mm.0 / dev_px.0),
                y: vy * (dev_mm.1 / dev_px.1),
            }
        } else {
            Pt {
                x: tx * (dev_mm.0 / dev_px.0),
                y: ty * (dev_mm.1 / dev_px.1),
            }
        }
    };

    let mut off = 0usize;
    while off + 8 <= buf.len() {
        let rec_type = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        let rec_size = u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap()) as usize;
        if rec_size < 8 || off + rec_size > buf.len() {
            break;
        }
        let rec = &buf[off..off + rec_size];

        match rec_type {
            // EMR_SETWINDOWEXTEX = 9
            9 if rec.len() >= 16 => {
                win_ext.0 = i32::from_le_bytes(rec[8..12].try_into().unwrap()) as f64;
                win_ext.1 = i32::from_le_bytes(rec[12..16].try_into().unwrap()) as f64;
                use_map = true;
            }
            // EMR_SETWINDOWORGEX = 10
            10 if rec.len() >= 16 => {
                win_org.0 = i32::from_le_bytes(rec[8..12].try_into().unwrap()) as f64;
                win_org.1 = i32::from_le_bytes(rec[12..16].try_into().unwrap()) as f64;
                use_map = true;
            }
            // EMR_SETVIEWPORTEXTEX = 11
            11 if rec.len() >= 16 => {
                vp_ext.0 = i32::from_le_bytes(rec[8..12].try_into().unwrap()) as f64;
                vp_ext.1 = i32::from_le_bytes(rec[12..16].try_into().unwrap()) as f64;
                use_map = true;
            }
            // EMR_SETVIEWPORTORGEX = 12
            12 if rec.len() >= 16 => {
                vp_org.0 = i32::from_le_bytes(rec[8..12].try_into().unwrap()) as f64;
                vp_org.1 = i32::from_le_bytes(rec[12..16].try_into().unwrap()) as f64;
                use_map = true;
            }
            // EMR_SETWORLDTRANSFORM = 35
            35 if rec.len() >= 32 => {
                for k in 0..6 {
                    xform[k] = f32::from_le_bytes(rec[8 + k * 4..12 + k * 4].try_into().unwrap()) as f64;
                }
            }
            // EMR_MODIFYWORLDTRANSFORM = 36
            36 if rec.len() >= 36 => {
                let mut m = [0.0f64; 6];
                for k in 0..6 {
                    m[k] = f32::from_le_bytes(rec[8 + k * 4..12 + k * 4].try_into().unwrap()) as f64;
                }
                let mode = u32::from_le_bytes(rec[32..36].try_into().unwrap());
                if mode == 1 {
                    xform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                } else if mode == 2 {
                    xform = mul_xform(m, xform);
                } else if mode == 3 {
                    xform = mul_xform(xform, m);
                }
            }
            // EMR_MOVETOEX = 27
            27 if rec.len() >= 16 => {
                if cur_path.len() >= 2 {
                    paths.push(std::mem::take(&mut cur_path));
                } else {
                    cur_path.clear();
                }
                let x = i32::from_le_bytes(rec[8..12].try_into().unwrap()) as f64;
                let y = i32::from_le_bytes(rec[12..16].try_into().unwrap()) as f64;
                cur_pos = map_pt(x, y, xform, use_map, win_org, win_ext, vp_org, vp_ext);
                cur_path.push(cur_pos);
            }
            // EMR_LINETO = 54
            54 if rec.len() >= 16 => {
                let x = i32::from_le_bytes(rec[8..12].try_into().unwrap()) as f64;
                let y = i32::from_le_bytes(rec[12..16].try_into().unwrap()) as f64;
                cur_pos = map_pt(x, y, xform, use_map, win_org, win_ext, vp_org, vp_ext);
                if cur_path.is_empty() {
                    cur_path.push(cur_pos);
                } else {
                    cur_path.push(cur_pos);
                }
            }
            // EMR_BEGINPATH = 59
            59 => {
                in_path = true;
                cur_path.clear();
            }
            // EMR_ENDPATH = 60
            60 => {
                in_path = false;
                if cur_path.len() >= 2 {
                    paths.push(std::mem::take(&mut cur_path));
                } else {
                    cur_path.clear();
                }
            }
            // EMR_CLOSEFIGURE = 61
            61 => {
                if cur_path.len() >= 2 {
                    let first = cur_path[0];
                    cur_path.push(first);
                    if !in_path {
                        paths.push(std::mem::take(&mut cur_path));
                    }
                }
            }
            // EMR_POLYLINE = 4, EMR_POLYBEZIER = 2, EMR_POLYGON = 3, EMR_POLYBEZIERTO = 5, EMR_POLYLINETO = 6
            2 | 3 | 4 | 5 | 6 if rec.len() >= 28 => {
                let count = u32::from_le_bytes(rec[24..28].try_into().unwrap()) as usize;
                let pts = parse_emf_points32(&rec[28..], count, |x, y| {
                    map_pt(x, y, xform, use_map, win_org, win_ext, vp_org, vp_ext)
                });
                apply_emf_poly_cmd(rec_type, &pts, bezier_steps, &mut cur_pos, &mut cur_path, &mut paths);
            }
            // EMR_POLYBEZIER16 = 85, EMR_POLYGON16 = 86, EMR_POLYLINE16 = 87, EMR_POLYBEZIERTO16 = 88, EMR_POLYLINETO16 = 89
            85..=89 if rec.len() >= 28 => {
                let count = u32::from_le_bytes(rec[24..28].try_into().unwrap()) as usize;
                let pts = parse_emf_points16(&rec[28..], count, |x, y| {
                    map_pt(x, y, xform, use_map, win_org, win_ext, vp_org, vp_ext)
                });
                let mapped_type = rec_type - 83;
                apply_emf_poly_cmd(mapped_type, &pts, bezier_steps, &mut cur_pos, &mut cur_path, &mut paths);
            }
            // EMR_POLYPOLYLINE = 7, EMR_POLYPOLYGON = 8
            7 | 8 if rec.len() >= 32 => {
                let num_polys = u32::from_le_bytes(rec[24..28].try_into().unwrap()) as usize;
                let total_pts = u32::from_le_bytes(rec[28..32].try_into().unwrap()) as usize;
                if rec.len() >= 32 + num_polys * 4 {
                    let mut counts = Vec::with_capacity(num_polys);
                    for p_idx in 0..num_polys {
                        let c = u32::from_le_bytes(rec[32 + p_idx * 4..36 + p_idx * 4].try_into().unwrap()) as usize;
                        counts.push(c);
                    }
                    let pts_off = 32 + num_polys * 4;
                    let all_pts = parse_emf_points32(&rec[pts_off..], total_pts, |x, y| {
                        map_pt(x, y, xform, use_map, win_org, win_ext, vp_org, vp_ext)
                    });
                    let mut cursor = 0;
                    for c in counts {
                        if cursor + c <= all_pts.len() && c >= 2 {
                            let mut sub = all_pts[cursor..cursor + c].to_vec();
                            if rec_type == 8 {
                                let first = sub[0];
                                sub.push(first);
                            }
                            paths.push(sub);
                        }
                        cursor += c;
                    }
                }
            }
            // EMR_POLYPOLYLINE16 = 90, EMR_POLYPOLYGON16 = 91
            90 | 91 if rec.len() >= 32 => {
                let num_polys = u32::from_le_bytes(rec[24..28].try_into().unwrap()) as usize;
                let total_pts = u32::from_le_bytes(rec[28..32].try_into().unwrap()) as usize;
                if rec.len() >= 32 + num_polys * 4 {
                    let mut counts = Vec::with_capacity(num_polys);
                    for p_idx in 0..num_polys {
                        let c = u32::from_le_bytes(rec[32 + p_idx * 4..36 + p_idx * 4].try_into().unwrap()) as usize;
                        counts.push(c);
                    }
                    let pts_off = 32 + num_polys * 4;
                    let all_pts = parse_emf_points16(&rec[pts_off..], total_pts, |x, y| {
                        map_pt(x, y, xform, use_map, win_org, win_ext, vp_org, vp_ext)
                    });
                    let mut cursor = 0;
                    for c in counts {
                        if cursor + c <= all_pts.len() && c >= 2 {
                            let mut sub = all_pts[cursor..cursor + c].to_vec();
                            if rec_type == 91 {
                                let first = sub[0];
                                sub.push(first);
                            }
                            paths.push(sub);
                        }
                        cursor += c;
                    }
                }
            }
            _ => {}
        }
        off += rec_size;
    }

    if cur_path.len() >= 2 {
        paths.push(cur_path);
    }

    let fw = (frame_mm.2 - frame_mm.0).abs();
    let fh = (frame_mm.3 - frame_mm.1).abs();
    if fw > 0.1 && fh > 0.1 && !paths.is_empty() {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for poly in &paths {
            for pt in poly {
                min_x = min_x.min(pt.x);
                min_y = min_y.min(pt.y);
                max_x = max_x.max(pt.x);
                max_y = max_y.max(pt.y);
            }
        }
        let rw = (max_x - min_x).max(1e-6);
        let rh = (max_y - min_y).max(1e-6);
        if (rw - fw).abs() / fw > 0.02 || (rh - fh).abs() / fh > 0.02 {
            let sx = fw / rw;
            let sy = fh / rh;
            for poly in &mut paths {
                for pt in poly {
                    pt.x = (pt.x - min_x) * sx;
                    pt.y = (pt.y - min_y) * sy;
                }
            }
        }
    }

    if paths.is_empty() {
        return Err("В метафайле EMF не найдено векторных линий или кривых.".to_string());
    }

    // Переворачиваем ось Y из экранных координат Windows (сверху вниз) в систему холста (снизу вверх)
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for poly in &paths {
        for pt in poly {
            min_y = min_y.min(pt.y);
            max_y = max_y.max(pt.y);
        }
    }
    if min_y.is_finite() {
        for poly in &mut paths {
            for pt in poly {
                pt.y = max_y - (pt.y - min_y);
            }
        }
    }

    Ok(paths)
}
fn mul_xform(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

fn parse_emf_points32<F: Fn(f64, f64) -> Pt>(data: &[u8], count: usize, f: F) -> Vec<Pt> {
    let mut res = Vec::with_capacity(count);
    for i in 0..count {
        if i * 8 + 8 > data.len() {
            break;
        }
        let x = i32::from_le_bytes(data[i * 8..i * 8 + 4].try_into().unwrap()) as f64;
        let y = i32::from_le_bytes(data[i * 8 + 4..i * 8 + 8].try_into().unwrap()) as f64;
        res.push(f(x, y));
    }
    res
}

fn parse_emf_points16<F: Fn(f64, f64) -> Pt>(data: &[u8], count: usize, f: F) -> Vec<Pt> {
    let mut res = Vec::with_capacity(count);
    for i in 0..count {
        if i * 4 + 4 > data.len() {
            break;
        }
        let x = i16::from_le_bytes(data[i * 4..i * 4 + 2].try_into().unwrap()) as f64;
        let y = i16::from_le_bytes(data[i * 4 + 2..i * 4 + 4].try_into().unwrap()) as f64;
        res.push(f(x, y));
    }
    res
}

fn apply_emf_poly_cmd(
    cmd: u32,
    pts: &[Pt],
    steps: usize,
    cur_pos: &mut Pt,
    cur_path: &mut Vec<Pt>,
    paths: &mut Vec<Vec<Pt>>,
) {
    match cmd {
        2 => {
            if pts.len() >= 4 {
                let mut sub = vec![pts[0]];
                let mut i = 1;
                while i + 2 < pts.len() {
                    sample_bezier(pts[i - 1], pts[i], pts[i + 1], pts[i + 2], steps, &mut sub);
                    i += 3;
                }
                *cur_pos = *sub.last().unwrap();
                paths.push(sub);
            }
        }
        5 => {
            if pts.len() >= 3 {
                if cur_path.is_empty() {
                    cur_path.push(*cur_pos);
                }
                let mut i = 0;
                while i + 2 < pts.len() {
                    let p0 = *cur_path.last().unwrap();
                    sample_bezier(p0, pts[i], pts[i + 1], pts[i + 2], steps, cur_path);
                    i += 3;
                }
                *cur_pos = *cur_path.last().unwrap();
            }
        }
        3 => {
            if pts.len() >= 3 {
                let mut sub = pts.to_vec();
                sub.push(pts[0]);
                *cur_pos = pts[0];
                paths.push(sub);
            }
        }
        4 => {
            if pts.len() >= 2 {
                *cur_pos = *pts.last().unwrap();
                paths.push(pts.to_vec());
            }
        }
        6 => {
            if !pts.is_empty() {
                if cur_path.is_empty() {
                    cur_path.push(*cur_pos);
                }
                cur_path.extend_from_slice(pts);
                *cur_pos = *pts.last().unwrap();
            }
        }
        _ => {}
    }
}

fn sample_bezier(p0: Pt, p1: Pt, p2: Pt, p3: Pt, steps: usize, out: &mut Vec<Pt>) {
    for s in 1..=steps {
        let t = (s as f64) / (steps as f64);
        let mt = 1.0 - t;
        let x = mt * mt * mt * p0.x + 3.0 * mt * mt * t * p1.x + 3.0 * mt * t * t * p2.x + t * t * t * p3.x;
        let y = mt * mt * mt * p0.y + 3.0 * mt * mt * t * p1.y + 3.0 * mt * t * t * p2.y + t * t * t * p3.y;
        out.push(Pt { x, y });
    }
}

pub fn write_layout_to_clipboard(
    items: &[CutItem],
    flip_x: bool,
    as_svg: bool,
    scale_x_pct: f64,
    scale_y_pct: f64,
) -> Result<(), String> {
    if items.is_empty() {
        return Err("Нет объектов для копирования в буфер.".to_string());
    }
    let b = get_total_bounds(items);
    let sx_k = scale_x_pct / 100.0;
    let sy_k = scale_y_pct / 100.0;
    let w_mm = (b.obj_w * sx_k).max(1.0);
    let h_mm = (b.obj_h * sy_k).max(1.0);

    unsafe {
        let hdc_screen = GetDC(HWND::default());
        let dpi_x = GetDeviceCaps(hdc_screen, LOGPIXELSX).max(96) as f64;
        let dpi_y = GetDeviceCaps(hdc_screen, LOGPIXELSY).max(96) as f64;
        let px_w = ((w_mm / 25.4) * dpi_x).round().max(1.0) as i32;
        let px_h = ((h_mm / 25.4) * dpi_y).round().max(1.0) as i32;

        let rc_himetric = RECT {
            left: 0,
            top: 0,
            right: (w_mm * 100.0).round() as i32,
            bottom: (h_mm * 100.0).round() as i32,
        };

        let hdc_emf = CreateEnhMetaFileW(hdc_screen, PCWSTR::null(), Some(&rc_himetric), PCWSTR::null());
        ReleaseDC(HWND::default(), hdc_screen);
        if hdc_emf.is_invalid() {
            return Err("Не удалось создать метафайл EMF.".to_string());
        }

        let _ = SetMapMode(hdc_emf, MM_ANISOTROPIC);
        let _ = SetWindowExtEx(hdc_emf, (w_mm * 100.0).round() as i32, (h_mm * 100.0).round() as i32, None);
        let _ = SetViewportExtEx(hdc_emf, px_w, px_h, None);

        let pen = CreatePen(PS_SOLID, 1, windows::Win32::Foundation::COLORREF(0));
        let old_pen = SelectObject(hdc_emf, pen);
        let old_brush = SelectObject(hdc_emf, GetStockObject(NULL_BRUSH));

        let mm_to_pt = 72.0 / 25.4;
        let w_pt = w_mm * mm_to_pt;
        let h_pt = h_mm * mm_to_pt;
                let mut svg_text = if as_svg {
            format!(
                "<?xml version=\"1.0\" standalone=\"no\"?>\n\
                <!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://w3.org\">\n\
                <svg stroke-width=\"0.501\" stroke-linejoin=\"bevel\" fill-rule=\"evenodd\" xmlns:xlink=\"http://w3.org\" xmlns=\"http://w3.org\" version=\"1.1\" overflow=\"visible\" width=\"{:.3}pt\" height=\"{:.3}pt\" viewBox=\"0 0 {:.3} {:.3}\">\n\
                <g id=\"Layer 1\">\n",
                w_pt, h_pt, w_pt, h_pt
            )
        } else {
            String::new()
        };

        for obj in items {
            for poly in &obj.paths {
                if poly.len() < 2 {
                    continue;
                }
                let mut pts_emf = Vec::with_capacity(poly.len());
                let mut d_svg = String::new();

                for (i, pt) in poly.iter().enumerate() {
                    let rx = ((obj.x + pt.x) - b.min_x) * sx_k;
                    let ry = ((obj.y + pt.y) - b.min_y) * sy_k;
                    let fx = if flip_x { w_mm - rx } else { rx };
                    let fy = h_mm - ry;

                    pts_emf.push(POINT {
                        x: (fx * 100.0).round() as i32,
                        y: (fy * 100.0).round() as i32,
                    });
                    if as_svg {
                        d_svg.push_str(&format!(
                            "{}{:.3} {:.3} ",
                            if i == 0 { "M " } else { "L " },
                            fx * mm_to_pt,
                            fy * mm_to_pt
                        ));
                    }
                }

                let first = poly[0];
                let last = *poly.last().unwrap();
                let is_closed = poly.len() >= 3 && (first.x - last.x).abs() < 0.05 && (first.y - last.y).abs() < 0.05;
                if is_closed {
                    let _ = Polygon(hdc_emf, &pts_emf);
                    if as_svg {
                        d_svg.push_str("Z");
                        svg_text.push_str(&format!(
                            "  <path d=\"{}\" fill=\"#000000\" stroke=\"none\"/>\n",
                            d_svg.trim()
                        ));
                    }
                } else {
                    let _ = Polyline(hdc_emf, &pts_emf);
                    if as_svg {
                        svg_text.push_str(&format!(
                            "  <path d=\"{}\" fill=\"none\" stroke=\"#000000\" stroke-width=\"0.5\"/>\n",
                            d_svg.trim()
                        ));
                    }
                }
            }
        }


        if as_svg {
            svg_text.push_str("</g>\n</svg>\n");
        }

        SelectObject(hdc_emf, old_brush);
        SelectObject(hdc_emf, old_pen);
        let _ = DeleteObject(pen);
        let hemf = CloseEnhMetaFile(hdc_emf);

        if OpenClipboard(HWND::default()).is_err() {
            return Err("Не удалось открыть буфер обмена для записи.".to_string());
        }
        let _ = EmptyClipboard();

        if !svg_text.is_empty() {
            let _ = DeleteEnhMetaFile(hemf);
            let fmt_name: Vec<u16> = "image/svg+xml\0".encode_utf16().collect();
            let cf_svg = RegisterClipboardFormatW(PCWSTR(fmt_name.as_ptr()));
            if cf_svg != 0 {
                let mut bytes = svg_text.into_bytes();
                bytes.push(0);
                if let Ok(h_mem) = GlobalAlloc(GHND, bytes.len()) {
                    let ptr = GlobalLock(h_mem);
                    if !ptr.is_null() {
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
                        let _ = GlobalUnlock(h_mem);
                        let _ = SetClipboardData(cf_svg, HANDLE(h_mem.0));
                    }
                }
            }
        } else {
            let _ = SetClipboardData(CF_ENHMETAFILE_ID, HANDLE(hemf.0));
        }
        let _ = CloseClipboard();
    }
    Ok(())
}
