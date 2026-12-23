//! Virtual multi-output headless backend (`DP-2` + `HDMI-A-1`) for CI & memory-leak soak tests.

use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::wayland_server::DisplayHandle;
use std::time::Duration;

use crate::state::RingoState;

pub fn init_headless_outputs(state: &mut RingoState) {
    let primary = Output::new(
        "DP-2".to_string(),
        PhysicalProperties {
            size: (600, 340).into(),
            subpixel: Subpixel::HorizontalRgb,
            make: "ACR".to_string(),
            model: "VG271 P".to_string(),
        },
    );
    let mode_144 = Mode {
        size: (1920, 1080).into(),
        refresh: 143_855,
    };
    primary.change_current_state(Some(mode_144), None, None, Some((1920, 0).into()));
    primary.set_preferred(mode_144);
    state.add_output(primary, (1920, 0).into(), true);

    let secondary = Output::new(
        "HDMI-A-1".to_string(),
        PhysicalProperties {
            size: (600, 330).into(),
            subpixel: Subpixel::HorizontalRgb,
            make: "IOD".to_string(),
            model: "LCD-GC242HX".to_string(),
        },
    );
    secondary.change_current_state(Some(mode_144), None, None, Some((0, 0).into()));
    secondary.set_preferred(mode_144);
    state.add_output(secondary, (0, 0).into(), false);
}

pub fn run_headless(
    event_loop: &mut EventLoop<'static, RingoState>,
    _display: DisplayHandle,
    state: &mut RingoState,
) -> Result<(), String> {
    init_headless_outputs(state);
    crate::session::sd_notify("READY=1");
    tracing::info!(
        "ringo-shell headless backend running on WAYLAND_DISPLAY={}",
        state.socket_name
    );

    loop {
        if state.should_quit {
            break;
        }
        state.tick();
        if !state.pending_screencopies.is_empty() {
            crate::protocols::screencopy::fulfill_headless_screencopies(&mut state.pending_screencopies);
        }
        if !state.pending_screenshots.is_empty() {
            state.pending_screenshots.clear();
        }
        if let Some(ipc) = &mut state.ipc {
            let cmds = ipc.poll_io();
            for cmd in cmds {
                state.apply_ipc_command(cmd);
            }
        }
        state.send_all_frame_callbacks();
        let _ = state.display_handle.flush_clients();
        event_loop
            .dispatch(Duration::from_millis(16), state)
            .map_err(|e| format!("event loop dispatch error: {e}"))?;
    }
    Ok(())
}
