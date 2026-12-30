//! `ringo-shell` — Pure-Rust Smithay 0.7 Wayland compositor & desktop shell for Ringo.

pub mod backend;
pub mod dbus;
pub mod input;
pub mod ipc;
pub mod protocols;
pub mod render;
pub mod session;
pub mod state;
pub mod wm;
pub mod xwayland;

use smithay::reexports::calloop::signals::{Signal, Signals};
use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;
use std::sync::Arc;

use crate::backend::{select_backend, BackendKind};
use crate::dbus::DbusHandle;
use crate::ipc::{register_ipc_listener, IpcServer};
use crate::protocols::screencopy::init_screencopy;
use crate::session::{raise_nofile_limit, sd_notify, UiSupervisor};
use crate::state::{ClientState, RingoState};

fn print_help() {
    println!(
        "ringo-shell {} — Pure-Rust Smithay Wayland compositor for Ringo\n\n\
         OPTIONS:\n\
           --mode=user      Run user desktop session (default)\n\
           --udev           Force DRM/KMS/libseat bare-metal backend\n\
           --nested         Force nested winit window backend\n\
           --headless       Force virtual multi-output headless backend\n\
           --no-ui          Do not auto-spawn ringo-shell-ui companion\n\
           --self-check     Verify state initialization and exit 0\n\
           --version        Print version and exit\n\
           --help           Show this help message",
        env!("CARGO_PKG_VERSION")
    );
}

fn run_self_check() -> Result<(), String> {
    let mem = ringo_ipc::read_self_memory();
    let _settings = ringo_ipc::read_ringo_settings();
    let mut wm = wm::WorkspaceManager::new();
    wm.reconcile(&[0]);
    if wm.row_count() != 2 || wm.row_len(0) != 2 || wm.row_len(1) != 1 || wm.len() != 3 {
        return Err("workspace manager invariant failed".into());
    }
    let wa = ringo_ipc::RectI32::new(1920, 28, 1920, 972);
    let left = wm::compute_tiled_rect(wa, ringo_ipc::TiledState::LeftHalf, 8);
    if left.x != 1928 || left.y != 36 {
        return Err("tiling geometry check failed".into());
    }
    let (sx, sy) = wm::apply_spotlight_rule(wa, 760, 112);
    if sx != 2500 || sy <= wa.y {
        return Err("spotlight positioning rule failed".into());
    }
    let display: Display<RingoState> =
        Display::new().map_err(|e| format!("display init failed: {e}"))?;
    let event_loop: EventLoop<'static, RingoState> =
        EventLoop::try_new().map_err(|e| format!("event loop init failed: {e}"))?;
    let state = RingoState::new(
        display.handle(),
        event_loop.handle(),
        event_loop.get_signal(),
        "ringo-selfcheck".into(),
        None,
    );
    let stats = state.memory_stats();
    println!(
        "ringo-shell self-check OK (version={}, rss={} KiB, live_windows={}, fbo_pool={})",
        env!("CARGO_PKG_VERSION"),
        mem.rss_kib,
        stats.live_windows,
        stats.fbo_pool_entries
    );
    Ok(())
}

