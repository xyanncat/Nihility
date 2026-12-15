use crate::layout::{BoxFragment, ImageFragment, LayoutOutput, TextFragment};
use crate::net::read_file_bounded;
use crate::paint::RgbaSprite;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const MAX_UPLOAD_FILE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_PDF_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_PDF_IMAGES: usize = 24;

#[derive(Debug, Clone)]
pub struct SelectedUploadFile {
    pub display_name: String,
    pub fake_path: String,
    pub bytes: Vec<u8>,
}

/// Read an explicitly user-chosen upload path with strict byte bounds and OS path masking.
pub fn load_selected_file_bounded(path: &Path) -> Result<SelectedUploadFile, String> {
    let bytes = read_file_bounded(path, MAX_UPLOAD_FILE_BYTES)?;
    let display_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "upload.bin".to_string());
    let fake_path = format!(r"C:\fakepath\{display_name}");
    Ok(SelectedUploadFile {
        display_name,
        fake_path,
        bytes,
    })
}

/// Open a native OS file picker (`xdg-portal` on Linux, Win32 COM on Windows) on explicit click.
pub fn pick_upload_file_with_rfd() -> Option<Result<SelectedUploadFile, String>> {
    let picked = rfd::FileDialog::new()
        .set_title("Select file to attach")
        .pick_file()?;
    Some(load_selected_file_bounded(&picked))
}

/// Open a native OS Save dialog to export a generated Print-to-PDF document.
pub fn save_pdf_with_rfd(suggested_title: &str, pdf_bytes: &[u8]) -> Result<Option<PathBuf>, String> {
    if pdf_bytes.len() > MAX_PDF_OUTPUT_BYTES {
        return Err("PDF exceeds 32 MiB output cap".to_string());
    }
    let clean_stem: String = suggested_title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let filename = if clean_stem.trim_matches('_').is_empty() {
        "nihility-page.pdf".to_string()
    } else {
        format!("{}.pdf", clean_stem.trim_matches('_'))
    };
    let Some(path) = rfd::FileDialog::new()
        .set_title("Save Page as PDF")
        .set_file_name(&filename)
        .add_filter("PDF Document", &["pdf"])
        .save_file()
    else {
        return Ok(None);
    };
    std::fs::write(&path, pdf_bytes)
        .map_err(|e| format!("Failed writing PDF {}: {e}", path.display()))?;
    Ok(Some(path))
}

fn deflate_bytes(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data)
        .map_err(|e| format!("PDF deflate write error: {e}"))?;
    enc.finish()
        .map_err(|e| format!("PDF deflate finish error: {e}"))
}

fn pdf_escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars().take(512) {
        let b = if ch.is_ascii() && !ch.is_ascii_control() {
            ch
        } else if matches!(ch, '•' | '·') {
            '*'
        } else if ch == '—' || ch == '–' {
            '-'
        } else {
            ' '
        };
        match b {
            '\\' => out.push_str(r"\\"),
            '(' => out.push_str(r"\("),
            ')' => out.push_str(r"\)"),
            c => out.push(c),
        }
    }
    out
}

fn color_rgb_ops(c: crate::style::Color, stroke: bool) -> String {
    let r = c.r as f32 / 255.0;
    let g = c.g as f32 / 255.0;
    let b = c.b as f32 / 255.0;
    if stroke {
        format!("{r:.3} {g:.3} {b:.3} RG\n")
    } else {
        format!("{r:.3} {g:.3} {b:.3} rg\n")
    }
}

