//! Nested winit development backend (`--nested`) using the unified `compose_output_elements`
//! scene composer (Wallpaper, LayerShell Panel/Dock, Windows, Overlays, Cursor).

use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::Color32F;
use smithay::backend::winit::{self, WinitEvent};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{Rectangle, Transform};
use std::time::Duration;

use crate::input::process_input_event;
use crate::protocols::screencopy::{fulfill_winit_screencopies, fulfill_winit_screenshots};
use crate::render::{compose_output_elements, GpuWallpaperCache, RingoShaders, SceneBufferCache};
use crate::state::RingoState;

pub fn run_winit(
    event_loop: &mut EventLoop<'static, RingoState>,
    _display: DisplayHandle,
    state: &mut RingoState,
) -> Result<(), String> {
    let (mut backend, winit_evt_loop) = winit::init::<GlesRenderer>()
        .map_err(|e| format!("failed to init winit backend: {e}"))?;

    let shaders = RingoShaders::compile(backend.renderer())
        .map_err(|e| format!("failed to compile Ringo GLES shaders: {e}"))?;
    tracing::info!("compiled Ringo GLES shaders (rounded/blur/glass/magic-lamp)");

    let size = backend.window_size();
    let output = Output::new(
        "DP-2".to_string(),
        PhysicalProperties {
            size: (600, 340).into(),
            subpixel: Subpixel::Unknown,
            make: "Ringo".to_string(),
            model: "Nested".to_string(),
        },
    );
    let mode = Mode {
        size,
        refresh: 60_000,
    };
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, Some((0, 0).into()));
    output.set_preferred(mode);
    state.add_output(output.clone(), (0, 0).into(), true);

    let mut damage_tracker = OutputDamageTracker::from_output(&output);
    let mut scene_cache = SceneBufferCache::new();
    let mut wallpaper_tex = GpuWallpaperCache::new();

    event_loop
        .handle()
        .insert_source(winit_evt_loop, move |event, _, state| match event {
            WinitEvent::Resized { size, .. } => {
                output.change_current_state(
                    Some(Mode { size, refresh: 60_000 }),
                    None,
                    None,
                    None,
                );
                state.fbo_pool.ensure_output(&output.name(), size.w as u32, size.h as u32);
                state.snapshot_dirty = true;
                state.needs_redraw = true;
            }
            WinitEvent::Input(ev) => process_input_event(state, ev),
            WinitEvent::Redraw => state.needs_redraw = true,
            WinitEvent::CloseRequested => {
                state.should_quit = true;
                state.loop_signal.stop();
            }
            _ => {}
        })
        .map_err(|e| format!("failed to register winit event source: {e}"))?;

    if let Some(sup) = &mut state.ui_supervisor {
        sup.spawn_if_needed();
    }

    loop {
        if state.should_quit {
            break;
        }
        state.tick();
        if let Some(ipc) = &mut state.ipc {
            for cmd in ipc.poll_io() {
                state.apply_ipc_command(cmd);
            }
        }

        if state.needs_redraw || !state.dirty_outputs.is_empty() || state.animations.is_animating() {
            state.needs_redraw = false;
            state.dirty_outputs.clear();
            let size = backend.window_size();
            let damage = Rectangle::from_size(size);
            let bg = if state.glass_config.appearance == ringo_ipc::AppearanceMode::Dark {
                Color32F::new(0.08, 0.09, 0.12, 1.0)
            } else {
                Color32F::new(0.92, 0.93, 0.95, 1.0)
            };

            let out_opt = state.outputs.first().cloned();
            if let Some(out) = out_opt {
                let render_ok = backend.bind().and_then(|(renderer, mut fb)| {
                    let elements = compose_output_elements(
                        state,
                        renderer,
                        &shaders,
                        &out,
                        &mut scene_cache,
                        &mut wallpaper_tex,
                    );
                    let _ = damage_tracker.render_output(renderer, &mut fb, 0, &elements, bg);
                    if !state.pending_screencopies.is_empty() || !state.pending_screenshots.is_empty() {
                        drop(fb);
                        if !state.pending_screencopies.is_empty() {
                            fulfill_winit_screencopies(
                                &mut state.pending_screencopies,
                                &out,
                                renderer,
                                &elements,
                                bg,
                            );
                        }
                        if !state.pending_screenshots.is_empty() {
                            fulfill_winit_screenshots(state, &out, renderer, &elements, bg);
                        }
                    }
                    Ok(())
                });
                if render_ok.is_ok() {
                    let _ = backend.submit(Some(&[damage]));
                }
            }

            state.send_all_frame_callbacks();
        }

        let _ = state.display_handle.flush_clients();
        let dispatch_timeout = if state.animations.is_animating() {
            Duration::from_millis(7)
        } else {
            Duration::from_millis(16)
        };
        event_loop
            .dispatch(dispatch_timeout, state)
            .map_err(|e| format!("winit event loop error: {e}"))?;
    }

    Ok(())
}
