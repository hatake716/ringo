//! Shared GTK4 / libadwaita UI construction helpers for NixOS desktop apps.

pub mod rsvg;

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;

/// Create a `gtk::Label` with consistent alignment, wrapping, ellipsize, and CSS classes.
pub fn make_label(
    text: &str,
    css_classes: &str,
    wrap: bool,
    selectable: bool,
    ellipsize: bool,
) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.set_xalign(0.0);
    lbl.set_wrap(wrap);
    if wrap {
        lbl.set_wrap_mode(pango::WrapMode::WordChar);
    }
    lbl.set_selectable(selectable);
    if ellipsize {
        lbl.set_ellipsize(pango::EllipsizeMode::End);
    }
    for cls in css_classes.split_whitespace() {
        lbl.add_css_class(cls);
    }
    lbl
}

/// Create a `gtk::Box` with orientation, spacing, and whitespace-separated CSS classes.
pub fn make_box(vertical: bool, spacing: i32, css_classes: &str) -> gtk::Box {
    let orient = if vertical {
        gtk::Orientation::Vertical
    } else {
        gtk::Orientation::Horizontal
    };
    let bx = gtk::Box::new(orient, spacing);
    for cls in css_classes.split_whitespace() {
        bx.add_css_class(cls);
    }
    bx
}

/// Remove all children from any GTK4 widget container supporting `ListBox` or `Box`.
pub fn clear_listbox(lb: &gtk::ListBox) {
    while let Some(child) = lb.first_child() {
        lb.remove(&child);
    }
}

/// Remove all children from a `gtk::Box`.
pub fn clear_box(bx: &gtk::Box) {
    while let Some(child) = bx.first_child() {
        bx.remove(&child);
    }
}

/// Create a framed monospace `gtk::TextView` wrapped in a `gtk::ScrolledWindow`.
pub fn make_text_editor(editable: bool, min_height: i32) -> (gtk::ScrolledWindow, gtk::TextView) {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_hexpand(true);
    scroll.set_min_content_height(min_height);
    scroll.add_css_class("mm-editor-frame");

    let tv = gtk::TextView::new();
    tv.set_editable(editable);
    tv.set_cursor_visible(editable);
    tv.set_wrap_mode(gtk::WrapMode::WordChar);
    tv.set_monospace(true);
    tv.add_css_class("mm-editor");
    scroll.set_child(Some(&tv));
    (scroll, tv)
}

/// Read the entire UTF-8 text of a `gtk::TextView`.
pub fn get_textview_text(tv: &gtk::TextView) -> String {
    let buf = tv.buffer();
    let (start, end) = buf.bounds();
    buf.text(&start, &end, false).to_string()
}

/// Replace the entire text buffer of a `gtk::TextView`.
pub fn set_textview_text(tv: &gtk::TextView, text: &str) {
    tv.buffer().set_text(text);
}

/// Present a modal error dialog with a single "OK" response.
pub fn show_error_dialog(parent: Option<&adw::ApplicationWindow>, heading: &str, body: &str) {
    let dlg = adw::AlertDialog::new(Some(heading), Some(body));
    dlg.add_response("ok", "閉じる");
    dlg.set_default_response(Some("ok"));
    if let Some(win) = parent {
        dlg.present(Some(win));
    } else {
        dlg.present(None::<&gtk::Widget>);
    }
}

/// Validate a CSS string through GTK4's `CssProvider`, returning any parse errors.
pub fn validate_css(css: &str) -> Result<(), Vec<String>> {
    let prov = gtk::CssProvider::new();
    let errors: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let errs_clone = errors.clone();
    prov.connect_parsing_error(move |_p, _section, err| {
        errs_clone.borrow_mut().push(err.message().to_string());
    });
    prov.load_from_string(css);
    let captured = errors.borrow().clone();
    if captured.is_empty() {
        Ok(())
    } else {
        Err(captured)
    }
}
