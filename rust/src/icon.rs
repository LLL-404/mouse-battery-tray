// 托盘图标绘制：圆形电量环 + 居中数字 + 充电闪电。
// 图形用 4x4 超采样软件光栅化（保证 96 DPI 固定观感，不受进程 DPI 感知影响），
// 文字用 GDI 在 32x32 黑底 DIB 上渲染后取亮度做蒙版合成，最后 CreateIconIndirect。

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

use windows::core::{w, BOOL, Result};
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW,
    FillRect, GdiFlush, GetDC, ReleaseDC, SelectObject, SetBkMode, SetTextColor, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    ANTIALIASED_QUALITY, CLIP_DEFAULT_PRECIS, FW_BOLD, HGDIOBJ, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

const SIZE: usize = 32;
const LOW_THRESHOLD: i32 = 20;

pub fn make_icon(level: Option<i32>, charging: bool) -> Option<HICON> {
    unsafe { make_icon_inner(level, charging).ok() }
}

unsafe fn make_icon_inner(level: Option<i32>, charging: bool) -> Result<HICON> {
    let valid_level = level.filter(|&v| (0..=100).contains(&v));

    // 1) 底图：圆盘/轨迹环/电量弧，4x4 超采样到 32x32 straight-alpha RGBA。
    let mut pixels = vec![[0u8; 4]; SIZE * SIZE];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut pr = 0.0f32;
            let mut pg = 0.0f32;
            let mut pb = 0.0f32;
            let mut pa = 0.0f32;
            for sy in 0..4 {
                for sx in 0..4 {
                    let fx = x as f32 + (sx as f32 + 0.5) / 4.0;
                    let fy = y as f32 + (sy as f32 + 0.5) / 4.0;
                    if let Some((c, a)) = sample_base(fx, fy, valid_level) {
                        pr += c[0] * a;
                        pg += c[1] * a;
                        pb += c[2] * a;
                        pa += a;
                    }
                }
            }
            let n = 16.0f32;
            pr /= n;
            pg /= n;
            pb /= n;
            pa /= n;
            let idx = y * SIZE + x;
            if pa > 1e-5 {
                pixels[idx] = [
                    ((pr / pa).clamp(0.0, 1.0) * 255.0).round() as u8,
                    ((pg / pa).clamp(0.0, 1.0) * 255.0).round() as u8,
                    ((pb / pa).clamp(0.0, 1.0) * 255.0).round() as u8,
                    (pa.clamp(0.0, 1.0) * 255.0).round() as u8,
                ];
            }
        }
    }

    // 2) 文字蒙版：GDI 在独立 32x32 32bpp top-down DIB 上画白字黑底。
    let screen_dc = GetDC(None);
    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: SIZE as i32,
        biHeight: -(SIZE as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };

    let mut text_bits: *mut c_void = null_mut();
    let hbm_text = CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut text_bits, None, 0)?;
    let mem_dc = windows::Win32::Graphics::Gdi::CreateCompatibleDC(Some(screen_dc));
    let old_bmp = SelectObject(mem_dc, HGDIOBJ(hbm_text.0));
    let black = CreateSolidBrush(COLORREF(0));
    let full_rect = RECT { left: 0, top: 0, right: SIZE as i32, bottom: SIZE as i32 };
    FillRect(mem_dc, &full_rect, black);
    let _ = DeleteObject(HGDIOBJ(black.0));

    let (text, text_height, txt_color) = match valid_level {
        Some(v) => {
            let s = v.to_string();
            let px_h = match s.len() {
                0..=1 => 16,
                2 => 14,
                _ => 11,
            };
            (s, px_h, (40.0 / 255.0, 40.0 / 255.0, 40.0 / 255.0))
        }
        None => ("?".to_string(), 16, (130.0 / 255.0, 130.0 / 255.0, 130.0 / 255.0)),
    };
    let font = CreateFontW(
        -text_height,
        0,
        0,
        0,
        FW_BOLD.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        ANTIALIASED_QUALITY,
        0,
        w!("Arial"),
    );
    let old_font = SelectObject(mem_dc, HGDIOBJ(font.0));
    let _ = SetBkMode(mem_dc, TRANSPARENT);
    let _ = SetTextColor(mem_dc, COLORREF(0x00FF_FFFF));
    let mut text_w: Vec<u16> = text.encode_utf16().collect();
    let mut rc = RECT { left: 0, top: 0, right: SIZE as i32, bottom: SIZE as i32 };
    let _ = DrawTextW(mem_dc, &mut text_w, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    let _ = GdiFlush();

    let text_ptr = text_bits as *const u8;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let ti = (y * SIZE + x) * 4;
            let b = *text_ptr.add(ti) as f32 / 255.0;
            let g = *text_ptr.add(ti + 1) as f32 / 255.0;
            let r = *text_ptr.add(ti + 2) as f32 / 255.0;
            let a = r.max(g).max(b).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            let idx = y * SIZE + x;
            let dst = &mut pixels[idx];
            let da = dst[3] as f32 / 255.0;
            let dr = dst[0] as f32 / 255.0;
            let dg = dst[1] as f32 / 255.0;
            let db = dst[2] as f32 / 255.0;
            let out_a = da + (1.0 - da) * a;
            let out_r = (dr * da * (1.0 - a) + txt_color.0 * a) / out_a.max(1e-5);
            let out_g = (dg * da * (1.0 - a) + txt_color.1 * a) / out_a.max(1e-5);
            let out_b = (db * da * (1.0 - a) + txt_color.2 * a) / out_a.max(1e-5);
            dst[0] = (out_r.clamp(0.0, 1.0) * 255.0).round() as u8;
            dst[1] = (out_g.clamp(0.0, 1.0) * 255.0).round() as u8;
            dst[2] = (out_b.clamp(0.0, 1.0) * 255.0).round() as u8;
            dst[3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    // 3) 充电闪电：按 C# 版绘制顺序叠在文字之上（右上角橙色折线，2px 圆头）。
    if valid_level.is_some() && charging {
        const ORANGE: (f32, f32, f32) = (235.0 / 255.0, 145.0 / 255.0, 0.0);
        const SEGS: [(f32, f32, f32, f32); 3] = [
            (27.0, 1.0, 23.0, 8.5),
            (23.0, 8.5, 28.0, 8.5),
            (28.0, 8.5, 24.0, 16.0),
        ];
        for y in 0..SIZE {
            for x in 0..SIZE {
                let mut cover = 0.0f32;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let fx = x as f32 + (sx as f32 + 0.5) / 4.0;
                        let fy = y as f32 + (sy as f32 + 0.5) / 4.0;
                        let mut dmin = f32::MAX;
                        for &(ax, ay, bx, by) in &SEGS {
                            dmin = dmin.min(dist_point_segment(fx, fy, ax, ay, bx, by));
                        }
                        if dmin <= 1.0 {
                            cover += 1.0;
                        }
                    }
                }
                cover /= 16.0;
                if cover <= 0.0 {
                    continue;
                }
                let idx = y * SIZE + x;
                let dst = &mut pixels[idx];
                let da = dst[3] as f32 / 255.0;
                let dr = dst[0] as f32 / 255.0;
                let dg = dst[1] as f32 / 255.0;
                let db = dst[2] as f32 / 255.0;
                let out_a = da + (1.0 - da) * cover;
                let out_r = (dr * da * (1.0 - cover) + ORANGE.0 * cover) / out_a.max(1e-5);
                let out_g = (dg * da * (1.0 - cover) + ORANGE.1 * cover) / out_a.max(1e-5);
                let out_b = (db * da * (1.0 - cover) + ORANGE.2 * cover) / out_a.max(1e-5);
                dst[0] = (out_r.clamp(0.0, 1.0) * 255.0).round() as u8;
                dst[1] = (out_g.clamp(0.0, 1.0) * 255.0).round() as u8;
                dst[2] = (out_b.clamp(0.0, 1.0) * 255.0).round() as u8;
                dst[3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
    }

    // 4) 写进 32bpp 颜色位图（BGRA），构造 HICON。
    let mut color_bits: *mut c_void = null_mut();
    let hbm_color = CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut color_bits, None, 0)?;
    let cptr = color_bits as *mut u8;
    for (i, px) in pixels.iter().enumerate() {
        let o = i * 4;
        *cptr.add(o) = px[2]; // B
        *cptr.add(o + 1) = px[1]; // G
        *cptr.add(o + 2) = px[0]; // R
        *cptr.add(o + 3) = px[3]; // A
    }
    let _ = GdiFlush();

    let mask_bits = [0u8; 128]; // 32x32 1bpp，行按 4 字节对齐
    let hbm_mask = CreateBitmap(SIZE as i32, SIZE as i32, 1, 1, Some(mask_bits.as_ptr() as *const c_void));
    let ii = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };
    let icon = CreateIconIndirect(&ii)?;

    // 清理 GDI 资源
    let _ = SelectObject(mem_dc, old_font);
    let _ = SelectObject(mem_dc, old_bmp);
    let _ = DeleteObject(HGDIOBJ(font.0));
    let _ = DeleteObject(HGDIOBJ(hbm_text.0));
    let _ = DeleteDC(mem_dc);
    let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
    let _ = DeleteObject(HGDIOBJ(hbm_color.0));
    let _ = ReleaseDC(None, screen_dc);
    Ok(icon)
}

