//! Core domain logic, persistence, D-Bus clients, and media/image processing
//! for the Rust NotchNux GNOME Shell extension and its companion tools.

pub mod airdrop;
pub mod art;
pub mod calendar;
pub mod config;
pub mod i18n;
pub mod mpris;
pub mod shelf;
pub mod system;
pub mod wallpaper;

/// Safely remove a GLib source only if it is still attached to the default
/// `MainContext`. Calling `glib::SourceId::remove()` on a one-shot or
/// `ControlFlow::Break` timer that has already completed panics via `unwrap()`,
/// which aborts `gnome-shell` when invoked inside an `extern "C"` callback.
pub fn remove_source_if_present(id: glib::SourceId) {
    if let Some(src) = glib::MainContext::default().find_source_by_id(&id) {
        src.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn remove_source_if_present_handles_live_and_completed_timers() {
        let ctx = glib::MainContext::default();

        // 1. Live timer can be removed cleanly before firing.
        let live_id = glib::timeout_add_local_once(Duration::from_secs(60), || {});
        assert!(ctx.find_source_by_id(&live_id).is_some());
        remove_source_if_present(live_id);

        // 2. Already-completed one-shot timer does not panic when removed later.
        let fired = std::rc::Rc::new(std::cell::Cell::new(false));
        let fired_c = fired.clone();
        let done_id = glib::timeout_add_local_once(Duration::from_millis(1), move || {
            fired_c.set(true);
        });
        while !fired.get() {
            ctx.iteration(true);
        }
        assert!(ctx.find_source_by_id(&done_id).is_none());
        remove_source_if_present(done_id);
    }
}
