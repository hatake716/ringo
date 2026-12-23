//! C ABI for the Strata Python adapter. An open handle may be shared by
//! concurrent calls and must outlive each call and all borrowed st_text views.
//! Buffer-returning calls transfer ownership to st_free; on error they return
//! null and st_error describes the failure on the calling thread.
mod split;
mod tokenizer;

use std::cell::RefCell;
use std::ffi::{c_char, CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::{ptr, slice, str};
use tokenizer::Tokenizer;

thread_local! {
    static ERROR: RefCell<CString> = RefCell::new(CString::default());
}

fn checked<T: Copy>(fallback: T, call: impl FnOnce() -> Result<T, String>) -> T {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(Ok(value)) => value,
        other => {
            let message = match other {
                Ok(Err(e)) => e,
                _ => "native tokenizer panicked".into(),
            };
            ERROR.with(|last| {
                *last.borrow_mut() = CString::new(message.replace('\0', "\\0")).unwrap()
            });
            fallback
        }
    }
}

#[repr(C)]
pub struct Buffer {
    data: *mut u8,
    len: usize,
}

impl Buffer {
    fn new(data: Vec<u8>) -> *mut Buffer {
        let slice = data.into_boxed_slice();
        let len = slice.len();
        let data = Box::into_raw(slice) as *mut u8;
        Box::into_raw(Box::new(Buffer { data, len }))
    }
}

unsafe fn input<'a, T>(p: *const T, n: usize) -> Result<&'a [T], String> {
    if n == 0 {
        Ok(&[])
    } else if p.is_null() || n > isize::MAX as usize / size_of::<T>() {
        Err("invalid native input slice".into())
    } else {
        Ok(slice::from_raw_parts(p, n))
    }
}

unsafe fn handle<'a>(h: *const Tokenizer) -> Result<&'a Tokenizer, String> {
    h.as_ref().ok_or_else(|| "null tokenizer handle".into())
}

#[no_mangle]
pub extern "C" fn st_error() -> *const c_char {
    ERROR.with(|e| e.borrow().as_ptr())
}

#[no_mangle]
pub unsafe extern "C" fn st_open(directory: *const c_char) -> *mut Tokenizer {
    checked(ptr::null_mut(), || {
        if directory.is_null() {
            return Err("null tokenizer directory".into());
        }
        let path = Path::new(OsStr::from_bytes(CStr::from_ptr(directory).to_bytes()));
        Tokenizer::open(path).map(|tokenizer| Box::into_raw(Box::new(tokenizer)))
    })
}

#[no_mangle]
pub unsafe extern "C" fn st_close(h: *mut Tokenizer) {
    if !h.is_null() {
        drop(Box::from_raw(h));
    }
}

#[no_mangle]
pub unsafe extern "C" fn st_free(buf: *mut Buffer) {
    if !buf.is_null() {
        let buf = Box::from_raw(buf);
        drop(Box::from_raw(ptr::slice_from_raw_parts_mut(
            buf.data, buf.len,
        )));
    }
}

#[no_mangle]
pub unsafe extern "C" fn st_len(h: *const Tokenizer) -> usize {
    checked(0, || Ok(handle(h)?.len()))
}

#[no_mangle]
pub unsafe extern "C" fn st_lookup(h: *const Tokenizer, key: *const u8, n: usize) -> i64 {
    checked(-1, || {
        let key = str::from_utf8(input(key, n)?).map_err(|e| e.to_string())?;
        Ok(handle(h)?.lookup(key).map_or(-1, i64::from))
    })
}

#[no_mangle]
pub unsafe extern "C" fn st_type(h: *const Tokenizer, id: u32) -> i32 {
    checked(-1, || Ok(handle(h)?.token_type(id).map_or(-1, i32::from)))
}

#[no_mangle]
pub unsafe extern "C" fn st_text(h: *const Tokenizer, id: u32, len: *mut usize) -> *const u8 {
    checked(ptr::null(), || {
        let len = len.as_mut().ok_or("null text length")?;
        let text = handle(h)?
            .text(id)
            .ok_or_else(|| format!("invalid token id {id}"))?;
        *len = text.len();
        Ok(text.as_ptr())
    })
}

#[no_mangle]
pub unsafe extern "C" fn st_specials(h: *const Tokenizer) -> *mut Buffer {
    checked(ptr::null_mut(), || {
        let data = handle(h)?
            .specials()
            .iter()
            .flat_map(|id| id.to_le_bytes())
            .collect();
        Ok(Buffer::new(data))
    })
}

#[no_mangle]
pub unsafe extern "C" fn st_bytes(h: *const Tokenizer, id: u32) -> *mut Buffer {
    checked(ptr::null_mut(), || {
        let mut bytes = Vec::new();
        handle(h)?.append_bytes(id, &mut bytes)?;
        Ok(Buffer::new(bytes))
    })
}

#[no_mangle]
pub unsafe extern "C" fn st_decode(h: *const Tokenizer, ids: *const u32, n: usize) -> *mut Buffer {
    checked(ptr::null_mut(), || {
        let tokenizer = handle(h)?;
        let mut bytes = Vec::with_capacity(n);
        for &id in input(ids, n)? {
            tokenizer.append_bytes(id, &mut bytes)?;
        }
        Ok(Buffer::new(bytes))
    })
}

#[no_mangle]
pub unsafe extern "C" fn st_encode(
    h: *const Tokenizer,
    text: *const u8,
    n: usize,
    special: bool,
    spans: *const i64,
    n_pairs: usize,
    marked: bool,
) -> *mut Buffer {
    checked(ptr::null_mut(), || {
        let text = str::from_utf8(input(text, n)?).map_err(|e| e.to_string())?;
        let spans = input(spans, n_pairs.checked_mul(2).ok_or("too many plain spans")?)?;
        let encoding = handle(h)?.encode(text, special, spans, marked)?;
        let mut data = Vec::with_capacity(4 + 4 * encoding.ids.len() + 8 * encoding.marks.len());
        data.extend((encoding.ids.len() as u32).to_le_bytes());
        for id in encoding.ids {
            data.extend(id.to_le_bytes());
        }
        for (end, count) in encoding.marks {
            data.extend(end.to_le_bytes());
            data.extend(count.to_le_bytes());
        }
        Ok(Buffer::new(data))
    })
}