/// 底图最上层可见形状（不含闪电）：白圆盘 -> 灰轨迹环 -> 电量弧。
fn sample_base(x: f32, y: f32, level: Option<i32>) -> Option<([f32; 3], f32)> {
    let dx = x - 16.0;
    let dy = y - 16.0;
    let r = (dx * dx + dy * dy).sqrt();
    // 白灰圆盘 + 轨迹环（环外沿 14.5 比白盘 14.2 略宽，与 C# GDI+ 叠放一致）
    if r <= 14.5 {
        let mut col = (250.0 / 255.0, 250.0 / 255.0, 250.0 / 255.0);
        // 轨迹环
        if (11.5..=14.5).contains(&r) {
            col = (205.0 / 255.0, 205.0 / 255.0, 205.0 / 255.0);
            if let Some(lv) = level {
                if lv >= 0 {
                    let filled = if lv >= 100 {
                        true
                    } else if lv == 0 {
                        false
                    } else {
                        let mut ang = dx.atan2(-dy).to_degrees();
                        if ang < 0.0 {
                            ang += 360.0;
                        }
                        ang <= 3.6 * (lv as f32)
                    };
                    if filled {
                        let (cr, cg, cb) = if lv > 50 {
                            (60.0, 180.0, 75.0)
                        } else if lv > LOW_THRESHOLD {
                            (240.0, 180.0, 30.0)
                        } else {
                            (220.0, 60.0, 50.0)
                        };
                        col = (cr / 255.0, cg / 255.0, cb / 255.0);
                    }
                }
            }
        }
        return Some(([col.0, col.1, col.2], 1.0));
    }
    None
}

fn dist_point_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let len2 = vx * vx + vy * vy;
    let t = if len2 > 0.0 { ((wx * vx + wy * vy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    let cx = ax + t * vx;
    let cy = ay + t * vy;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}