/// Export a laid-out web page into a compressed multi-page vector PDF 1.4 byte stream.
pub fn export_layout_to_pdf(title: &str, layout: &LayoutOutput) -> Result<Vec<u8>, String> {
    const PAGE_W: f32 = 595.0;
    const PAGE_H: f32 = 842.0;
    const MARGIN: f32 = 36.0;
    let usable_w = PAGE_W - MARGIN * 2.0;
    let usable_h = PAGE_H - MARGIN * 2.0;

    let max_doc_x = layout
        .boxes
        .iter()
        .map(|b| b.rect.x + b.rect.width)
        .chain(layout.texts.iter().map(|t| t.x + t.width))
        .fold(800.0f32, f32::max);
    let scale = (usable_w / max_doc_x.max(400.0)).min(1.0);
    let page_doc_h = (usable_h / scale).max(200.0);
    let total_h = layout.content_height.max(page_doc_h);
    let num_pages = ((total_h / page_doc_h).ceil() as usize).clamp(1, 32);

    // Prepare embedded RGB XObjects for visible raster/canvas images.
    struct EmbeddedImage {
        obj_id: usize,
        name: String,
        width: usize,
        height: usize,
        compressed_rgb: Vec<u8>,
    }
    let mut img_objects: Vec<EmbeddedImage> = Vec::new();
    let mut img_obj_by_frag: Vec<Option<usize>> = vec![None; layout.images.len()];
    let mut next_obj_id = 5usize; // 1=Catalog, 2=Pages, 3=Helvetica, 4=Courier
    for (idx, frag) in layout.images.iter().enumerate() {
        if img_objects.len() >= MAX_PDF_IMAGES || frag.sprite.width == 0 || frag.sprite.height == 0 {
            continue;
        }
        let mut rgb = Vec::with_capacity(frag.sprite.width * frag.sprite.height * 3);
        for px in frag.sprite.rgba.as_chunks::<4>().0 {
            let a = px[3] as f32 / 255.0;
            let blend = |ch: u8, bg: u8| -> u8 {
                ((ch as f32) * a + (bg as f32) * (1.0 - a)).round() as u8
            };
            rgb.push(blend(px[0], layout.page_bg.r));
            rgb.push(blend(px[1], layout.page_bg.g));
            rgb.push(blend(px[2], layout.page_bg.b));
        }
        let compressed_rgb = deflate_bytes(&rgb)?;
        let obj_id = next_obj_id;
        next_obj_id += 1;
        let name = format!("Im{idx}");
        img_obj_by_frag[idx] = Some(img_objects.len());
        img_objects.push(EmbeddedImage {
            obj_id,
            name,
            width: frag.sprite.width,
            height: frag.sprite.height,
            compressed_rgb,
        });
    }

    struct PageObjs {
        page_obj: usize,
        content_obj: usize,
        stream_compressed: Vec<u8>,
        used_imgs: Vec<usize>,
    }
    let mut page_objs = Vec::with_capacity(num_pages);
    for page_idx in 0..num_pages {
        let y0 = (page_idx as f32) * page_doc_h;
        let y1 = y0 + page_doc_h;
        let mut ops = String::with_capacity(8192);
        // Page background fill
        ops.push_str(&color_rgb_ops(layout.page_bg, false));
        ops.push_str(&format!("0 0 {PAGE_W:.2} {PAGE_H:.2} re f\n"));

        let to_pdf_xy = |dx: f32, dy: f32| -> (f32, f32) {
            let px = MARGIN + dx * scale;
            let py = PAGE_H - MARGIN - (dy - y0) * scale;
            (px, py)
        };

        for b in &layout.boxes {
            if b.rect.y + b.rect.height < y0 || b.rect.y > y1 || b.opacity <= 0.01 {
                continue;
            }
            let (px, py_top) = to_pdf_xy(b.rect.x, b.rect.y);
            let w = (b.rect.width * scale).max(0.0);
            let h = (b.rect.height * scale).max(0.0);
            let py = py_top - h;
            if b.background.a > 0 {
                ops.push_str(&color_rgb_ops(b.background, false));
                ops.push_str(&format!("{px:.2} {py:.2} {w:.2} {h:.2} re f\n"));
            }
            let bw = b.border_width.top.max(b.border_width.left) * scale;
            if bw > 0.05 && b.border_color.a > 0 {
                ops.push_str(&format!("{bw:.2} w\n"));
                ops.push_str(&color_rgb_ops(b.border_color, true));
                ops.push_str(&format!("{px:.2} {py:.2} {w:.2} {h:.2} re S\n"));
            }
        }

        let mut used_imgs = Vec::new();
        for (frag_idx, img) in layout.images.iter().enumerate() {
            if img.rect.y + img.rect.height < y0 || img.rect.y > y1 {
                continue;
            }
            if let Some(slot_idx) = img_obj_by_frag[frag_idx] {
                let (px, py_top) = to_pdf_xy(img.rect.x, img.rect.y);
                let w = (img.rect.width * scale).max(1.0);
                let h = (img.rect.height * scale).max(1.0);
                let py = py_top - h;
                ops.push_str(&format!(
                    "q {w:.2} 0 0 {h:.2} {px:.2} {py:.2} cm /{} Do Q\n",
                    img_objects[slot_idx].name
                ));
                if !used_imgs.contains(&slot_idx) {
                    used_imgs.push(slot_idx);
                }
            }
        }

        for t in &layout.texts {
            if t.y + t.font_size < y0 || t.y > y1 || t.text.is_empty() {
                continue;
            }
            let font_sz = (t.font_size * scale).clamp(5.0, 72.0);
            let (px, py_top) = to_pdf_xy(t.x, t.y);
            let py = py_top - font_sz * 0.85;
            let font_name = if t.mono { "F2" } else { "F1" };
            ops.push_str(&color_rgb_ops(t.color, false));
            ops.push_str(&format!(
                "BT /{font_name} {font_sz:.2} Tf {px:.2} {py:.2} Td ({}) Tj ET\n",
                pdf_escape_text(&t.text)
            ));
        }

        let _ = (
            core::mem::size_of::<BoxFragment>(),
            core::mem::size_of::<TextFragment>(),
            core::mem::size_of::<ImageFragment>(),
        );

        let stream_compressed = deflate_bytes(ops.as_bytes())?;
        let content_obj = next_obj_id;
        let page_obj = next_obj_id + 1;
        next_obj_id += 2;
        page_objs.push(PageObjs {
            page_obj,
            content_obj,
            stream_compressed,
            used_imgs,
        });
    }

    let mut pdf = Vec::with_capacity(16_384);
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<(usize, usize)> = Vec::new();

    let push_obj = |pdf: &mut Vec<u8>, offsets: &mut Vec<(usize, usize)>, id: usize, body: &[u8]| {
        offsets.push((id, pdf.len()));
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };

    let kids_refs: String = page_objs
        .iter()
        .map(|p| format!("{} 0 R", p.page_obj))
        .collect::<Vec<_>>()
        .join(" ");
    let safe_title = pdf_escape_text(title);
    push_obj(
        &mut pdf,
        &mut offsets,
        1,
        format!("<< /Type /Catalog /Pages 2 0 R /Title ({safe_title}) >>").as_bytes(),
    );
    push_obj(
        &mut pdf,
        &mut offsets,
        2,
        format!("<< /Type /Pages /Count {} /Kids [ {kids_refs} ] >>", page_objs.len()).as_bytes(),
    );
    push_obj(
        &mut pdf,
        &mut offsets,
        3,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    );
    push_obj(
        &mut pdf,
        &mut offsets,
        4,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>",
    );

    for img in &img_objects {
        let mut body = format!(
            "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            img.width,
            img.height,
            img.compressed_rgb.len()
        )
        .into_bytes();
        body.extend_from_slice(&img.compressed_rgb);
        body.extend_from_slice(b"\nendstream");
        push_obj(&mut pdf, &mut offsets, img.obj_id, &body);
    }

    for p in &page_objs {
        let mut cbody = format!(
            "<< /Filter /FlateDecode /Length {} >>\nstream\n",
            p.stream_compressed.len()
        )
        .into_bytes();
        cbody.extend_from_slice(&p.stream_compressed);
        cbody.extend_from_slice(b"\nendstream");
        push_obj(&mut pdf, &mut offsets, p.content_obj, &cbody);

        let xobj_entries: String = p
            .used_imgs
            .iter()
            .map(|&idx| {
                let im = &img_objects[idx];
                format!("/{} {} 0 R", im.name, im.obj_id)
            })
            .collect::<Vec<_>>()
            .join(" ");
        let pbody = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W:.0} {PAGE_H:.0}] /Resources << /Font << /F1 3 0 R /F2 4 0 R >> /XObject << {xobj_entries} >> >> /Contents {} 0 R >>",
            p.content_obj
        );
        push_obj(&mut pdf, &mut offsets, p.page_obj, pbody.as_bytes());
    }

    offsets.sort_by_key(|(id, _)| *id);
    let max_id = offsets.last().map(|(id, _)| *id).unwrap_or(0);
    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max_id + 1).as_bytes());
    for expected_id in 1..=max_id {
        let off = offsets
            .iter()
            .find(|(id, _)| *id == expected_id)
            .map(|(_, o)| *o)
            .unwrap_or(0);
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            max_id + 1
        )
        .as_bytes(),
    );
    if pdf.len() > MAX_PDF_OUTPUT_BYTES {
        return Err("Exported PDF exceeded 32 MiB output limit".to_string());
    }
    Ok(pdf)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturePromptKind {
    Microphone,
    Camera,
    Screen,
    ClipboardRead,
}

