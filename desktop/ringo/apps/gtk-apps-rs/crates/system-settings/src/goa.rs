//! Minimal safe FFI wrapper around `libgoa-1.0` and `libgoa-backend-1.0`
//! for native GTK4/libadwaita account addition and credential refresh.

use std::ffi::{CStr, CString};
use std::ptr::{self, NonNull};

use glib::translate::{from_glib_full, FromGlib, ToGlibPtr};

use crate::helpers;

pub const FEATURE_BRANDED: u32 = 1 << 1;
pub const FEATURE_MAIL: u32 = 1 << 2;
pub const FEATURE_CALENDAR: u32 = 1 << 3;
pub const FEATURE_CONTACTS: u32 = 1 << 4;
pub const FEATURE_CHAT: u32 = 1 << 5;
pub const FEATURE_PHOTOS: u32 = 1 << 7;
pub const FEATURE_FILES: u32 = 1 << 8;
pub const FEATURE_TICKETING: u32 = 1 << 9;

const GOA_ERROR_NOT_SUPPORTED: i32 = 1;
const GOA_ERROR_DIALOG_DISMISSED: i32 = 2;
const GOA_ERROR_ACCOUNT_EXISTS: i32 = 3;
const GOA_ERROR_NOT_AUTHORIZED: i32 = 4;
const GOA_ERROR_SSL: i32 = 5;

#[repr(C)]
struct GoaClientRaw {
    _private: [u8; 0],
}

#[repr(C)]
struct GoaObjectRaw {
    _private: [u8; 0],
}

#[repr(C)]
struct GoaProviderRaw {
    _private: [u8; 0],
}

#[link(name = "goa-1.0")]
extern "C" {
    fn goa_error_quark() -> glib::ffi::GQuark;

    fn goa_client_new(
        cancellable: *mut gio::ffi::GCancellable,
        callback: gio::ffi::GAsyncReadyCallback,
        user_data: glib::ffi::gpointer,
    );

    fn goa_client_new_finish(
        res: *mut gio::ffi::GAsyncResult,
        error: *mut *mut glib::ffi::GError,
    ) -> *mut GoaClientRaw;

    fn goa_client_lookup_by_id(
        self_: *mut GoaClientRaw,
        id: *const libc::c_char,
    ) -> *mut GoaObjectRaw;
}

#[link(name = "goa-backend-1.0")]
extern "C" {
    fn goa_provider_get_all(
        callback: gio::ffi::GAsyncReadyCallback,
        user_data: glib::ffi::gpointer,
    );

    fn goa_provider_get_all_finish(
        out_providers: *mut *mut glib::ffi::GList,
        result: *mut gio::ffi::GAsyncResult,
        error: *mut *mut glib::ffi::GError,
    ) -> glib::ffi::gboolean;

    fn goa_provider_get_for_provider_type(
        provider_type: *const libc::c_char,
    ) -> *mut GoaProviderRaw;

    fn goa_provider_get_provider_type(self_: *mut GoaProviderRaw) -> *const libc::c_char;

    fn goa_provider_get_provider_name(
        self_: *mut GoaProviderRaw,
        object: *mut GoaObjectRaw,
    ) -> *mut libc::c_char;

    fn goa_provider_get_provider_icon(
        self_: *mut GoaProviderRaw,
        object: *mut GoaObjectRaw,
    ) -> *mut gio::ffi::GIcon;

    fn goa_provider_get_provider_features(self_: *mut GoaProviderRaw) -> u32;

    fn goa_provider_add_account(
        self_: *mut GoaProviderRaw,
        client: *mut GoaClientRaw,
        parent: *mut gtk::ffi::GtkWidget,
        cancellable: *mut gio::ffi::GCancellable,
        callback: gio::ffi::GAsyncReadyCallback,
        user_data: glib::ffi::gpointer,
    );

    fn goa_provider_add_account_finish(
        self_: *mut GoaProviderRaw,
        result: *mut gio::ffi::GAsyncResult,
        error: *mut *mut glib::ffi::GError,
    ) -> *mut GoaObjectRaw;

    fn goa_provider_refresh_account(
        self_: *mut GoaProviderRaw,
        client: *mut GoaClientRaw,
        object: *mut GoaObjectRaw,
        parent: *mut gtk::ffi::GtkWidget,
        cancellable: *mut gio::ffi::GCancellable,
        callback: gio::ffi::GAsyncReadyCallback,
        user_data: glib::ffi::gpointer,
    );

    fn goa_provider_refresh_account_finish(
        self_: *mut GoaProviderRaw,
        result: *mut gio::ffi::GAsyncResult,
        error: *mut *mut glib::ffi::GError,
    ) -> glib::ffi::gboolean;
}

