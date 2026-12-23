//! Minimal safe RAII FFI wrapper around `libpoppler-glib`.

use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr;

use gio::prelude::FileExt;

#[repr(C)]
struct PopplerDocumentRaw {
    _private: [u8; 0],
}

#[repr(C)]
struct PopplerPageRaw {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PopplerRect {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

extern "C" {
    fn poppler_document_new_from_file(
        uri: *const libc::c_char,
        password: *const libc::c_char,
        error: *mut *mut glib::ffi::GError,
    ) -> *mut PopplerDocumentRaw;
    fn poppler_document_get_n_pages(document: *mut PopplerDocumentRaw) -> libc::c_int;
    fn poppler_document_get_page(
        document: *mut PopplerDocumentRaw,
        index: libc::c_int,
    ) -> *mut PopplerPageRaw;
    fn poppler_document_get_title(document: *mut PopplerDocumentRaw) -> *mut libc::c_char;

    fn poppler_page_get_size(
        page: *mut PopplerPageRaw,
        width: *mut f64,
        height: *mut f64,
    );
    fn poppler_page_render(page: *mut PopplerPageRaw, cr: *mut cairo::ffi::cairo_t);
    fn poppler_page_get_text(page: *mut PopplerPageRaw) -> *mut libc::c_char;
    fn poppler_page_find_text(
        page: *mut PopplerPageRaw,
        text: *const libc::c_char,
    ) -> *mut glib::ffi::GList;
    fn poppler_rectangle_free(rect: *mut PopplerRect);
}

#[derive(Debug, Clone)]
pub enum OpenError {
    Encrypted,
    Other(String),
}

pub struct PdfDocument {
    raw: *mut PopplerDocumentRaw,
}

impl PdfDocument {
    pub fn open_path(path: &Path, password: Option<&str>) -> Result<Self, OpenError> {
        let gfile = gio::File::for_path(path);
        let uri_str = gfile.uri();
        let c_uri = CString::new(uri_str.as_str())
            .map_err(|e| OpenError::Other(format!("invalid URI: {e}")))?;
        let c_pw = match password {
            Some(pw) => Some(
                CString::new(pw).map_err(|e| OpenError::Other(format!("invalid password: {e}")))?,
            ),
            None => None,
        };
        let mut err: *mut glib::ffi::GError = ptr::null_mut();
        let raw = unsafe {
            poppler_document_new_from_file(
                c_uri.as_ptr(),
                c_pw.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                &mut err,
            )
        };
        if raw.is_null() {
            let (msg, code) = if !err.is_null() {
                unsafe {
                    let s = if (*err).message.is_null() {
                        "PDF を開けませんでした".to_string()
                    } else {
                        CStr::from_ptr((*err).message).to_string_lossy().into_owned()
                    };
                    let c = (*err).code;
                    glib::ffi::g_error_free(err);
                    (s, c)
                }
            } else {
                ("PDF を開けませんでした".to_string(), 0)
            };
            let lower = msg.to_ascii_lowercase();
            // POPPLER_ERROR_ENCRYPTED == 1
            if code == 1 || lower.contains("encrypted") || lower.contains("password") {
                return Err(OpenError::Encrypted);
            }
            return Err(OpenError::Other(msg));
        }
        Ok(Self { raw })
    }

    pub fn n_pages(&self) -> usize {
        unsafe { poppler_document_get_n_pages(self.raw).max(0) as usize }
    }

    pub fn title(&self) -> Option<String> {
        unsafe {
            let ptr = poppler_document_get_title(self.raw);
            if ptr.is_null() {
                return None;
            }
            let s = CStr::from_ptr(ptr).to_string_lossy().trim().to_string();
            glib::ffi::g_free(ptr as glib::ffi::gpointer);
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        }
    }

    pub fn page(&self, index: usize) -> Option<PdfPage> {
        if index >= self.n_pages() {
            return None;
        }
        let raw = unsafe { poppler_document_get_page(self.raw, index as libc::c_int) };
        if raw.is_null() {
            None
        } else {
            Some(PdfPage { raw })
        }
    }
}

impl Drop for PdfDocument {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                glib::gobject_ffi::g_object_unref(self.raw as *mut glib::gobject_ffi::GObject);
            }
        }
    }
}

pub struct PdfPage {
    raw: *mut PopplerPageRaw,
}

impl PdfPage {
    pub fn size(&self) -> (f64, f64) {
        let mut w = 0.0f64;
        let mut h = 0.0f64;
        unsafe {
            poppler_page_get_size(self.raw, &mut w, &mut h);
        }
        (w.max(1.0), h.max(1.0))
    }

    pub fn render(&self, cr: &cairo::Context) {
        unsafe {
            poppler_page_render(self.raw, cr.to_raw_none());
        }
    }

    pub fn text(&self) -> String {
        unsafe {
            let ptr = poppler_page_get_text(self.raw);
            if ptr.is_null() {
                return String::new();
            }
            let s = CStr::from_ptr(ptr).to_string_lossy().into_owned();
            glib::ffi::g_free(ptr as glib::ffi::gpointer);
            s
        }
    }

    /// Returns match rectangles converted to top-left Cairo page coordinates.
    pub fn find_text(&self, needle: &str) -> Vec<PopplerRect> {
        if needle.is_empty() {
            return Vec::new();
        }
        let Ok(c_needle) = CString::new(needle) else {
            return Vec::new();
        };
        let (_, page_h) = self.size();
        let mut out = Vec::new();
        unsafe {
            let list = poppler_page_find_text(self.raw, c_needle.as_ptr());
            let mut node = list;
            while !node.is_null() {
                let rptr = (*node).data as *mut PopplerRect;
                if !rptr.is_null() {
                    let r = *rptr;
                    out.push(pdf_rect_to_cairo(r, page_h));
                    poppler_rectangle_free(rptr);
                }
                node = (*node).next;
            }
            if !list.is_null() {
                glib::ffi::g_list_free(list);
            }
        }
        out
    }
}

impl Drop for PdfPage {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                glib::gobject_ffi::g_object_unref(self.raw as *mut glib::gobject_ffi::GObject);
            }
        }
    }
}

/// Converts PDF bottom-left origin coordinates to Cairo top-left origin coordinates.
pub fn pdf_rect_to_cairo(r: PopplerRect, page_height: f64) -> PopplerRect {
    PopplerRect {
        x1: r.x1,
        y1: page_height - r.y2,
        x2: r.x2,
        y2: page_height - r.y1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_pdf_rect_origin() {
        let r = PopplerRect {
            x1: 10.0,
            y1: 20.0,
            x2: 110.0,
            y2: 50.0,
        };
        let c = pdf_rect_to_cairo(r, 800.0);
        assert_eq!(c.x1, 10.0);
        assert_eq!(c.x2, 110.0);
        assert_eq!(c.y1, 750.0);
        assert_eq!(c.y2, 780.0);
    }
}