impl CapturePromptKind {
    pub fn prompt_noun(self) -> &'static str {
        match self {
            CapturePromptKind::Microphone => "microphone",
            CapturePromptKind::Camera => "camera",
            CapturePromptKind::Screen => "screen share",
            CapturePromptKind::ClipboardRead => "clipboard read",
        }
    }

    pub fn active_badge(self) -> &'static str {
        match self {
            CapturePromptKind::Microphone => "MIC ON",
            CapturePromptKind::Camera => "CAM ON",
            CapturePromptKind::Screen => "SHARE ON",
            CapturePromptKind::ClipboardRead => "CLIP ON",
        }
    }
}

/// Downsample an RGBA sprite to `(dst_w, dst_h)` (padded/snapped to multiples of 16 for video TX).
pub fn downsample_rgba(src: &RgbaSprite, dst_w: u32, dst_h: u32) -> RgbaSprite {
    let w = (dst_w.max(16) & !15).min(640) as usize;
    let h = (dst_h.max(16) & !15).min(480) as usize;
    let mut out = vec![0u8; w * h * 4];
    if src.width == 0 || src.height == 0 || src.rgba.is_empty() {
        return RgbaSprite {
            width: w,
            height: h,
            rgba: out,
        };
    }
    for dy in 0..h {
        let sy = (dy * src.height / h).min(src.height - 1);
        for dx in 0..w {
            let sx = (dx * src.width / w).min(src.width - 1);
            let s_off = (sy * src.width + sx) * 4;
            let d_off = (dy * w + dx) * 4;
            if s_off + 4 <= src.rgba.len() {
                out[d_off..d_off + 4].copy_from_slice(&src.rgba[s_off..s_off + 4]);
            }
        }
    }
    RgbaSprite {
        width: w,
        height: h,
        rgba: out,
    }
}

