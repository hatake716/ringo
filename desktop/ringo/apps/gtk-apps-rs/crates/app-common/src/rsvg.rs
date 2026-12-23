//! Minimal safe wrapper around librsvg-2.0 for vector SVG validation and Cairo/Texture rendering.

use std::ptr;

use glib::translate::from_glib_full;

#[repr(C)]
struct RsvgHandleOpaque {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RsvgRectangle {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[link(name = "rsvg-2")]
extern "C" {
    fn rsvg_handle_new_from_data(
        data: *const u8,
        data_len: usize,
        error: *mut *mut glib::ffi::GError,
    ) -> *mut RsvgHandleOpaque;

    fn rsvg_handle_set_stylesheet(
        handle: *mut RsvgHandleOpaque,
        css: *const u8,
        css_len: usize,
        error: *mut *mut glib::ffi::GError,
    ) -> glib::ffi::gboolean;

    fn rsvg_handle_get_intrinsic_size_in_pixels(
        handle: *mut RsvgHandleOpaque,
        out_width: *mut f64,
        out_height: *mut f64,
    ) -> glib::ffi::gboolean;

    fn rsvg_handle_render_document(
        handle: *mut RsvgHandleOpaque,
        cr: *mut libc::c_void,
        viewport: *const RsvgRectangle,
        error: *mut *mut glib::ffi::GError,
    ) -> glib::ffi::gboolean;
}

/// Safe handle owning a `librsvg` `RsvgHandle`.
pub struct Handle {
    ptr: *mut RsvgHandleOpaque,
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                glib::gobject_ffi::g_object_unref(self.ptr as *mut glib::gobject_ffi::GObject);
            }
        }
    }
}

impl Handle {
    /// Parse an SVG payload in memory.
    pub fn from_data(data: &[u8]) -> Result<Self, glib::Error> {
        let mut error: *mut glib::ffi::GError = ptr::null_mut();
        let ptr = unsafe { rsvg_handle_new_from_data(data.as_ptr(), data.len(), &mut error) };
        if ptr.is_null() {
            return Err(unsafe { from_glib_full(error) });
        }
        Ok(Self { ptr })
    }

    /// Apply a CSS stylesheet overlay before rendering.
    pub fn set_stylesheet(&self, css: &str) -> Result<(), glib::Error> {
        let mut error: *mut glib::ffi::GError = ptr::null_mut();
        let ok = unsafe {
            rsvg_handle_set_stylesheet(self.ptr, css.as_ptr(), css.len(), &mut error)
        };
        if ok == 0 {
            return Err(unsafe { from_glib_full(error) });
        }
        Ok(())
    }

    /// Query intrinsic pixel dimensions if specified on the SVG root.
    pub fn intrinsic_size_in_pixels(&self) -> Option<(f64, f64)> {
        let mut w = 0.0_f64;
        let mut h = 0.0_f64;
        let ok = unsafe { rsvg_handle_get_intrinsic_size_in_pixels(self.ptr, &mut w, &mut h) };
        if ok == 0 {
            None
        } else {
            Some((w, h))
        }
    }

    /// Render the SVG document onto a Cairo context at `(width, height)`.
    pub fn render_document(
        &self,
        cr: &gtk::cairo::Context,
        width: f64,
        height: f64,
    ) -> Result<(), glib::Error> {
        let rect = RsvgRectangle {
            x: 0.0,
            y: 0.0,
            width,
            height,
        };
        let mut error: *mut glib::ffi::GError = ptr::null_mut();
        let ok = unsafe {
            rsvg_handle_render_document(
                self.ptr,
                cr.to_raw_none() as *mut libc::c_void,
                &rect,
                &mut error,
            )
        };
        if ok == 0 {
            return Err(unsafe { from_glib_full(error) });
        }
        Ok(())
    }
}

/// Rasterize SVG bytes into a `gdk::MemoryTexture` of `(width, height)` logical pixels.
pub fn texture_from_svg_bytes(
    data: &[u8],
    width: i32,
    height: i32,
) -> Result<gtk::gdk::MemoryTexture, String> {
    let handle = Handle::from_data(data).map_err(|e| format!("SVG parse error: {e}"))?;
    let mut surface = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, width, height)
        .map_err(|e| format!("Cairo surface error: {e}"))?;
    {
        let cr = gtk::cairo::Context::new(&surface)
            .map_err(|e| format!("Cairo context error: {e}"))?;
        handle
            .render_document(&cr, width as f64, height as f64)
            .map_err(|e| format!("SVG render error: {e}"))?;
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let raw = surface
        .data()
        .map_err(|e| format!("Cairo surface data error: {e}"))?;
    let bytes = glib::Bytes::from(&*raw);
    Ok(gtk::gdk::MemoryTexture::new(
        width,
        height,
        gtk::gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &bytes,
        stride,
    ))
}
