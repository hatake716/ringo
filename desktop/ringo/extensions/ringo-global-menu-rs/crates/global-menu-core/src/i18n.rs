//! Gettext (`global-menu` domain) helpers matching `pulsar-orbit-i18n.patch`.

use std::ffi::{CStr, CString};
use std::path::Path;
use std::sync::Mutex;

const DOMAIN: &[u8] = b"global-menu\0";
const APP_NAME_CTX: &[u8] = b"application name\0";

static BOUND_LOCALE_DIR: Mutex<Option<String>> = Mutex::new(None);

extern "C" {
    fn bindtextdomain(
        domainname: *const libc::c_char,
        dirname: *const libc::c_char,
    ) -> *mut libc::c_char;
    fn bind_textdomain_codeset(
        domainname: *const libc::c_char,
        codeset: *const libc::c_char,
    ) -> *mut libc::c_char;
}

/// Bind the `global-menu` gettext domain to `locale_dir` (idempotent per path).
pub fn init_i18n(locale_dir: &Path) {
    let dir_str = locale_dir.to_string_lossy().into_owned();
    let mut guard = BOUND_LOCALE_DIR
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.as_deref() == Some(dir_str.as_str()) {
        return;
    }
    if let Ok(c_dir) = CString::new(dir_str.as_str()) {
        unsafe {
            bindtextdomain(DOMAIN.as_ptr() as *const libc::c_char, c_dir.as_ptr());
            bind_textdomain_codeset(
                DOMAIN.as_ptr() as *const libc::c_char,
                b"UTF-8\0".as_ptr() as *const libc::c_char,
            );
        }
        *guard = Some(dir_str);
    }
}

/// Translate `msgid` in the `global-menu` domain, falling back to `msgid`.
pub fn tr(msgid: &str) -> String {
    if msgid.is_empty() {
        return String::new();
    }
    let Ok(c_msg) = CString::new(msgid) else {
        return msgid.to_string();
    };
    unsafe {
        let ptr = glib::ffi::g_dgettext(DOMAIN.as_ptr() as *const libc::c_char, c_msg.as_ptr());
        if ptr.is_null() {
            return msgid.to_string();
        }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

/// Translate singular/plural `msgid` in the `global-menu` domain via `g_dngettext`.
pub fn ntr(singular: &str, plural: &str, n: u32) -> String {
    let (Ok(c_sing), Ok(c_plur)) = (CString::new(singular), CString::new(plural)) else {
        return if n == 1 {
            singular.to_string()
        } else {
            plural.to_string()
        };
    };
    unsafe {
        let ptr = glib::ffi::g_dngettext(
            DOMAIN.as_ptr() as *const libc::c_char,
            c_sing.as_ptr(),
            c_plur.as_ptr(),
            n as libc::c_ulong,
        );
        if ptr.is_null() {
            return if n == 1 {
                singular.to_string()
            } else {
                plural.to_string()
            };
        }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

/// Translate an application display name using the `"application name"` gettext context.
pub fn tr_app(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    let Ok(c_name) = CString::new(name) else {
        return name.to_string();
    };
    unsafe {
        let ptr = glib::ffi::g_dpgettext2(
            DOMAIN.as_ptr() as *const libc::c_char,
            APP_NAME_CTX.as_ptr() as *const libc::c_char,
            c_name.as_ptr(),
        );
        if ptr.is_null() {
            return name.to_string();
        }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

/// Translate `template` first, then substitute `{0}`, `{1}`, ... in a single pass.
pub fn format_warning(template: &str, args: &[&str]) -> String {
    let translated = tr(template);
    let mut out = String::with_capacity(translated.len());
    let bytes = translated.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == b'}' {
                if let Ok(idx) = translated[i + 1..j].parse::<usize>() {
                    if let Some(val) = args.get(idx) {
                        out.push_str(val);
                    }
                    i = j + 1;
                    continue;
                }
            }
        }
        let ch = translated[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_strings_never_return_po_header() {
        assert_eq!(tr(""), "");
        assert_eq!(tr_app(""), "");
    }

    #[test]
    fn format_warning_translates_and_substitutes_single_pass() {
        let formatted = format_warning(
            "\"app\" ({0}) must equal the filename stem (\"{1}\")",
            &["\"{1}\"", "gimp"],
        );
        assert_eq!(
            formatted,
            "\"app\" (\"{1}\") must equal the filename stem (\"gimp\")"
        );
    }

    #[test]
    fn ntr_picks_english_plural_without_catalog() {
        assert_eq!(ntr("{n} item", "{n} items", 1), "{n} item");
        assert_eq!(ntr("{n} item", "{n} items", 2), "{n} items");
    }
}
