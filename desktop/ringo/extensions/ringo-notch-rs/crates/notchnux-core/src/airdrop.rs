//! Launch `org.nixos.AirDrop.desktop` with validated native regular files.

use std::path::PathBuf;

use gio::prelude::*;

pub fn open_airdrop(paths: &[PathBuf], context: Option<&gio::AppLaunchContext>) -> bool {
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let file = gio::File::for_path(path);
        if !file.is_native()
            || file.query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
                != gio::FileType::Regular
        {
            return false;
        }
        files.push(file);
    }

    let Some(app_info) = gio::DesktopAppInfo::new("org.nixos.AirDrop.desktop") else {
        eprintln!("NotchNux: org.nixos.AirDrop.desktop not found");
        return false;
    };

    if let Err(err) = app_info.launch(&files, context) {
        eprintln!("NotchNux: Failed to launch AirDrop: {err}");
        return false;
    }
    true
}
