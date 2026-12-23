//! Native Nautilus 4 (`libnautilus-extension-4`) C ABI extension for AirDrop
//! (replaces `apps/airdrop/nautilus-airdrop.py` and removes `nautilus-python`).

use std::cell::UnsafeCell;
use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::path::{Path, PathBuf};

use gdk::prelude::DisplayExt;
use gio::prelude::*;
use glib::translate::*;

pub const MENU_ITEM_NAME: &str = "AirDropExtension::SendFiles";
pub const MENU_LABEL: &str = "AirDrop で送信…";

#[repr(C)]
pub struct NautilusFileInfo {
    _private: [u8; 0],
}

#[repr(C)]
pub struct NautilusMenuItem {
    _private: [u8; 0],
}

#[repr(C)]
pub struct NautilusMenuProvider {
    _private: [u8; 0],
}

#[repr(C)]
struct NautilusMenuProviderInterface {
    g_iface: glib::gobject_ffi::GTypeInterface,
    get_file_items: Option<
        unsafe extern "C" fn(
            provider: *mut NautilusMenuProvider,
            files: *mut glib::ffi::GList,
        ) -> *mut glib::ffi::GList,
    >,
    get_background_items: Option<
        unsafe extern "C" fn(
            provider: *mut NautilusMenuProvider,
            current_folder: *mut NautilusFileInfo,
        ) -> *mut glib::ffi::GList,
    >,
}

#[repr(C)]
struct AirDropMenuProvider {
    parent_instance: glib::gobject_ffi::GObject,
}

#[repr(C)]
struct AirDropMenuProviderClass {
    parent_class: glib::gobject_ffi::GObjectClass,
}

#[allow(dead_code)]
extern "C" {
    fn nautilus_menu_provider_get_type() -> glib::ffi::GType;
    fn nautilus_menu_item_new(
        name: *const c_char,
        label: *const c_char,
        tip: *const c_char,
        icon: *const c_char,
    ) -> *mut NautilusMenuItem;
    fn nautilus_file_info_is_directory(file_info: *mut NautilusFileInfo) -> glib::ffi::gboolean;
    fn nautilus_file_info_get_file_type(file_info: *mut NautilusFileInfo) -> gio::ffi::GFileType;
    fn nautilus_file_info_get_location(file_info: *mut NautilusFileInfo) -> *mut gio::ffi::GFile;
}

struct SyncTypeSlot(UnsafeCell<glib::ffi::GType>);

unsafe impl Sync for SyncTypeSlot {}

static PROVIDER_TYPE: SyncTypeSlot = SyncTypeSlot(UnsafeCell::new(0));

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub is_directory: bool,
    pub file_type: gio::FileType,
    pub local_path: Option<PathBuf>,
}

pub fn filter_sendable_entries<I>(entries: I) -> Option<Vec<PathBuf>>
where
    I: IntoIterator<Item = FileEntry>,
{
    let mut paths = Vec::new();
    for entry in entries {
        if entry.is_directory {
            return None;
        }
        if !matches!(
            entry.file_type,
            gio::FileType::Regular | gio::FileType::SymbolicLink
        ) {
            return None;
        }
        let path = entry.local_path?;
        if path.as_os_str().is_empty() {
            return None;
        }
        paths.push(path);
    }
    if paths.is_empty() {
        None
    } else {
        Some(paths)
    }
}

pub fn resolve_airdrop_command_with<F>(
    compiled_opt: Option<&str>,
    find_in_path: F,
) -> Option<PathBuf>
where
    F: FnOnce(&str) -> Option<PathBuf>,
{
    if let Some(bin) = compiled_opt {
        if !bin.is_empty() && !bin.starts_with('@') {
            let p = Path::new(bin);
            if p.is_file() {
                return Some(p.to_path_buf());
            }
        }
    }
    find_in_path("airdrop")
}

pub fn airdrop_command() -> Option<PathBuf> {
    resolve_airdrop_command_with(option_env!("AIRDROP_BIN"), |name| {
        glib::find_program_in_path(name)
    })
}

unsafe fn extract_entries(files: *mut glib::ffi::GList) -> Vec<FileEntry> {
    let mut entries = Vec::new();
    let mut node = files;
    while !node.is_null() {
        let ptr = (*node).data as *mut NautilusFileInfo;
        node = (*node).next;
        if ptr.is_null() {
            continue;
        }
        let is_directory = nautilus_file_info_is_directory(ptr) != 0;
        let file_type: gio::FileType = from_glib(nautilus_file_info_get_file_type(ptr));
        let loc_ptr = nautilus_file_info_get_location(ptr);
        let local_path = if loc_ptr.is_null() {
            None
        } else {
            let file: gio::File = from_glib_full(loc_ptr);
            file.path()
        };
        entries.push(FileEntry {
            is_directory,
            file_type,
            local_path,
        });
    }
    entries
}

pub fn launch_airdrop(paths: &[PathBuf], command: Option<&Path>) -> bool {
    let Some(cmd_path) = command
        .map(|p| p.to_path_buf())
        .or_else(airdrop_command)
    else {
        return false;
    };
    if paths.is_empty() {
        return false;
    }

    let context = gdk::Display::default().map(|d| d.app_launch_context());
    let quoted = glib::shell_quote(cmd_path.as_os_str());
    let cmdline = format!("{} %F", quoted.to_string_lossy());
    if let Ok(info) = gio::AppInfo::create_from_commandline(
        &cmdline,
        Some("AirDrop"),
        gio::AppInfoCreateFlags::SUPPORTS_STARTUP_NOTIFICATION,
    ) {
        let gfiles: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
        if info
            .launch(&gfiles, context.as_ref())
            .is_ok()
        {
            return true;
        }
    }

    let mut argv: Vec<&OsStr> = Vec::with_capacity(paths.len() + 2);
    argv.push(cmd_path.as_os_str());
    argv.push(OsStr::new("--"));
    for p in paths {
        argv.push(p.as_os_str());
    }
    gio::Subprocess::newv(&argv, gio::SubprocessFlags::NONE).is_ok()
}

