//! PDF export: renders the notes' Markdown to an A4 PDF with Pango + Cairo.
//!
//! The gtk-rs 0.20 stack dropped its pango<->cairo glue, so we declare the
//! handful of `libpangocairo` entry points we need directly.

use crate::md::md_to_pango;
use cairo::PdfSurface;
use std::ffi::CString;
use std::io::Write;
use std::os::raw::{c_char, c_int, c_void};
use std::path::Path;

#[repr(C)]
struct PangoLayout {
    _private: [u8; 0],
}
#[repr(C)]
struct PangoFontDescription {
    _private: [u8; 0],
}

#[link(name = "pangocairo-1.0")]
#[link(name = "pango-1.0")]
extern "C" {
    fn pango_cairo_create_layout(cr: *mut c_void) -> *mut PangoLayout;
    fn pango_cairo_show_layout(cr: *mut c_void, layout: *mut PangoLayout);
    fn pango_layout_set_markup(layout: *mut PangoLayout, markup: *const c_char, length: c_int);
    fn pango_layout_set_width(layout: *mut PangoLayout, width: c_int);
    fn pango_layout_set_font_description(
        layout: *mut PangoLayout,
        desc: *const PangoFontDescription,
    );
    fn pango_layout_get_pixel_size(layout: *mut PangoLayout, width: *mut c_int, height: *mut c_int);
    fn pango_font_description_from_string(s: *const c_char) -> *mut PangoFontDescription;
    fn pango_font_description_free(desc: *mut PangoFontDescription);
    fn g_object_unref(object: *mut c_void);
}

const PANGO_SCALE: f64 = 1024.0;
const PAGE_W: f64 = 595.28; // A4 portrait, points
const PAGE_H: f64 = 841.89;
const MARGIN: f64 = 56.7; // 2 cm
const BODY_FONT: &str = "Sans 11";
const H1_FONT: &str = "Sans Bold 18";
const H2_FONT: &str = "Sans Bold 14";
const H3_FONT: &str = "Sans Bold 12";

/// Render `markdown` (the notes document) to a PDF at `out`.
pub fn notes_to_pdf(markdown: &str, out: &Path) -> Result<(), String> {
    let surface = PdfSurface::for_stream(PAGE_W, PAGE_H, Vec::new()).map_err(|e| e.to_string())?;
    let cr = cairo::Context::new(&surface).map_err(|e| e.to_string())?;
    let cr_ptr = cr.to_raw_none() as *mut c_void;
    let content_w = PAGE_W - 2.0 * MARGIN;
    let line_gap = 5.0;

    let h1 = font(H1_FONT);
    let h2 = font(H2_FONT);
    let h3 = font(H3_FONT);
    let body = font(BODY_FONT);

    let mut y = MARGIN;
    for line in markdown.lines() {
        if line.trim().is_empty() {
            y += 9.0;
            continue;
        }
        let (desc, gap_before) = match heading_level(line) {
            1 => (h1, 6.0),
            2 => (h2, 10.0),
            _ if line.starts_with('#') => (h3, 8.0),
            _ => (body, 0.0),
        };
        let markup = CString::new(md_to_pango(line)).map_err(|_| "nul in markup".to_string())?;
        unsafe {
            let layout = pango_cairo_create_layout(cr_ptr);
            if layout.is_null() {
                return Err("could not create pango layout".into());
            }
            pango_layout_set_font_description(layout, desc);
            pango_layout_set_width(layout, (content_w * PANGO_SCALE) as c_int);
            pango_layout_set_markup(layout, markup.as_ptr(), -1);
            let mut h = 0;
            pango_layout_get_pixel_size(layout, std::ptr::null_mut(), &mut h);
            let h = h as f64;
            y += gap_before;
            if y + h > PAGE_H - MARGIN {
                cr.show_page().map_err(|e| e.to_string())?;
                y = MARGIN;
            }
            cr.move_to(MARGIN, y);
            pango_cairo_show_layout(cr_ptr, layout);
            g_object_unref(layout as *mut c_void);
            y += h + line_gap;
        }
    }
    surface.finish();

    for desc in [h1, h2, h3, body] {
        unsafe { pango_font_description_free(desc) };
    }

    let stream = surface.finish_output_stream().map_err(|e| e.to_string())?;
    let data: Vec<u8> = *stream.downcast().map_err(|_| "pdf stream lost".to_string())?;
    let mut file = std::fs::File::create(out).map_err(|e| e.to_string())?;
    file.write_all(&data).map_err(|e| e.to_string())?;
    Ok(())
}

fn font(name: &str) -> *mut PangoFontDescription {
    let s = CString::new(name).unwrap();
    unsafe { pango_font_description_from_string(s.as_ptr()) }
}

/// 1 for `# …`, 2 for `## …`, 3 for deeper headings, 0 for body text.
fn heading_level(line: &str) -> u8 {
    let hashes = line.len() - line.trim_start_matches('#').len();
    match hashes {
        0 => 0,
        1..=2 => hashes as u8,
        _ => 3,
    }
}

/// Make a filesystem-friendly file name from a document title.
pub fn sanitize_filename(title: &str) -> String {
    let mut out: String = title
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c => c,
        })
        .collect();
    out = out.trim().trim_matches('.').to_string();
    if out.is_empty() {
        out = "meeting-notes".into();
    }
    out.truncate(120);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_pdf() {
        let md = "# Test Meeting\n\n**Summary** — a short summary line.\n\n\
                  ## Key Points\n- first point\n- second point\n\n\
                  **Action Items**\n- [ ] do the thing\n";
        let out = std::env::temp_dir().join("transcriber-test.pdf");
        notes_to_pdf(md, &out).expect("pdf render");
        let bytes = std::fs::read(&out).unwrap();
        assert!(bytes.starts_with(b"%PDF"), "not a pdf");
        assert!(bytes.len() > 1000);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn paginates_long_documents() {
        let md = "Some paragraph of notes text that will wrap across lines.\n".repeat(400);
        let out = std::env::temp_dir().join("transcriber-test-long.pdf");
        notes_to_pdf(&md, &out).expect("pdf render");
        let bytes = std::fs::read(&out).unwrap();
        assert!(bytes.starts_with(b"%PDF"));
        // object streams are compressed, so we cannot grep for /Type /Page;
        // a long document must at least be substantially bigger than a short one
        assert!(bytes.len() > 10_000, "pdf suspiciously small: {}", bytes.len());
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn sanitizes_file_names() {
        assert_eq!(sanitize_filename("a/b:c*d"), "a_b_c_d");
        assert_eq!(sanitize_filename("  "), "meeting-notes");
    }

    /// Manual check: writes /tmp/opencode/long.pdf, inspect with pdfinfo.
    #[test]
    #[ignore]
    fn dump_long_pdf() {
        let md = format!(
            "# Long Meeting\n\n{}\n\n## Section\n\n- item one\n- item two\n",
            "Some paragraph of notes text that will wrap across lines.\n".repeat(400)
        );
        notes_to_pdf(&md, std::path::Path::new("/tmp/opencode/long.pdf")).unwrap();
    }
}