pub struct GoaClient(NonNull<GoaClientRaw>);

impl Clone for GoaClient {
    fn clone(&self) -> Self {
        unsafe {
            glib::gobject_ffi::g_object_ref(self.0.as_ptr() as *mut glib::gobject_ffi::GObject);
        }
        Self(self.0)
    }
}

impl Drop for GoaClient {
    fn drop(&mut self) {
        unsafe {
            glib::gobject_ffi::g_object_unref(self.0.as_ptr() as *mut glib::gobject_ffi::GObject);
        }
    }
}

impl GoaClient {
    unsafe fn from_full(ptr: *mut GoaClientRaw) -> Option<Self> {
        NonNull::new(ptr).map(Self)
    }

    pub fn new_async<F>(cancellable: Option<&gio::Cancellable>, callback: F)
    where
        F: FnOnce(Result<GoaClient, glib::Error>) + 'static,
    {
        let boxed: Box<Box<dyn FnOnce(Result<GoaClient, glib::Error>)>> =
            Box::new(Box::new(callback));
        let user_data = Box::into_raw(boxed) as glib::ffi::gpointer;

        unsafe extern "C" fn on_ready(
            _source: *mut glib::gobject_ffi::GObject,
            res: *mut gio::ffi::GAsyncResult,
            user_data: glib::ffi::gpointer,
        ) {
            let cb = Box::from_raw(
                user_data as *mut Box<dyn FnOnce(Result<GoaClient, glib::Error>)>,
            );
            let mut error: *mut glib::ffi::GError = ptr::null_mut();
            let raw = goa_client_new_finish(res, &mut error);
            if !error.is_null() {
                cb(Err(from_glib_full(error)));
                return;
            }
            match GoaClient::from_full(raw) {
                Some(client) => cb(Ok(client)),
                None => cb(Err(glib::Error::new(
                    gio::IOErrorEnum::Failed,
                    "オンラインアカウントサービスへの接続に失敗しました",
                ))),
            }
        }

        unsafe {
            goa_client_new(cancellable.to_glib_none().0, Some(on_ready), user_data);
        }
    }

    pub fn lookup_by_id(&self, id: &str) -> Option<GoaObject> {
        let c_id = CString::new(id).ok()?;
        let raw = unsafe { goa_client_lookup_by_id(self.0.as_ptr(), c_id.as_ptr()) };
        unsafe { GoaObject::from_full(raw) }
    }
}

pub struct GoaObject(NonNull<GoaObjectRaw>);

impl Clone for GoaObject {
    fn clone(&self) -> Self {
        unsafe {
            glib::gobject_ffi::g_object_ref(self.0.as_ptr() as *mut glib::gobject_ffi::GObject);
        }
        Self(self.0)
    }
}

impl Drop for GoaObject {
    fn drop(&mut self) {
        unsafe {
            glib::gobject_ffi::g_object_unref(self.0.as_ptr() as *mut glib::gobject_ffi::GObject);
        }
    }
}

impl GoaObject {
    unsafe fn from_full(ptr: *mut GoaObjectRaw) -> Option<Self> {
        NonNull::new(ptr).map(Self)
    }
}

pub struct GoaProvider(NonNull<GoaProviderRaw>);

impl Clone for GoaProvider {
    fn clone(&self) -> Self {
        unsafe {
            glib::gobject_ffi::g_object_ref(self.0.as_ptr() as *mut glib::gobject_ffi::GObject);
        }
        Self(self.0)
    }
}

impl Drop for GoaProvider {
    fn drop(&mut self) {
        unsafe {
            glib::gobject_ffi::g_object_unref(self.0.as_ptr() as *mut glib::gobject_ffi::GObject);
        }
    }
}

struct AddAccountCtx {
    provider: GoaProvider,
    _client: GoaClient,
    callback: Box<dyn FnOnce(Result<(), glib::Error>)>,
}

struct RefreshAccountCtx {
    provider: GoaProvider,
    _client: GoaClient,
    _object: GoaObject,
    callback: Box<dyn FnOnce(Result<(), glib::Error>)>,
}

impl GoaProvider {
    unsafe fn from_full(ptr: *mut GoaProviderRaw) -> Option<Self> {
        NonNull::new(ptr).map(Self)
    }