unsafe extern "C" fn get_file_items_cb(
    _provider: *mut NautilusMenuProvider,
    files: *mut glib::ffi::GList,
) -> *mut glib::ffi::GList {
    let entries = extract_entries(files);
    let Some(paths) = filter_sendable_entries(entries) else {
        return std::ptr::null_mut();
    };
    if airdrop_command().is_none() {
        return std::ptr::null_mut();
    }

    let Ok(c_name) = CString::new(MENU_ITEM_NAME) else {
        return std::ptr::null_mut();
    };
    let Ok(c_label) = CString::new(MENU_LABEL) else {
        return std::ptr::null_mut();
    };

    let item = nautilus_menu_item_new(
        c_name.as_ptr(),
        c_label.as_ptr(),
        std::ptr::null(),
        std::ptr::null(),
    );
    if item.is_null() {
        return std::ptr::null_mut();
    }

    let item_obj = glib::Object::from_glib_none(item as *mut glib::gobject_ffi::GObject);
    item_obj.connect_local("activate", false, move |_| {
        let _ = launch_airdrop(&paths, None);
        None
    });

    glib::ffi::g_list_append(std::ptr::null_mut(), item as *mut c_void)
}

unsafe extern "C" fn menu_provider_iface_init(
    iface: glib::ffi::gpointer,
    _iface_data: glib::ffi::gpointer,
) {
    let iface = &mut *(iface as *mut NautilusMenuProviderInterface);
    iface.get_file_items = Some(get_file_items_cb);
    iface.get_background_items = None;
}

#[no_mangle]
pub unsafe extern "C" fn nautilus_module_initialize(
    module: *mut glib::gobject_ffi::GTypeModule,
) {
    let type_info = glib::gobject_ffi::GTypeInfo {
        class_size: std::mem::size_of::<AirDropMenuProviderClass>() as u16,
        base_init: None,
        base_finalize: None,
        class_init: None,
        class_finalize: None,
        class_data: std::ptr::null(),
        instance_size: std::mem::size_of::<AirDropMenuProvider>() as u16,
        n_preallocs: 0,
        instance_init: None,
        value_table: std::ptr::null(),
    };

    let iface_info = glib::gobject_ffi::GInterfaceInfo {
        interface_init: Some(menu_provider_iface_init),
        interface_finalize: None,
        interface_data: std::ptr::null_mut(),
    };

    let type_name = CStr::from_bytes_with_nul_unchecked(b"AirDropMenuProvider\0");
    let gtype = glib::gobject_ffi::g_type_module_register_type(
        module,
        glib::gobject_ffi::G_TYPE_OBJECT,
        type_name.as_ptr(),
        &type_info,
        0,
    );

    glib::gobject_ffi::g_type_module_add_interface(
        module,
        gtype,
        nautilus_menu_provider_get_type(),
        &iface_info,
    );

    *PROVIDER_TYPE.0.get() = gtype;
}

#[no_mangle]
pub unsafe extern "C" fn nautilus_module_shutdown() {}

#[no_mangle]
pub unsafe extern "C" fn nautilus_module_list_types(
    types: *mut *const glib::ffi::GType,
    num_types: *mut c_int,
) {
    if !types.is_null() {
        *types = PROVIDER_TYPE.0.get() as *const glib::ffi::GType;
    }
    if !num_types.is_null() {
        *num_types = 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg_file(path: &str) -> FileEntry {
        FileEntry {
            is_directory: false,
            file_type: gio::FileType::Regular,
            local_path: Some(PathBuf::from(path)),
        }
    }

    #[test]
    fn filter_accepts_regular_and_symlink_and_rejects_directories_or_remote() {
        let ok = filter_sendable_entries([
            reg_file("/tmp/a.png"),
            FileEntry {
                is_directory: false,
                file_type: gio::FileType::SymbolicLink,
                local_path: Some(PathBuf::from("/tmp/link.pdf")),
            },
        ])
        .unwrap();
        assert_eq!(
            ok,
            vec![PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/link.pdf")]
        );

        assert!(filter_sendable_entries(Vec::<FileEntry>::new()).is_none());
        assert!(
            filter_sendable_entries([
                reg_file("/tmp/a.png"),
                FileEntry {
                    is_directory: true,
                    file_type: gio::FileType::Directory,
                    local_path: Some(PathBuf::from("/tmp/dir")),
                },
            ])
            .is_none()
        );
        assert!(
            filter_sendable_entries([
                reg_file("/tmp/a.png"),
                FileEntry {
                    is_directory: false,
                    file_type: gio::FileType::Regular,
                    local_path: None,
                },
            ])
            .is_none()
        );
        assert!(
            filter_sendable_entries([FileEntry {
                is_directory: false,
                file_type: gio::FileType::Special,
                local_path: Some(PathBuf::from("/tmp/fifo")),
            }])
            .is_none()
        );
    }

    #[test]
    fn resolves_compiled_bin_or_falls_back_to_path() {
        let td = tempfile::tempdir().unwrap();
        let bin = td.path().join("airdrop");
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();

        let resolved =
            resolve_airdrop_command_with(Some(bin.to_str().unwrap()), |_| None).unwrap();
        assert_eq!(resolved, bin);

        let fallback = resolve_airdrop_command_with(Some("@airdrop@"), |_| {
            Some(PathBuf::from("/usr/bin/airdrop"))
        })
        .unwrap();
        assert_eq!(fallback, PathBuf::from("/usr/bin/airdrop"));
    }
}
