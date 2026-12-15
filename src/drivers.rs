use crate::layout::{BoxFragment, ImageFragment, LayoutOutput, TextFragment};
use crate::net::read_file_bounded;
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
        for px in frag.sprite.rgba.chunks_exact(4) {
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
                rgba: vec![139, 92, 246, 255].repeat(16),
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
}