    pub fn get_all_async<F>(callback: F)
    where
        F: FnOnce(Result<Vec<GoaProvider>, glib::Error>) + 'static,
    {
        let boxed: Box<Box<dyn FnOnce(Result<Vec<GoaProvider>, glib::Error>)>> =
            Box::new(Box::new(callback));
        let user_data = Box::into_raw(boxed) as glib::ffi::gpointer;

        unsafe extern "C" fn on_ready(
            _source: *mut glib::gobject_ffi::GObject,
            res: *mut gio::ffi::GAsyncResult,
            user_data: glib::ffi::gpointer,
        ) {
            let cb = Box::from_raw(
                user_data as *mut Box<dyn FnOnce(Result<Vec<GoaProvider>, glib::Error>)>,
            );
            let mut list: *mut glib::ffi::GList = ptr::null_mut();
            let mut error: *mut glib::ffi::GError = ptr::null_mut();
            let ok = goa_provider_get_all_finish(&mut list, res, &mut error);
            if !error.is_null() {
                if !list.is_null() {
                    glib::ffi::g_list_free(list);
                }
                cb(Err(from_glib_full(error)));
                return;
            }
            if ok == 0 {
                if !list.is_null() {
                    glib::ffi::g_list_free(list);
                }
                cb(Err(glib::Error::new(
                    gio::IOErrorEnum::Failed,
                    "プロバイダ一覧の取得に失敗した",
                )));
                return;
            }
            let mut out = Vec::new();
            let mut node = list;
            while !node.is_null() {
                let data = (*node).data as *mut GoaProviderRaw;
                if let Some(provider) = GoaProvider::from_full(data) {
                    out.push(provider);
                }
                node = (*node).next;
            }
            if !list.is_null() {
                // 各要素の所有権は上の GoaProvider::from_full で引き取っているため、
                // リスト本体のみを解放する。
                glib::ffi::g_list_free(list);
            }
            cb(Ok(out));
        }

        unsafe {
            goa_provider_get_all(Some(on_ready), user_data);
        }
    }

    pub fn for_type(provider_type: &str) -> Option<Self> {
        let c_type = CString::new(provider_type).ok()?;
        let raw = unsafe { goa_provider_get_for_provider_type(c_type.as_ptr()) };
        unsafe { Self::from_full(raw) }
    }

    pub fn provider_type(&self) -> String {
        let ptr = unsafe { goa_provider_get_provider_type(self.0.as_ptr()) };
        if ptr.is_null() {
            return String::new();
        }
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }

    pub fn provider_name(&self) -> String {
        let ptr = unsafe { goa_provider_get_provider_name(self.0.as_ptr(), ptr::null_mut()) };
        if ptr.is_null() {
            return self.provider_type();
        }
        let name: glib::GString = unsafe { from_glib_full(ptr) };
        name.to_string()
    }

    pub fn provider_icon(&self) -> Option<gio::Icon> {
        let ptr = unsafe { goa_provider_get_provider_icon(self.0.as_ptr(), ptr::null_mut()) };
        if ptr.is_null() {
            return None;
        }
        Some(unsafe { from_glib_full(ptr) })
    }

    pub fn provider_features(&self) -> u32 {
        unsafe { goa_provider_get_provider_features(self.0.as_ptr()) }
    }

    pub fn is_branded(&self) -> bool {
        (self.provider_features() & FEATURE_BRANDED) != 0
    }

    pub fn add_account_async<F>(
        &self,
        client: &GoaClient,
        parent: Option<&gtk::Widget>,
        cancellable: Option<&gio::Cancellable>,
        callback: F,
    ) where
        F: FnOnce(Result<(), glib::Error>) + 'static,
    {
        let ctx = Box::new(AddAccountCtx {
            provider: self.clone(),
            _client: client.clone(),
            callback: Box::new(callback),
        });
        let provider_ptr = self.0.as_ptr();
        let client_ptr = client.0.as_ptr();
        let user_data = Box::into_raw(ctx) as glib::ffi::gpointer;

        unsafe extern "C" fn on_ready(
            _source: *mut glib::gobject_ffi::GObject,
            res: *mut gio::ffi::GAsyncResult,
            user_data: glib::ffi::gpointer,
        ) {
            let ctx = Box::from_raw(user_data as *mut AddAccountCtx);
            let mut error: *mut glib::ffi::GError = ptr::null_mut();
            let obj = goa_provider_add_account_finish(ctx.provider.0.as_ptr(), res, &mut error);
            if !obj.is_null() {
                glib::gobject_ffi::g_object_unref(obj as *mut glib::gobject_ffi::GObject);
            }
            if !error.is_null() {
                (ctx.callback)(Err(from_glib_full(error)));
            } else {
                (ctx.callback)(Ok(()));
            }
        }

        unsafe {
            goa_provider_add_account(
                provider_ptr,
                client_ptr,
                parent.to_glib_none().0,
                cancellable.to_glib_none().0,
                Some(on_ready),
                user_data,
            );
        }
    }