/// Capture an explicit user-approved camera or screen frame with zero headless leakage.
pub fn capture_video_frame(
    kind: CapturePromptKind,
    compositor_fallback: Option<&RgbaSprite>,
    frame_tick: u32,
) -> RgbaSprite {
    const TX_W: u32 = 320;
    const TX_H: u32 = 240;
    if kind == CapturePromptKind::Screen {
        #[cfg(target_os = "windows")]
        if let Some(desktop) = capture_windows_desktop_rgba(TX_W, TX_H) {
            return desktop;
        }
        if let Some(fb) = compositor_fallback {
            return downsample_rgba(fb, TX_W, TX_H);
        }
    }
    generate_camera_frame(kind, frame_tick, TX_W, TX_H)
}

fn generate_camera_frame(kind: CapturePromptKind, tick: u32, w: u32, h: u32) -> RgbaSprite {
    let mut rgba = vec![255u8; (w as usize) * (h as usize) * 4];
    let shift = (tick.wrapping_mul(5)) as i32;
    let tint = if kind == CapturePromptKind::Screen {
        (40i32, 95i32, 210i32)
    } else {
        (120i32, 62i32, 224i32)
    };
    for y in 0..h {
        for x in 0..w {
            let off = ((y as usize * w as usize) + x as usize) * 4;
            let wave = (((x as i32 + y as i32 + shift) / 16) & 1) * 18;
            rgba[off] = ((tint.0 + wave) as u32).min(255) as u8;
            rgba[off + 1] = ((tint.1 + ((y * 80 / h) as i32)) as u32).min(255) as u8;
            rgba[off + 2] = ((tint.2 + ((x * 40 / w) as i32)) as u32).min(255) as u8;
            rgba[off + 3] = 255;
        }
    }
    RgbaSprite {
        width: w as usize,
        height: h as usize,
        rgba,
    }
}