fn main() {
    ringo_ipc::memory::sanitize_mimalloc_preload_env();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut explicit_headless = false;
    let mut explicit_nested = false;
    let mut explicit_udev = false;
    let mut no_ui = false;
    let mut self_check = false;

    for arg in &args {
        match arg.as_str() {
            "--help" | "-h" => {
                print_help();
                return;
            }
            "--version" | "-V" => {
                println!("ringo-shell {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--self-check" => self_check = true,
            "--headless" => explicit_headless = true,
            "--nested" => explicit_nested = true,
            "--udev" => explicit_udev = true,
            "--no-ui" => no_ui = true,
            a if a.starts_with("--mode=") => {
                let mode = &a["--mode=".len()..];
                if mode != "user" && mode != "gdm" {
                    eprintln!("ringo-shell: unknown mode '{mode}'");
                    std::process::exit(2);
                }
            }
            other => {
                eprintln!("ringo-shell: unrecognized argument '{other}'");
                std::process::exit(2);
            }
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    if self_check {
        if let Err(err) = run_self_check() {
            eprintln!("ringo-shell self-check FAILED: {err}");
            std::process::exit(1);
        }
        return;
    }

    raise_nofile_limit();

    let kind = select_backend(explicit_headless, explicit_nested, explicit_udev);
    let mut event_loop: EventLoop<'static, RingoState> = match EventLoop::try_new() {
        Ok(el) => el,
        Err(err) => {
            eprintln!("failed to create calloop event loop: {err}");
            std::process::exit(1);
        }
    };
    let display: Display<RingoState> = match Display::new() {
        Ok(d) => d,
        Err(err) => {
            eprintln!("failed to create Wayland display: {err}");
            std::process::exit(1);
        }
    };

    let socket_source = match ListeningSocketSource::new_auto() {
        Ok(s) => s,
        Err(err) => {
            eprintln!("failed to bind Wayland socket: {err}");
            std::process::exit(1);
        }
    };
    let socket_name = socket_source.socket_name().to_string_lossy().into_owned();
    tracing::info!("Wayland socket bound at {socket_name}");

    let ipc_path = std::env::var_os("RINGO_SHELL_IPC")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(ringo_ipc::default_ipc_socket_path);
    let ipc = IpcServer::bind(ipc_path.clone()).ok();
    let ipc_fd = ipc.as_ref().map(|s| s.listener_fd());

    let mut state = RingoState::new(
        display.handle(),
        event_loop.handle(),
        event_loop.get_signal(),
        socket_name.clone(),
        ipc,
    );
    state.is_nested_or_headless = kind != BackendKind::Udev;
    init_screencopy(&display.handle());

    // Start D-Bus compatibility services on bare-metal udev sessions (or when explicitly forced),
    // so --nested and --headless tests never collide with the host session's org.gnome.Shell.
    let dbus_shared = if kind == BackendKind::Udev
        || std::env::var_os("RINGO_FORCE_DBUS").is_some()
        || std::env::var_os("RINGO_HEADLESS_DBUS").is_some()
    {
        let dh = DbusHandle::start(kind == BackendKind::Udev);
        state.dbus_tx = Some(dh.event_tx);
        state.dbus_signal_tx = Some(dh.signal_tx);
        let _ = event_loop.handle().insert_source(dh.rx, |event, _, state| {
            if let smithay::reexports::calloop::channel::Event::Msg(ev) = event {
                state.apply_dbus_event(ev);
            }
        });
        Some(dh.shared)
    } else {
        None
    };
    let _ = dbus_shared;

    // Register Wayland listening socket.
    event_loop
        .handle()
        .insert_source(socket_source, |stream, _, state| {
            if let Err(err) = state
                .display_handle
                .insert_client(stream, Arc::new(ClientState::default()))
            {
                tracing::warn!("failed to insert Wayland client: {err}");
            }
        })
        .expect("register Wayland socket");

    // Register Wayland display fd.
    let display_handle = display.handle();
    event_loop
        .handle()
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, state| {
                // SAFETY: display is owned exclusively by this callback source.
                unsafe {
                    if let Err(err) = display.get_mut().dispatch_clients(state) {
                        tracing::warn!("Wayland dispatch error: {err}");
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .expect("register Wayland display");

    // Register IPC socket listener + dynamically register accepted client fds in calloop.
    if let Some(fd) = ipc_fd {
        let _ = register_ipc_listener(&event_loop.handle(), fd, |state: &mut RingoState| {
            let accepted = if let Some(ipc) = &mut state.ipc {
                ipc.accept_pending()
            } else {
                Vec::new()
            };
            if !accepted.is_empty() {
                let snap = state.build_snapshot_fresh_mem();
                let handle = state.loop_handle.clone();
                if let Some(ipc) = &mut state.ipc {
                    for &id in &accepted {
                        ipc.send_to(id, &snap);
                    }
                    ipc.register_client_sources(&accepted, &handle, |st: &mut RingoState| {
                        st.poll_ipc_clients();
                    });
                    ipc.sync_client_interests(&handle, |st: &mut RingoState| {
                        st.poll_ipc_clients();
                    });
                }
            }
        });
    }

    // Handle SIGTERM / SIGINT cleanly.
    if let Ok(sigs) = Signals::new(&[Signal::SIGTERM, Signal::SIGINT]) {
        let _ = event_loop.handle().insert_source(sigs, |_, _, state| {
            state.should_quit = true;
            state.loop_signal.stop();
        });
    }

    // Spawn rootless XWayland for udev & nested sessions.
    if kind != BackendKind::Headless {
        xwayland::spawn_xwayland(event_loop.handle(), &display_handle);
    }

    let spawn_ui = !no_ui && kind != BackendKind::Headless;
    let ui_sup = UiSupervisor::new(
        spawn_ui,
        socket_name.clone(),
        ipc_path.to_string_lossy().into_owned(),
    );
    // Defer initial UI spawn until backend outputs are initialized (prevents racing GPU/EGL init).
    state.ui_supervisor = Some(ui_sup);
    if spawn_ui {
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(
            std::time::Duration::from_secs(5),
        );
        let _ = event_loop.handle().insert_source(timer, |_, _, state| {
            state.reload_keybindings_if_changed();
            state.reload_gestures_if_changed();
            if let Some(sup) = &mut state.ui_supervisor {
                sup.spawn_if_needed();
            }
            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(
                std::time::Duration::from_secs(5),
            )
        });
    }

    let result = match kind {
        BackendKind::Headless => backend::headless::run_headless(&mut event_loop, state.display_handle.clone(), &mut state),
        BackendKind::Winit => backend::winit::run_winit(&mut event_loop, state.display_handle.clone(), &mut state),
        BackendKind::Udev => backend::udev::run_udev(&mut event_loop, state.display_handle.clone(), &mut state),
    };

    sd_notify("STOPPING=1");
    state.flush_pending_brightness_save();
    state.emit_event(ringo_ipc::CompositorEvent::Shutdown);
    if let Some(sup) = &mut state.ui_supervisor {
        sup.terminate();
    }

    if let Err(err) = result {
        tracing::error!("ringo-shell exited with error: {err}");
        std::process::exit(1);
    }
}
