//! Real Wayland-client memory-leak soak test for `ringo-shell`.
//!
//! Spawns a real `ringo-shell --headless --no-ui` process, connects real `wayland-client`
//! clients creating `wl_surface` + `xdg_toplevel` + `wl_shm` buffers across 5 waves
//! (40 windows/wave = 200 total), plus 50 Overview toggles and 100 Space switches, and verifies:
//!   - `live_windows == 0`
//!   - `live_surfaces == 0`
//!   - `live_animations == 0`
//!   - `fbo_pool_entries <= 4` (`2 * outputs`)
//!   - RSS delta from wave 1 (post-warmup) to wave 5 is `< 4096 KiB` (< 4 MiB).

use ringo_ipc::{
    read_capped_line, write_json_line, CompositorCommand, CompositorEvent, MemoryStats,
    IPC_MAX_LINE_BYTES,
};
use std::io::BufReader;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

struct GuardChild(Child);
impl Drop for GuardChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Default)]
struct ClientGlobals {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    has_xdg_decoration: bool,
    configured: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ClientGlobals {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            if interface == "zxdg_decoration_manager_v1" {
                state.has_xdg_decoration = true;
            }
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for ClientGlobals {
    fn event(_: &mut Self, _: &wl_compositor::WlCompositor, _: wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_surface::WlSurface, ()> for ClientGlobals {
    fn event(_: &mut Self, _: &wl_surface::WlSurface, _: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_shm::WlShm, ()> for ClientGlobals {
    fn event(_: &mut Self, _: &wl_shm::WlShm, _: wl_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_shm_pool::WlShmPool, ()> for ClientGlobals {
    fn event(_: &mut Self, _: &wl_shm_pool::WlShmPool, _: wl_shm_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_buffer::WlBuffer, ()> for ClientGlobals {
    fn event(_: &mut Self, _: &wl_buffer::WlBuffer, _: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ClientGlobals {
    fn event(_: &mut Self, wm: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for ClientGlobals {
    fn event(state: &mut Self, xsurf: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            xsurf.ack_configure(serial);
            state.configured += 1;
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ClientGlobals {
    fn event(_: &mut Self, _: &xdg_toplevel::XdgToplevel, _: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

fn find_ringo_shell_bin() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let release = manifest_dir.join("../../target/release/ringo-shell");
    if release.is_file() {
        return release;
    }
    manifest_dir.join("../../target/debug/ringo-shell")
}

fn find_wayland_socket(runtime_dir: &PathBuf) -> Option<PathBuf> {
    std::fs::read_dir(runtime_dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))
        })
}

fn read_latest_memory(stream: &mut UnixStream) -> Option<MemoryStats> {
    // Drain any stale queued snapshots/events before requesting a fresh snapshot.
    let _ = stream.set_nonblocking(true);
    let mut scratch = [0u8; 8192];
    loop {
        match std::io::Read::read(stream, &mut scratch) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => break,
        }
    }
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));

    write_json_line(stream, &CompositorCommand::RequestSnapshot).ok()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    while Instant::now() < deadline {
        if let Ok(Some(line)) = read_capped_line(&mut reader, IPC_MAX_LINE_BYTES) {
            if let Ok(CompositorEvent::Snapshot { memory, .. }) =
                serde_json::from_str::<CompositorEvent>(&line)
            {
                return Some(memory);
            }
        }
    }
    None
}

fn run_wayland_window_wave(wl_sock: &PathBuf, count: usize) {
    let stream = UnixStream::connect(wl_sock).expect("connect Wayland socket");
    let conn = Connection::from_socket(stream).expect("init wayland-client connection");
    let display = conn.display();
    let mut eq = conn.new_event_queue::<ClientGlobals>();
    let qh = eq.handle();
    let mut globals = ClientGlobals::default();
    let _registry = display.get_registry(&qh, ());
    eq.roundtrip(&mut globals).expect("registry roundtrip");
    assert!(
        globals.has_xdg_decoration,
        "ringo-comp must advertise zxdg_decoration_manager_v1 for SSD apps"
    );

    let comp = globals.compositor.clone().expect("wl_compositor");
    let shm = globals.shm.clone().expect("wl_shm");
    let wm_base = globals.wm_base.clone().expect("xdg_wm_base");

    // Single reusable SHM backing file for 64x64 XRGB8888 buffers.
    let tmp = tempfile::tempfile().expect("shm tempfile");
    let size_bytes = 64 * 64 * 4;
    tmp.set_len(size_bytes as u64).unwrap();
    let pool = shm.create_pool(tmp.as_fd(), size_bytes, &qh, ());
    let buf = pool.create_buffer(0, 64, 64, 64 * 4, wl_shm::Format::Xrgb8888, &qh, ());

    let mut windows = Vec::with_capacity(count);
    for i in 0..count {
        let surf = comp.create_surface(&qh, ());
        let xsurf = wm_base.get_xdg_surface(&surf, &qh, ());
        let tl = xsurf.get_toplevel(&qh, ());
        tl.set_app_id(format!("org.ringo.SoakTest{i}"));
        tl.set_title(format!("Soak Window {i}"));
        surf.commit();
        windows.push((surf, xsurf, tl));
    }
    eq.roundtrip(&mut globals).expect("configure roundtrip");

    // Attach buffer & commit (map), then commit again.
    for (surf, _, _) in &windows {
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
    }
    eq.roundtrip(&mut globals).expect("map roundtrip");

    // Destroy all windows cleanly.
    for (surf, xsurf, tl) in windows {
        tl.destroy();
        xsurf.destroy();
        surf.destroy();
    }
    buf.destroy();
    pool.destroy();
    eq.roundtrip(&mut globals).expect("destroy roundtrip");
}

#[test]
fn headless_soak_has_bounded_memory_and_zero_leaks() {
    let bin = find_ringo_shell_bin();
    assert!(bin.is_file(), "ringo-shell binary not built at {}", bin.display());

    let td = tempfile::tempdir().unwrap();
    let runtime_dir = td.path().to_path_buf();
    let ipc_sock = runtime_dir.join("ringo-shell-ipc.sock");

    let child = Command::new(&bin)
        .arg("--headless")
        .arg("--no-ui")
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn ringo-shell --headless");
    let _guard = GuardChild(child);

    let start = Instant::now();
    let wl_sock = loop {
        assert!(start.elapsed() < Duration::from_secs(10), "sockets never appeared");
        if ipc_sock.exists() {
            if let Some(ws) = find_wayland_socket(&runtime_dir) {
                break ws;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let mut ipc = UnixStream::connect(&ipc_sock).expect("connect IPC");
    ipc.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

    // 5 waves x 40 real Wayland windows (200 windows total) + 50 Overview toggles + 100 Space ops.
    let mut wave_rss: Vec<u64> = Vec::new();
    for wave in 0..5 {
        run_wayland_window_wave(&wl_sock, 40);
        for _ in 0..5 {
            write_json_line(&mut ipc, &CompositorCommand::ToggleOverview).unwrap();
            write_json_line(&mut ipc, &CompositorCommand::ToggleOverview).unwrap();
        }
        for i in 0..20 {
            write_json_line(&mut ipc, &CompositorCommand::CreateWorkspace).unwrap();
            write_json_line(&mut ipc, &CompositorCommand::StepWorkspace(if i % 2 == 0 { 1 } else { -1 })).unwrap();
        }
        std::thread::sleep(Duration::from_millis(160));
        let mem = read_latest_memory(&mut ipc).expect("snapshot after wave");
        println!(
            "wave {}: rss={} KiB hwm={} KiB live_win={} live_surf={} fbo_pool={} live_anim={}",
            wave + 1,
            mem.rss_kib,
            mem.hwm_kib,
            mem.live_windows,
            mem.live_surfaces,
            mem.fbo_pool_entries,
            mem.live_animations
        );
        wave_rss.push(mem.rss_kib);
    }

    // Allow any final macOS transition animation (<= 420ms Spaces/Genie) to complete and be pruned.
    std::thread::sleep(Duration::from_millis(550));
    let final_mem = read_latest_memory(&mut ipc).expect("final snapshot");
    assert_eq!(final_mem.live_windows, 0, "leaked windows");
    assert_eq!(final_mem.live_surfaces, 0, "leaked surfaces");
    assert_eq!(final_mem.live_animations, 0, "leaked animations");
    assert!(
        final_mem.fbo_pool_entries <= 4,
        "FBO pool exceeded 2 * outputs (got {})",
        final_mem.fbo_pool_entries
    );

    let baseline = wave_rss[0];
    let last = *wave_rss.last().unwrap();
    let delta_kib = last.saturating_sub(baseline);
    println!("RSS delta (wave 1 -> wave 5): {delta_kib} KiB");
    assert!(
        delta_kib < 4096,
        "RSS grew by {delta_kib} KiB (> 4096 KiB limit)"
    );
}