    pub fn refresh_account_async<F>(
        &self,
        client: &GoaClient,
        object: &GoaObject,
        parent: Option<&gtk::Widget>,
        cancellable: Option<&gio::Cancellable>,
        callback: F,
    ) where
        F: FnOnce(Result<(), glib::Error>) + 'static,
    {
        let ctx = Box::new(RefreshAccountCtx {
            provider: self.clone(),
            _client: client.clone(),
            _object: object.clone(),
            callback: Box::new(callback),
        });
        let provider_ptr = self.0.as_ptr();
        let client_ptr = client.0.as_ptr();
        let object_ptr = object.0.as_ptr();
        let user_data = Box::into_raw(ctx) as glib::ffi::gpointer;

        unsafe extern "C" fn on_ready(
            _source: *mut glib::gobject_ffi::GObject,
            res: *mut gio::ffi::GAsyncResult,
            user_data: glib::ffi::gpointer,
        ) {
            let ctx = Box::from_raw(user_data as *mut RefreshAccountCtx);
            let mut error: *mut glib::ffi::GError = ptr::null_mut();
            let ok =
                goa_provider_refresh_account_finish(ctx.provider.0.as_ptr(), res, &mut error);
            if !error.is_null() {
                (ctx.callback)(Err(from_glib_full(error)));
            } else if ok == 0 {
                (ctx.callback)(Err(glib::Error::new(
                    gio::IOErrorEnum::Failed,
                    "再ログインに失敗した",
                )));
            } else {
                (ctx.callback)(Ok(()));
            }
        }

        unsafe {
            goa_provider_refresh_account(
                provider_ptr,
                client_ptr,
                object_ptr,
                parent.to_glib_none().0,
                cancellable.to_glib_none().0,
                Some(on_ready),
                user_data,
            );
        }
    }
}

fn error_quark() -> glib::Quark {
    unsafe { glib::Quark::from_glib(goa_error_quark()) }
}

fn error_code(err: &glib::Error) -> i32 {
    let ptr: *const glib::ffi::GError = err.to_glib_none().0;
    unsafe { (*ptr).code }
}

pub fn is_dismissed_error(err: &glib::Error) -> bool {
    err.matches(gio::IOErrorEnum::Cancelled)
        || (err.domain() == error_quark() && error_code(err) == GOA_ERROR_DIALOG_DISMISSED)
}

pub fn format_goa_error(err: &glib::Error) -> String {
    if err.domain() == error_quark() {
        return match error_code(err) {
            GOA_ERROR_NOT_SUPPORTED => "この操作はサポートされていない".to_string(),
            GOA_ERROR_DIALOG_DISMISSED => "操作がキャンセルされた".to_string(),
            GOA_ERROR_ACCOUNT_EXISTS => "このアカウントはすでに追加されている".to_string(),
            GOA_ERROR_NOT_AUTHORIZED => "認証に失敗したため、アカウントにアクセスできない".to_string(),
            GOA_ERROR_SSL => "SSL 証明書の検証に失敗した".to_string(),
            _ => helpers::dbus_short_error(err),
        };
    }
    helpers::dbus_short_error(err)
}

pub fn feature_summary(features: u32) -> String {
    const MAP: &[(u32, &str)] = &[
        (FEATURE_MAIL, "メール"),
        (FEATURE_CALENDAR, "カレンダー"),
        (FEATURE_CONTACTS, "連絡先"),
        (FEATURE_FILES, "ファイル"),
        (FEATURE_PHOTOS, "写真"),
        (FEATURE_CHAT, "チャット"),
        (FEATURE_TICKETING, "認証チケット"),
    ];
    let mut parts = Vec::new();
    for &(flag, label) in MAP {
        if (features & flag) != 0 {
            parts.push(label);
        }
    }
    parts.join("・")
}

pub fn partition_branded<T, F: Fn(&T) -> bool>(items: Vec<T>, is_branded: F) -> (Vec<T>, Vec<T>) {
    let mut branded = Vec::new();
    let mut other = Vec::new();
    for item in items {
        if is_branded(&item) {
            branded.push(item);
        } else {
            other.push(item);
        }
    }
    (branded, other)
}