#[cfg(target_os = "windows")]
fn capture_windows_desktop_rgba(dst_w: u32, dst_h: u32) -> Option<RgbaSprite> {
    use std::ffi::c_void;
    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }
    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [u32; 1],
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetDC(hwnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
    }
    #[link(name = "gdi32")]
    extern "system" {
        fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn CreateCompatibleBitmap(hdc: *mut c_void, w: i32, h: i32) -> *mut c_void;
        fn SelectObject(hdc: *mut c_void, obj: *mut c_void) -> *mut c_void;
        fn DeleteObject(obj: *mut c_void) -> i32;
        fn StretchBlt(
            hdc_dest: *mut c_void,
            x_dest: i32,
            y_dest: i32,
            w_dest: i32,
            h_dest: i32,
            hdc_src: *mut c_void,
            x_src: i32,
            y_src: i32,
            w_src: i32,
            h_src: i32,
            rop: u32,
        ) -> i32;
        fn GetDIBits(
            hdc: *mut c_void,
            hbmp: *mut c_void,
            start: u32,
            lines: u32,
            bits: *mut c_void,
            lpbmi: *mut BitmapInfo,
            usage: u32,
        ) -> i32;
    }

    const SRCCOPY: u32 = 0x00CC_0020;
    let sw = unsafe { GetSystemMetrics(0) };
    let sh = unsafe { GetSystemMetrics(1) };
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let screen_dc = unsafe { GetDC(std::ptr::null_mut()) };
    if screen_dc.is_null() {
        return None;
    }
    let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
    if mem_dc.is_null() {
        unsafe { ReleaseDC(std::ptr::null_mut(), screen_dc) };
        return None;
    }
    let bmp = unsafe { CreateCompatibleBitmap(screen_dc, dst_w as i32, dst_h as i32) };
    if bmp.is_null() {
        unsafe {
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
        }
        return None;
    }
    let prev = unsafe { SelectObject(mem_dc, bmp) };
    if prev.is_null() || (prev as isize) == -1 {
        unsafe {
            DeleteObject(bmp);
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
        }
        return None;
    }
    let blt_ok = unsafe {
        StretchBlt(
            mem_dc,
            0,
            0,
            dst_w as i32,
            dst_h as i32,
            screen_dc,
            0,
            0,
            sw,
            sh,
            SRCCOPY,
        )
    };
    unsafe {
        SelectObject(mem_dc, prev);
    }
    let buf_bytes = (dst_w as usize)
        .checked_mul(dst_h as usize)?
        .checked_mul(4)?;
    let mut bgra = vec![0u8; buf_bytes];
    let mut bmi = BitmapInfo {
        bmi_header: BitmapInfoHeader {
            bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            bi_width: dst_w as i32,
            bi_height: -(dst_h as i32),
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0,
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        },
        bmi_colors: [0],
    };
    let lines = if blt_ok != 0 {
        unsafe {
            GetDIBits(
                screen_dc,
                bmp,
                0,
                dst_h,
                bgra.as_mut_ptr() as *mut c_void,
                &mut bmi,
                0,
            )
        }
    } else {
        0
    };
    unsafe {
        DeleteObject(bmp);
        DeleteDC(mem_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);
    }
    if lines <= 0 {
        return None;
    }
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    Some(RgbaSprite {
        width: dst_w as usize,
        height: dst_h as usize,
        rgba: bgra,
    })
}

/// Convert packed RGBA into planar YUV420p (`Y`, then `U`, then `V`) BT.601 clamped.
pub fn rgba_to_yuv420p(sprite: &RgbaSprite) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let w = sprite.width;
    let h = sprite.height;
    let uv_w = w.div_ceil(2);
    let uv_h = h.div_ceil(2);
    let mut y_plane = vec![16u8; w * h];
    let mut u_plane = vec![128u8; uv_w * uv_h];
    let mut v_plane = vec![128u8; uv_w * uv_h];
    for py in 0..h {
        for px in 0..w {
            let off = (py * w + px) * 4;
            if off + 3 >= sprite.rgba.len() {
                continue;
            }
            let r = sprite.rgba[off] as i32;
            let g = sprite.rgba[off + 1] as i32;
            let b = sprite.rgba[off + 2] as i32;
            let y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            y_plane[py * w + px] = y.clamp(0, 255) as u8;
            if py % 2 == 0 && px % 2 == 0 {
                let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                let uv_idx = (py / 2) * uv_w + (px / 2);
                if uv_idx < u_plane.len() {
                    u_plane[uv_idx] = u.clamp(0, 255) as u8;
                    v_plane[uv_idx] = v.clamp(0, 255) as u8;
                }
            }
        }
    }
    (y_plane, u_plane, v_plane)
}

