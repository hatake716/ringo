//! libvirt / libvirt-qemu の最小限の安全な FFI ラッパー。

use libc::{c_char, c_int, c_longlong, c_uint, c_void};
use std::ffi::{CStr, CString};
use std::ptr;

pub const VIR_CONNECT_LIST_DOMAINS_ACTIVE: u32 = 1 << 0;
pub const VIR_DOMAIN_AFFECT_LIVE: u32 = 1 << 0;
const VIR_UUID_STRING_BUFLEN: usize = 37;

#[repr(C)]
pub struct virConnect {
    _private: [u8; 0],
}

#[repr(C)]
pub struct virDomain {
    _private: [u8; 0],
}

pub type VirConnectPtr = *mut virConnect;
pub type VirDomainPtr = *mut virDomain;
pub type VirFreeCallback = Option<unsafe extern "C" fn(opaque: *mut c_void)>;
pub type VirEventTimeoutCallback =
    Option<unsafe extern "C" fn(timer: c_int, opaque: *mut c_void)>;
pub type VirConnectDomainQemuMonitorEventCallback = Option<
    unsafe extern "C" fn(
        conn: VirConnectPtr,
        dom: VirDomainPtr,
        event: *const c_char,
        seconds: c_longlong,
        micros: c_uint,
        details: *const c_char,
        opaque: *mut c_void,
    ),
>;

extern "C" {
    fn virConnectOpen(name: *const c_char) -> VirConnectPtr;
    fn virConnectOpenReadOnly(name: *const c_char) -> VirConnectPtr;
    fn virConnectClose(conn: VirConnectPtr) -> c_int;
    fn virConnectIsAlive(conn: VirConnectPtr) -> c_int;
    fn virConnectSetKeepAlive(conn: VirConnectPtr, interval: c_int, count: c_uint) -> c_int;
    fn virConnectListAllDomains(
        conn: VirConnectPtr,
        domains: *mut *mut VirDomainPtr,
        flags: c_uint,
    ) -> c_int;

    fn virDomainFree(domain: VirDomainPtr) -> c_int;
    fn virDomainGetName(domain: VirDomainPtr) -> *const c_char;
    fn virDomainGetUUIDString(domain: VirDomainPtr, buf: *mut c_char) -> c_int;
    fn virDomainGetXMLDesc(domain: VirDomainPtr, flags: c_uint) -> *mut c_char;
    fn virDomainAttachDeviceFlags(
        domain: VirDomainPtr,
        xml: *const c_char,
        flags: c_uint,
    ) -> c_int;
    fn virDomainDetachDeviceFlags(
        domain: VirDomainPtr,
        xml: *const c_char,
        flags: c_uint,
    ) -> c_int;
    fn virDomainDetachDeviceAlias(
        domain: VirDomainPtr,
        alias: *const c_char,
        flags: c_uint,
    ) -> c_int;

    fn virEventRegisterDefaultImpl() -> c_int;
    fn virEventRunDefaultImpl() -> c_int;
    fn virEventAddTimeout(
        frequency: c_int,
        cb: VirEventTimeoutCallback,
        opaque: *mut c_void,
        ff: VirFreeCallback,
    ) -> c_int;

    fn virConnectDomainQemuMonitorEventRegister(
        conn: VirConnectPtr,
        dom: VirDomainPtr,
        event: *const c_char,
        cb: VirConnectDomainQemuMonitorEventCallback,
        opaque: *mut c_void,
        freecb: VirFreeCallback,
        flags: c_uint,
    ) -> c_int;

    fn virGetLastErrorMessage() -> *const c_char;
}

pub fn last_error() -> String {
    unsafe {
        let msg = virGetLastErrorMessage();
        if msg.is_null() {
            "unknown libvirt error".to_string()
        } else {
            CStr::from_ptr(msg).to_string_lossy().into_owned()
        }
    }
}

pub fn event_register_default_impl() -> Result<(), String> {
    if unsafe { virEventRegisterDefaultImpl() } < 0 {
        Err(last_error())
    } else {
        Ok(())
    }
}

pub fn event_run_default_impl() -> Result<(), String> {
    if unsafe { virEventRunDefaultImpl() } < 0 {
        Err(last_error())
    } else {
        Ok(())
    }
}

pub fn event_add_timeout(
    frequency_ms: i32,
    cb: VirEventTimeoutCallback,
    opaque: *mut c_void,
) -> Result<i32, String> {
    let id = unsafe { virEventAddTimeout(frequency_ms, cb, opaque, None) };
    if id < 0 {
        Err(last_error())
    } else {
        Ok(id)
    }
}

/// コールバック内で一時的に受け取る `VirDomainPtr` から名前と UUID を読み取る。
///
/// # Safety
/// `dom` は libvirt コールバックから渡された有効な `VirDomainPtr` であること。
pub unsafe fn raw_domain_identity(dom: VirDomainPtr) -> Option<(String, String)> {
    if dom.is_null() {
        return None;
    }
    let name_ptr = virDomainGetName(dom);
    if name_ptr.is_null() {
        return None;
    }
    let name = CStr::from_ptr(name_ptr).to_string_lossy().into_owned();
    let mut buf = [0 as c_char; VIR_UUID_STRING_BUFLEN];
    if virDomainGetUUIDString(dom, buf.as_mut_ptr()) != 0 {
        return None;
    }
    let uuid = CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned();
    Some((name, uuid))
}

