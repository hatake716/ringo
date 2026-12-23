pub mod headless;
pub mod udev;
pub mod winit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Headless,
    Winit,
    Udev,
}

pub fn select_backend(explicit_headless: bool, explicit_nested: bool, explicit_udev: bool) -> BackendKind {
    if explicit_headless {
        BackendKind::Headless
    } else if explicit_nested {
        BackendKind::Winit
    } else if explicit_udev {
        BackendKind::Udev
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
        BackendKind::Winit
    } else {
        BackendKind::Udev
    }
}