fn pad_sprite_to_macroblocks(sprite: &RgbaSprite) -> RgbaSprite {
    let orig_w = sprite.width.max(1);
    let orig_h = sprite.height.max(1);
    let padded_w = orig_w.div_ceil(16) * 16;
    let padded_h = orig_h.div_ceil(16) * 16;
    if sprite.width == padded_w && sprite.height == padded_h && sprite.rgba.len() >= padded_w * padded_h * 4 {
        return sprite.clone();
    }
    let mut rgba = vec![255u8; padded_w * padded_h * 4];
    if sprite.width > 0 && sprite.height > 0 {
        for py in 0..padded_h {
            let sy = py.min(sprite.height - 1);
            for px in 0..padded_w {
                let sx = px.min(sprite.width - 1);
                let s_off = (sy * sprite.width + sx) * 4;
                let d_off = (py * padded_w + px) * 4;
                if s_off + 3 < sprite.rgba.len() {
                    rgba[d_off..d_off + 4].copy_from_slice(&sprite.rgba[s_off..s_off + 4]);
                }
            }
        }
    }
    RgbaSprite {
        width: padded_w,
        height: padded_h,
        rgba,
    }
}

struct H264BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits_in_cur: u8,
}

impl H264BitWriter {
    fn new(cap: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(cap),
            cur: 0,
            bits_in_cur: 0,
        }
    }

    fn write_bit(&mut self, bit: u8) {
        self.cur = (self.cur << 1) | (bit & 1);
        self.bits_in_cur += 1;
        if self.bits_in_cur == 8 {
            self.bytes.push(self.cur);
            self.cur = 0;
            self.bits_in_cur = 0;
        }
    }

    fn write_bits(&mut self, val: u32, n: u8) {
        for i in (0..n).rev() {
            self.write_bit(((val >> i) & 1) as u8);
        }
    }

    fn write_ue(&mut self, val: u32) {
        let code_num = val + 1;
        let bits = 32 - code_num.leading_zeros() as u8;
        for _ in 0..(bits - 1) {
            self.write_bit(0);
        }
        self.write_bits(code_num, bits);
    }

    fn write_se(&mut self, val: i32) {
        let mapped = if val <= 0 {
            (-val * 2) as u32
        } else {
            (val * 2 - 1) as u32
        };
        self.write_ue(mapped);
    }

    fn byte_align_zero(&mut self) {
        while self.bits_in_cur != 0 {
            self.write_bit(0);
        }
    }

    fn write_aligned_bytes(&mut self, data: &[u8]) {
        self.byte_align_zero();
        self.bytes.extend_from_slice(data);
    }

    fn finish_rbsp(mut self) -> Vec<u8> {
        self.write_bit(1);
        self.byte_align_zero();
        self.bytes
    }
}

fn push_annexb_nal(out: &mut Vec<u8>, nal_header: u8, rbsp: &[u8]) {
    out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, nal_header]);
    let mut zero_run = 0u8;
    for &b in rbsp {
        if zero_run >= 2 && b <= 0x03 {
            out.push(0x03);
            zero_run = 0;
        }
        out.push(b);
        if b == 0 {
            zero_run = zero_run.saturating_add(1);
        } else {
            zero_run = 0;
        }
    }
}

