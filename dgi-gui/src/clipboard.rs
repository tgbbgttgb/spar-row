use crate::model::{get_total_bounds, CutItem, Pt};
use crate::svg_io::append_bezier;
use std::ffi::c_void;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CloseEnhMetaFile, CreateEnhMetaFileW, DeleteEnhMetaFile, DeleteObject, GetDC, GetDeviceCaps,
    GetEnhMetaFileBits, GetStockObject, Polygon, Polyline, ReleaseDC, SelectObject,
    CreatePen, ENHMETAHEADER, HENHMETAFILE, LOGPIXELSX, LOGPIXELSY, MM_ANISOTROPIC,
    NULL_BRUSH, PS_SOLID, SetMapMode, SetViewportExtEx, SetWindowExtEx,
};

use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND};

const CF_ENHMETAFILE_ID: u32 = 14;

pub fn read_emf_from_clipboard(bezier_steps: usize) -> Result<Vec<Vec<Pt>>, String> {
    unsafe {
        if OpenClipboard(HWND::default()).is_err() {
            return Err("Не удалось открыть буфер обмена Windows.".to_string());
        }
        let res = read_emf_inner(bezier_steps);
        let _ = CloseClipboard();
        res
    }
}

unsafe fn read_emf_inner(bezier_steps: usize) -> Result<Vec<Vec<Pt>>, String> {
    let handle = GetClipboardData(CF_ENHMETAFILE_ID)
        .map_err(|_| "В буфере обмена нет вектора (CF_ENHMETAFILE). Выделите объект в Xara/Corel и нажмите Ctrl+C.".to_string())?;
    if handle.0.is_null() {
        return Err("Пустой дескриптор метафайла в буфере обмена.".to_string());
    }
    let hemf = HENHMETAFILE(handle.0);
    let size = GetEnhMetaFileBits(hemf, None);
    if size == 0 {
        return Err("Не удалось прочитать байты метафайла EMF.".to_string());
    }

    let mut buf = vec![0u8; size as usize];
    let copied = GetEnhMetaFileBits(hemf, Some(&mut buf));
    if copied == 0 {
        return Err("Ошибка чтения буфера метафайла EMF.".to_string());
    }

    let mut mm_per_dev_x = 25.4 / 96.0;
    let mut mm_per_dev_y = 25.4 / 96.0;
    if buf.len() >= std::mem::size_of::<ENHMETAHEADER>() {
        let hdr = std::ptr::read_unaligned(buf.as_ptr() as *const ENHMETAHEADER);
        if hdr.szlDevice.cx > 0 && hdr.szlMillimeters.cx > 0 {
            mm_per_dev_x = hdr.szlMillimeters.cx as f64 / hdr.szlDevice.cx as f64;
        }
        if hdr.szlDevice.cy > 0 && hdr.szlMillimeters.cy > 0 {
            mm_per_dev_y = hdr.szlMillimeters.cy as f64 / hdr.szlDevice.cy as f64;
        }
    }

    let (mut m11, mut m12, mut m21, mut m22, mut mdx, mut mdy) = (1.0f64, 0.0, 0.0, 1.0, 0.0, 0.0);
    let (mut win_org_x, mut win_org_y, mut win_ext_x, mut win_ext_y) = (0.0, 0.0, 1.0, 1.0);
    let (mut vp_org_x, mut vp_org_y, mut vp_ext_x, mut vp_ext_y) = (0.0, 0.0, 1.0, 1.0);
    let (mut has_win_ext, mut has_vp_ext) = (false, false);

    let read_u32 = |off: usize| -> u32 {
        u32::from_le_bytes(buf[off..off + 4].try_into().unwrap_or([0; 4]))
    };
    let read_i32 = |off: usize| -> i32 {
        i32::from_le_bytes(buf[off..off + 4].try_into().unwrap_or([0; 4]))
    };
    let read_i16 = |off: usize| -> i16 {
        i16::from_le_bytes(buf[off..off + 2].try_into().unwrap_or([0; 2]))
    };
    let read_f32 = |off: usize| -> f32 {
        f32::from_le_bytes(buf[off..off + 4].try_into().unwrap_or([0; 4]))
    };

    let tx = |rx: f64, ry: f64, m11: f64, m21: f64, mdx: f64, has_w: bool, has_v: bool, wo_x: f64, we_x: f64, vo_x: f64, ve_x: f64| -> f64 {
        let wx = rx * m11 + ry * m21 + mdx;
        if has_w && has_v && we_x.abs() > 1e-9 {
            ((wx - wo_x) * (ve_x / we_x) + vo_x) * mm_per_dev_x
        } else {
            wx * mm_per_dev_x
        }
    };
    let ty = |rx: f64, ry: f64, m12: f64, m22: f64, mdy: f64, has_w: bool, has_v: bool, wo_y: f64, we_y: f64, vo_y: f64, ve_y: f64| -> f64 {
        let wy = rx * m12 + ry * m22 + mdy;
        if has_w && has_v && we_y.abs() > 1e-9 {
            -((wy - wo_y) * (ve_y / we_y) + vo_y) * mm_per_dev_y
        } else {
            -wy * mm_per_dev_y
        }
    };
    let mut paths: Vec<Vec<Pt>> = Vec::new();
    let mut cur_poly: Vec<Pt> = Vec::new();
    let (mut cur_raw_x, mut cur_raw_y) = (0.0f64, 0.0f64);
    let mut offset = 0usize;

    while offset + 8 <= buf.len() {
        let rec_type = read_u32(offset);
        let rec_size = read_u32(offset + 4) as usize;
        if rec_size < 8 || offset + rec_size > buf.len() {
            break;
        }

        match rec_type {
            35 if rec_size >= 32 => {
                m11 = read_f32(offset + 8) as f64;
                m12 = read_f32(offset + 12) as f64;
                m21 = read_f32(offset + 16) as f64;
                m22 = read_f32(offset + 20) as f64;
                mdx = read_f32(offset + 24) as f64;
                mdy = read_f32(offset + 28) as f64;
            }
            36 if rec_size >= 36 => {
                let mode = read_u32(offset + 32);
                if mode == 1 {
                    m11 = 1.0; m12 = 0.0; m21 = 0.0; m22 = 1.0; mdx = 0.0; mdy = 0.0;
                } else {
                    let nm11 = read_f32(offset + 8) as f64;
                    let nm12 = read_f32(offset + 12) as f64;
                    let nm21 = read_f32(offset + 16) as f64;
                    let nm22 = read_f32(offset + 20) as f64;
                    let nmdx = read_f32(offset + 24) as f64;
                    let nmdy = read_f32(offset + 28) as f64;
                    if mode == 2 {
                        let (t11, t12) = (nm11 * m11 + nm12 * m21, nm11 * m12 + nm12 * m22);
                        let (t21, t22) = (nm21 * m11 + nm22 * m21, nm21 * m12 + nm22 * m22);
                        let (tdx, tdy) = (nmdx * m11 + nmdy * m21 + mdx, nmdx * m12 + nmdy * m22 + mdy);
                        m11 = t11; m12 = t12; m21 = t21; m22 = t22; mdx = tdx; mdy = tdy;
                    } else {
                        let (t11, t12) = (m11 * nm11 + m12 * nm21, m11 * nm12 + m12 * nm22);
                        let (t21, t22) = (m21 * nm11 + m22 * nm21, m21 * nm12 + m22 * nm22);
                        let (tdx, tdy) = (mdx * nm11 + mdy * nm21 + nmdx, mdx * nm12 + mdy * nm22 + nmdy);
                        m11 = t11; m12 = t12; m21 = t21; m22 = t22; mdx = tdx; mdy = tdy;
                    }
                }
            }
            9 if rec_size >= 16 => {
                win_ext_x = read_i32(offset + 8) as f64;
                win_ext_y = read_i32(offset + 12) as f64;
                has_win_ext = true;
            }
            10 if rec_size >= 16 => {
                win_org_x = read_i32(offset + 8) as f64;
                win_org_y = read_i32(offset + 12) as f64;
            }
            11 if rec_size >= 16 => {
                vp_ext_x = read_i32(offset + 8) as f64;
                vp_ext_y = read_i32(offset + 12) as f64;
                has_vp_ext = true;
            }
            12 if rec_size >= 16 => {
                vp_org_x = read_i32(offset + 8) as f64;
                vp_org_y = read_i32(offset + 12) as f64;
            }
            27 if rec_size >= 16 => {
                if cur_poly.len() >= 2 {
                    paths.push(std::mem::take(&mut cur_poly));
                }
                cur_raw_x = read_i32(offset + 8) as f64;
                cur_raw_y = read_i32(offset + 12) as f64;
                cur_poly = vec![Pt {
                    x: tx(cur_raw_x, cur_raw_y, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                    y: ty(cur_raw_x, cur_raw_y, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                }];
            }
            54 if rec_size >= 16 => {
                cur_raw_x = read_i32(offset + 8) as f64;
                cur_raw_y = read_i32(offset + 12) as f64;
                let pt = Pt {
                    x: tx(cur_raw_x, cur_raw_y, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                    y: ty(cur_raw_x, cur_raw_y, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                };
                cur_poly.push(pt);
            }
            3 | 4 if rec_size >= 28 => {
                let cnt = read_u32(offset + 24) as usize;
                let mut poly = Vec::with_capacity(cnt + 1);
                for k in 0..cnt {
                    let p_off = offset + 28 + k * 8;
                    if p_off + 8 > offset + rec_size { break; }
                    let rx = read_i32(p_off) as f64;
                    let ry = read_i32(p_off + 4) as f64;
                    poly.push(Pt {
                        x: tx(rx, ry, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                        y: ty(rx, ry, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                    });
                }
                if rec_type == 4 && poly.len() >= 3 {
                    poly.push(poly[0]);
                }
                if poly.len() >= 2 {
                    paths.push(poly);
                }
            }
            86 | 87 if rec_size >= 28 => {
                let cnt = read_u32(offset + 24) as usize;
                let mut poly = Vec::with_capacity(cnt + 1);
                for k in 0..cnt {
                    let p_off = offset + 28 + k * 4;
                    if p_off + 4 > offset + rec_size { break; }
                    let rx = read_i16(p_off) as f64;
                    let ry = read_i16(p_off + 2) as f64;
                    poly.push(Pt {
                        x: tx(rx, ry, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                        y: ty(rx, ry, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                    });
                }
                if rec_type == 87 && poly.len() >= 3 {
                    poly.push(poly[0]);
                }
                if poly.len() >= 2 {
                    paths.push(poly);
                }
            }
            5 if rec_size >= 28 => {
                let cnt = read_u32(offset + 24) as usize;
                let mut i = 0usize;
                while i + 2 < cnt {
                    let p_off = offset + 28 + i * 8;
                    if p_off + 24 > offset + rec_size { break; }
                    let (rx1, ry1) = (read_i32(p_off) as f64, read_i32(p_off + 4) as f64);
                    let (rx2, ry2) = (read_i32(p_off + 8) as f64, read_i32(p_off + 12) as f64);
                    let (rx3, ry3) = (read_i32(p_off + 16) as f64, read_i32(p_off + 20) as f64);
                    append_bezier(
                        &mut cur_poly,
                        tx(cur_raw_x, cur_raw_y, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                        ty(cur_raw_x, cur_raw_y, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                        tx(rx1, ry1, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                        ty(rx1, ry1, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                        tx(rx2, ry2, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                        ty(rx2, ry2, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                        tx(rx3, ry3, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                        ty(rx3, ry3, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                        bezier_steps,
                    );
                    cur_raw_x = rx3;
                    cur_raw_y = ry3;
                    i += 3;
                }
            }
            88 if rec_size >= 28 => {
                let cnt = read_u32(offset + 24) as usize;
                let mut i = 0usize;
                while i + 2 < cnt {
                    let p_off = offset + 28 + i * 4;
                    if p_off + 12 > offset + rec_size { break; }
                    let (rx1, ry1) = (read_i16(p_off) as f64, read_i16(p_off + 2) as f64);
                    let (rx2, ry2) = (read_i16(p_off + 4) as f64, read_i16(p_off + 6) as f64);
                    let (rx3, ry3) = (read_i16(p_off + 8) as f64, read_i16(p_off + 10) as f64);
                    append_bezier(
                        &mut cur_poly,
                        tx(cur_raw_x, cur_raw_y, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                        ty(cur_raw_x, cur_raw_y, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                        tx(rx1, ry1, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                        ty(rx1, ry1, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                        tx(rx2, ry2, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                        ty(rx2, ry2, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                        tx(rx3, ry3, m11, m21, mdx, has_win_ext, has_vp_ext, win_org_x, win_ext_x, vp_org_x, vp_ext_x),
                        ty(rx3, ry3, m12, m22, mdy, has_win_ext, has_vp_ext, win_org_y, win_ext_y, vp_org_y, vp_ext_y),
                        bezier_steps,
                    );
                    cur_raw_x = rx3;
                    cur_raw_y = ry3;
                    i += 3;
                }
            }
            60 if cur_poly.len() >= 3 => {
                cur_poly.push(cur_poly[0]);
                paths.push(std::mem::take(&mut cur_poly));
            }
            14 => break,
            _ => {}
        }
        offset += rec_size;
    }

    if cur_poly.len() >= 2 {
        paths.push(cur_poly);
    }
    Ok(paths)
}
pub fn write_layout_to_clipboard(
    items: &[CutItem],
    flip_x: bool,
    as_svg: bool,
    scale_x_pct: f64,
    scale_y_pct: f64,
) -> Result<(), String> {
    if items.is_empty() {
        return Err("Нет объектов для копирования в буфер обмена.".to_string());
    }
    let b = get_total_bounds(items);
    let w_mm = b.obj_w.max(1.0);
    let h_mm = b.obj_h.max(1.0);
    let fx = scale_x_pct.clamp(10.0, 500.0) / 100.0;
    let fy = scale_y_pct.clamp(10.0, 500.0) / 100.0;

    let mut svg_text = String::new();
    if as_svg {
        let out_w = w_mm * fx;
        let out_h = h_mm * fy;
        svg_text = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n\
            <svg xmlns=\"http://w3.org\" width=\"{:.4}mm\" height=\"{:.4}mm\" viewBox=\"0 0 {:.4} {:.4}\">\n",
            out_w, out_h, out_w, out_h
        );
        for (idx, obj) in items.iter().enumerate() {
            let mut d_str = String::new();
            for poly in &obj.paths {
                if poly.len() < 2 { continue; }
                for (i, pt) in poly.iter().enumerate() {
                    let rel_x = ((obj.x + pt.x) - b.min_x) * fx;
                    let rel_y = ((obj.y + pt.y) - b.min_y) * fy;
                    let sx = if flip_x { out_w - rel_x } else { rel_x };
                    let sy = out_h - rel_y;
                    d_str.push_str(&format!("{}{:.4} {:.4} ", if i == 0 { "M " } else { "L " }, sx, sy));
                }
                let first = poly[0];
                let last = *poly.last().unwrap();
                if poly.len() >= 3 && (first.x - last.x).abs() < 0.05 && (first.y - last.y).abs() < 0.05 {
                    d_str.push_str("Z ");
                }
            }
            if !d_str.is_empty() {
                svg_text.push_str(&format!(
                    "  <path id=\"part_{}\" d=\"{}\" fill=\"none\" fill-rule=\"evenodd\" stroke=\"#000000\" stroke-width=\"0.15\"/>\n",
                    idx + 1, d_str.trim()
                ));
            }
        }
        svg_text.push_str("</svg>\n");
    }

    unsafe {
        let h_ref_dc = GetDC(HWND::default());
        let dpi_x = GetDeviceCaps(h_ref_dc, LOGPIXELSX).max(96) as f64;
        let dpi_y = GetDeviceCaps(h_ref_dc, LOGPIXELSY).max(96) as f64;
        let px_per_mm_x = (dpi_x / 25.4) * fx;
        let px_per_mm_y = (dpi_y / 25.4) * fy;

        let rc_frame = RECT {
            left: 0,
            top: 0,
            right: (w_mm * fx * 100.0).round() as i32,
            bottom: (h_mm * fy * 100.0).round() as i32,
        };
        let hdc_emf = CreateEnhMetaFileW(h_ref_dc, PCWSTR::null(), Some(&rc_frame), PCWSTR::null());
        ReleaseDC(HWND::default(), h_ref_dc);
        if hdc_emf.is_invalid() {
            return Err("Не удалось создать контекст EMF.".to_string());
        }

        let win_w = (w_mm * 100.0).round().max(100.0) as i32;
        let win_h = (h_mm * 100.0).round().max(100.0) as i32;
        let vp_w = (w_mm * px_per_mm_x).round().max(1.0) as i32;
        let vp_h = (h_mm * px_per_mm_y).round().max(1.0) as i32;

        SetMapMode(hdc_emf, MM_ANISOTROPIC);
        let _ = SetWindowExtEx(hdc_emf, win_w, win_h, None::<*mut SIZE>);
        let _ = SetViewportExtEx(hdc_emf, vp_w, vp_h, None::<*mut SIZE>);

        let h_pen = CreatePen(PS_SOLID, 1, windows::Win32::Foundation::COLORREF(0));
        let old_pen = SelectObject(hdc_emf, h_pen);
        let old_brush = SelectObject(hdc_emf, GetStockObject(NULL_BRUSH));

        for obj in items {
            for poly in &obj.paths {
                if poly.len() < 2 { continue; }
                let pts: Vec<POINT> = poly
                    .iter()
                    .map(|pt| {
                        let rel_x = (obj.x + pt.x) - b.min_x;
                        let rel_y = (obj.y + pt.y) - b.min_y;
                        POINT {
                            x: ((if flip_x { w_mm - rel_x } else { rel_x }) * 100.0).round() as i32,
                            y: ((h_mm - rel_y) * 100.0).round() as i32,
                        }
                    })
                    .collect();
                let first = poly[0];
                let last = *poly.last().unwrap();
                let is_closed = poly.len() >= 3 && (first.x - last.x).abs() < 0.05 && (first.y - last.y).abs() < 0.05;
                if is_closed {
                    let _ = Polygon(hdc_emf, &pts[..pts.len() - 1]);
                } else {
                    let _ = Polyline(hdc_emf, &pts);
                }
            }
        }

        SelectObject(hdc_emf, old_brush);
        SelectObject(hdc_emf, old_pen);
        let _ = DeleteObject(h_pen);

        let hemf = CloseEnhMetaFile(hdc_emf);
        if hemf.is_invalid() {
            return Err("Не удалось финализировать метафайл EMF.".to_string());
        }

               if OpenClipboard(HWND::default()).is_err() {
            return Err("Не удалось открыть буфер обмена для записи.".to_string());
        }
        let _ = EmptyClipboard();

                if !svg_text.is_empty() {
            // При включённом режиме SVG кладем только гладкий векторный image/svg+xml (точность 0.0001 мм)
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
