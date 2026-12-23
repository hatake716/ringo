//! Gettext (`notchnux` domain) translation helpers matching `pulsar-notch-ja.po`.

use std::ffi::{CStr, CString};
use std::path::Path;
use std::sync::OnceLock;

const DOMAIN: &[u8] = b"notchnux\0";
static LOCALE_INIT: OnceLock<String> = OnceLock::new();

extern "C" {
    fn bindtextdomain(
        domainname: *const libc::c_char,
        dirname: *const libc::c_char,
    ) -> *mut libc::c_char;
    fn bind_textdomain_codeset(
        domainname: *const libc::c_char,
        codeset: *const libc::c_char,
    ) -> *mut libc::c_char;
    fn dgettext(
        domainname: *const libc::c_char,
        msgid: *const libc::c_char,
    ) -> *mut libc::c_char;
}

/// Bind the `notchnux` gettext textdomain to `locale_dir` (idempotent).
pub fn init_i18n(locale_dir: &Path) {
    LOCALE_INIT.get_or_init(|| {
        let dir_str = locale_dir.to_string_lossy().into_owned();
        if let Ok(c_dir) = CString::new(dir_str.as_str()) {
            unsafe {
                bindtextdomain(DOMAIN.as_ptr() as *const libc::c_char, c_dir.as_ptr());
                bind_textdomain_codeset(
                    DOMAIN.as_ptr() as *const libc::c_char,
                    b"UTF-8\0".as_ptr() as *const libc::c_char,
                );
            }
        }
        dir_str
    });
}

/// Translate `msgid` in the `notchnux` domain, falling back to `msgid`.
pub fn tr(msgid: &str) -> String {
    let Ok(c_msg) = CString::new(msgid) else {
        return msgid.to_string();
    };
    unsafe {
        let ptr = dgettext(DOMAIN.as_ptr() as *const libc::c_char, c_msg.as_ptr());
        if ptr.is_null() {
            return msgid.to_string();
        }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

/// Translate a `{0}` / `{1}` formatted template string.
pub fn tr_fmt(msgid: &str, args: &[&str]) -> String {
    let mut out = tr(msgid);
    for (idx, val) in args.iter().enumerate() {
        let placeholder = format!("{{{idx}}}");
        out = out.replace(&placeholder, val);
    }
    out
}

/// Translate a `{name}` template string (e.g. `{count}`).
pub fn tr_named(msgid: &str, key: &str, val: &str) -> String {
    let placeholder = format!("{{{key}}}");
    tr(msgid).replace(&placeholder, val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tr_falls_back_to_msgid_when_untranslated() {
        assert_eq!(tr("NotchNux Test Untranslated Key"), "NotchNux Test Untranslated Key");
        assert_eq!(
            tr_fmt("Staged {0} file(s) in Shelf", &["3"]),
            "Staged 3 file(s) in Shelf"
        );
        assert_eq!(tr_named("{count} files", "count", "4"), "4 files");
    }
}