/// Pure-Rust Constrained Baseline H.264 All-I `I_PCM` Annex-B frame encoder (SPS + PPS + IDR).
pub fn encode_h264_ipcm_baseline(sprite: &RgbaSprite) -> Vec<u8> {
    let orig_w = sprite.width.max(1);
    let orig_h = sprite.height.max(1);
    let padded = pad_sprite_to_macroblocks(sprite);
    let w = padded.width;
    let h = padded.height;
    let mb_w = (w / 16) as u32;
    let mb_h = (h / 16) as u32;
    let total_mbs = mb_w * mb_h;
    let level_idc = if total_mbs <= 1620 {
        30
    } else if total_mbs <= 3600 {
        31
    } else {
        40
    };
    let (y_p, u_p, v_p) = rgba_to_yuv420p(&padded);

    let mut sps = H264BitWriter::new(32);
    sps.write_bits(66, 8); // Baseline profile_idc
    sps.write_bits(0xC0, 8); // constraint_set0 + constraint_set1 (Constrained Baseline)
    sps.write_bits(level_idc, 8);
    sps.write_ue(0); // seq_parameter_set_id
    sps.write_ue(0); // log2_max_frame_num_minus4
    sps.write_ue(0); // pic_order_cnt_type
    sps.write_ue(0); // log2_max_pic_order_cnt_lsb_minus4
    sps.write_ue(0); // max_num_ref_frames
    sps.write_bit(0); // gaps_in_frame_num_value_allowed_flag
    sps.write_ue(mb_w - 1);
    sps.write_ue(mb_h - 1);
    sps.write_bit(1); // frame_mbs_only_flag
    sps.write_bit(0); // direct_8x8_inference_flag
    let crop_right = ((w - orig_w) / 2) as u32;
    let crop_bottom = ((h - orig_h) / 2) as u32;
    if crop_right > 0 || crop_bottom > 0 {
        sps.write_bit(1); // frame_cropping_flag
        sps.write_ue(0);
        sps.write_ue(crop_right);
        sps.write_ue(0);
        sps.write_ue(crop_bottom);
    } else {
        sps.write_bit(0);
    }
    sps.write_bit(0); // vui_parameters_present_flag
    let sps_rbsp = sps.finish_rbsp();

    let mut pps = H264BitWriter::new(16);
    pps.write_ue(0); // pic_parameter_set_id
    pps.write_ue(0); // seq_parameter_set_id
    pps.write_bit(0); // entropy_coding_mode_flag (CAVLC)
    pps.write_bit(0); // bottom_field_pic_order_in_frame_present_flag
    pps.write_ue(0); // num_slice_groups_minus1
    pps.write_ue(0); // num_ref_idx_l0_default_active_minus1
    pps.write_ue(0); // num_ref_idx_l1_default_active_minus1
    pps.write_bit(0); // weighted_pred_flag
    pps.write_bits(0, 2); // weighted_bipred_idc
    pps.write_se(0); // pic_init_qp_minus26
    pps.write_se(0); // pic_init_qs_minus26
    pps.write_se(0); // chroma_qp_index_offset
    pps.write_bit(0); // deblocking_filter_control_present_flag
    pps.write_bit(0); // constrained_intra_pred_flag
    pps.write_bit(0); // redundant_pic_cnt_present_flag
    let pps_rbsp = pps.finish_rbsp();

    let mut slice = H264BitWriter::new(w * h * 2 + 64);
    slice.write_ue(0); // first_mb_in_slice
    slice.write_ue(2); // slice_type = I
    slice.write_ue(0); // pic_parameter_set_id
    slice.write_bits(0, 4); // frame_num
    slice.write_ue(0); // idr_pic_id
    slice.write_bits(0, 4); // pic_order_cnt_lsb
    slice.write_bit(0); // no_output_of_prior_pics_flag
    slice.write_bit(0); // long_term_reference_flag
    slice.write_se(0); // slice_qp_delta

    let mut mb_luma = [0u8; 256];
    let mut mb_cb = [0u8; 64];
    let mut mb_cr = [0u8; 64];
    for mby in 0..mb_h as usize {
        for mbx in 0..mb_w as usize {
            slice.write_ue(25); // I_PCM
            for row in 0..16 {
                let src_off = (mby * 16 + row) * w + mbx * 16;
                mb_luma[row * 16..row * 16 + 16].copy_from_slice(&y_p[src_off..src_off + 16]);
            }
            for row in 0..8 {
                let c_off = (mby * 8 + row) * (w / 2) + mbx * 8;
                mb_cb[row * 8..row * 8 + 8].copy_from_slice(&u_p[c_off..c_off + 8]);
                mb_cr[row * 8..row * 8 + 8].copy_from_slice(&v_p[c_off..c_off + 8]);
            }
            slice.write_aligned_bytes(&mb_luma);
            slice.write_aligned_bytes(&mb_cb);
            slice.write_aligned_bytes(&mb_cr);
        }
    }
    let slice_rbsp = slice.finish_rbsp();

    let mut nal_stream = Vec::with_capacity(sps_rbsp.len() + pps_rbsp.len() + slice_rbsp.len() + 32);
    push_annexb_nal(&mut nal_stream, 0x67, &sps_rbsp);
    push_annexb_nal(&mut nal_stream, 0x68, &pps_rbsp);
    push_annexb_nal(&mut nal_stream, 0x65, &slice_rbsp);
    nal_stream
}

/// Persistent video encoder session avoiding per-frame re-initialization.
pub struct H264EncoderSession {
    #[cfg(feature = "h264")]
    encoder: Option<Box<openh264::encoder::Encoder>>,
    #[cfg(feature = "h264")]
    init_attempted: bool,
}

impl Default for H264EncoderSession {
    fn default() -> Self {
        Self::new()
    }
}