pub struct Connection {
    ptr: VirConnectPtr,
}

impl Connection {
    pub fn open(uri: &str) -> Result<Self, String> {
        let c_uri = CString::new(uri).map_err(|e| e.to_string())?;
        let ptr = unsafe { virConnectOpen(c_uri.as_ptr()) };
        if ptr.is_null() {
            Err(last_error())
        } else {
            Ok(Self { ptr })
        }
    }

    pub fn open_read_only(uri: &str) -> Result<Self, String> {
        let c_uri = CString::new(uri).map_err(|e| e.to_string())?;
        let ptr = unsafe { virConnectOpenReadOnly(c_uri.as_ptr()) };
        if ptr.is_null() {
            Err(last_error())
        } else {
            Ok(Self { ptr })
        }
    }

    pub fn is_alive(&self) -> bool {
        unsafe { virConnectIsAlive(self.ptr) == 1 }
    }

    pub fn set_keep_alive(&self, interval: i32, count: u32) -> Result<(), String> {
        if unsafe { virConnectSetKeepAlive(self.ptr, interval, count) } < 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }

    pub fn list_active_domains(&self) -> Result<Vec<Domain>, String> {
        let mut raw_list: *mut VirDomainPtr = ptr::null_mut();
        let count = unsafe {
            virConnectListAllDomains(self.ptr, &mut raw_list, VIR_CONNECT_LIST_DOMAINS_ACTIVE)
        };
        if count < 0 {
            return Err(last_error());
        }
        let mut out = Vec::with_capacity(count as usize);
        if !raw_list.is_null() {
            for i in 0..(count as usize) {
                let dom_ptr = unsafe { *raw_list.add(i) };
                if !dom_ptr.is_null() {
                    out.push(Domain { ptr: dom_ptr });
                }
            }
            unsafe { libc::free(raw_list as *mut c_void) };
        }
        Ok(out)
    }

    /// # Safety
    /// `opaque` はこの登録が有効な間（少なくとも `Connection` の破棄まで）有効であること。
    pub unsafe fn register_qemu_monitor_event(
        &self,
        event: &str,
        cb: VirConnectDomainQemuMonitorEventCallback,
        opaque: *mut c_void,
        flags: u32,
    ) -> Result<i32, String> {
        let c_event = CString::new(event).map_err(|e| e.to_string())?;
        let id = virConnectDomainQemuMonitorEventRegister(
            self.ptr,
            ptr::null_mut(),
            c_event.as_ptr(),
            cb,
            opaque,
            None,
            flags,
        );
        if id < 0 {
            Err(last_error())
        } else {
            Ok(id)
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                virConnectClose(self.ptr);
            }
        }
    }
}

pub struct Domain {
    ptr: VirDomainPtr,
}

impl Domain {
    pub fn name(&self) -> Result<String, String> {
        let ptr = unsafe { virDomainGetName(self.ptr) };
        if ptr.is_null() {
            Err(last_error())
        } else {
            Ok(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
        }
    }

    pub fn uuid_string(&self) -> Result<String, String> {
        let mut buf = [0 as c_char; VIR_UUID_STRING_BUFLEN];
        if unsafe { virDomainGetUUIDString(self.ptr, buf.as_mut_ptr()) } != 0 {
            Err(last_error())
        } else {
            Ok(unsafe { CStr::from_ptr(buf.as_ptr()) }
                .to_string_lossy()
                .into_owned())
        }
    }

    pub fn xml_desc(&self, flags: u32) -> Result<String, String> {
        let ptr = unsafe { virDomainGetXMLDesc(self.ptr, flags) };
        if ptr.is_null() {
            return Err(last_error());
        }
        let xml = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
        unsafe { libc::free(ptr as *mut c_void) };
        Ok(xml)
    }

    pub fn attach_device_flags(&self, xml: &str, flags: u32) -> Result<(), String> {
        let c_xml = CString::new(xml).map_err(|e| e.to_string())?;
        if unsafe { virDomainAttachDeviceFlags(self.ptr, c_xml.as_ptr(), flags) } < 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }

    pub fn detach_device_flags(&self, xml: &str, flags: u32) -> Result<(), String> {
        let c_xml = CString::new(xml).map_err(|e| e.to_string())?;
        if unsafe { virDomainDetachDeviceFlags(self.ptr, c_xml.as_ptr(), flags) } < 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }

    pub fn detach_device_alias(&self, alias: &str, flags: u32) -> Result<(), String> {
        let c_alias = CString::new(alias).map_err(|e| e.to_string())?;
        if unsafe { virDomainDetachDeviceAlias(self.ptr, c_alias.as_ptr(), flags) } < 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }
}

impl Drop for Domain {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                virDomainFree(self.ptr);
            }
        }
    }
}