impl H264EncoderSession {
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "h264")]
            encoder: None,
            #[cfg(feature = "h264")]
            init_attempted: false,
        }
    }

    pub fn encode(&mut self, sprite: &RgbaSprite) -> Vec<u8> {
        #[cfg(feature = "h264")]
        {
            if !self.init_attempted {
                self.init_attempted = true;
                self.encoder = openh264::encoder::Encoder::new().ok().map(Box::new);
            }
            if let Some(enc) = self.encoder.as_deref_mut() {
                let padded = pad_sprite_to_macroblocks(sprite);
                let (y, u, v) = rgba_to_yuv420p(&padded);
                let yuv = openh264::formats::YUVSlices::new(
                    (&y, &u, &v),
                    (padded.width, padded.height),
                    (padded.width, padded.width / 2, padded.width / 2),
                );
                if let Ok(bs) = enc.encode(&yuv) {
                    return bs.to_vec();
                }
            }
        }
        encode_h264_ipcm_baseline(sprite)
    }
}

#[cfg(test)]
pub fn encode_rgba_frame_to_h264(sprite: &RgbaSprite) -> Vec<u8> {
    H264EncoderSession::new().encode(sprite)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse_html;
    use crate::layout::layout_document_with_frames;
    use crate::paint::{FontEngine, RgbaSprite};
    use crate::style::{compute_styles, Color};
    use std::collections::HashMap;
    use std::sync::Arc;

    #[test]
    fn selected_file_masks_os_path_and_respects_size_cap() {
        let dir = std::env::temp_dir();
        let file_path = dir.join("nihility_driver_upload_test.txt");
        std::fs::write(&file_path, b"hello nihility driver").unwrap();
        let picked = load_selected_file_bounded(&file_path).unwrap();
        let _ = std::fs::remove_file(&file_path);
        assert_eq!(picked.display_name, "nihility_driver_upload_test.txt");
        assert_eq!(picked.fake_path, r"C:\fakepath\nihility_driver_upload_test.txt");
        assert_eq!(picked.bytes, b"hello nihility driver");
    }

    #[test]
    fn exports_valid_compressed_pdf_with_boxes_text_and_images() {
        let html = r#"<html><body style="background:#101420;color:#ffffff"><h1>Nihility PDF Driver</h1><p>Vector export with embedded sprite.</p><img src="https://img.example/a.png" width="16" height="16"></body></html>"#;
        let doc = parse_html(html);
        let styles = compute_styles(&doc, &[]);
        let fonts = FontEngine::new();
        let mut imgs = HashMap::new();
        imgs.insert(
            "https://img.example/a.png".to_string(),
            Arc::new(RgbaSprite {
                width: 4,
                height: 4,
                rgba: [139, 92, 246, 255].repeat(16),
            }),
        );
        let mut layout = layout_document_with_frames(
            &doc,
            &styles,
            800.0,
            &fonts,
            None,
            &imgs,
            None,
            None,
            &HashMap::new(),
        );
        layout.page_bg = Color::rgb(16, 20, 32);
        let pdf = export_layout_to_pdf("Nihility PDF Test", &layout).unwrap();
        let text_view = String::from_utf8_lossy(&pdf);
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        assert!(text_view.contains("/Type /Catalog"));
        assert!(text_view.contains("/Subtype /Image"));
        assert!(text_view.contains("%%EOF"));
        assert!(pdf.len() <= MAX_PDF_OUTPUT_BYTES);
    }

    #[test]
    fn pure_rust_h264_ipcm_encoder_emits_valid_sps_pps_idr_annexb() {
        let frame = capture_video_frame(CapturePromptKind::Camera, None, 3);
        assert_eq!(frame.width, 320);
        assert_eq!(frame.height, 240);
        let h264 = encode_rgba_frame_to_h264(&frame);
        assert!(h264.starts_with(&[0x00, 0x00, 0x00, 0x01]));
        assert!(h264.windows(5).any(|w| w == [0, 0, 0, 1, 0x67] || (w[2] == 1 && (w[3] & 0x1F) == 7)));
        assert!(h264.windows(5).any(|w| w == [0, 0, 0, 1, 0x65] || (w[2] == 1 && (w[3] & 0x1F) == 5)));
        #[cfg(feature = "h264")]
        {
            use openh264::decoder::Decoder;
            let mut dec = Decoder::new().unwrap();
            let ipcm = encode_h264_ipcm_baseline(&frame);
            let decoded = dec.decode(&ipcm).unwrap();
            assert!(decoded.is_some());
        }
    }
}
