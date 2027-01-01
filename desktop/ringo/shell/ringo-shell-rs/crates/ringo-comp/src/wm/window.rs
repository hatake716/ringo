//! Unified window wrapper over Wayland `xdg_toplevel` and XWayland `X11Surface`.
//!
//! Uses a stable monotonic `u64` ID stored in user data so IPC, animations, workspaces,
//! and overlays never leak strong `Rc` cycles or dangle across unmap/destroy.

use ringo_ipc::{RectI32, TiledState, WindowSnapshot};
use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Serial};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{SurfaceCachedState, XdgToplevelSurfaceData};
use smithay::xwayland::xwm::WmWindowType;
use smithay::xwayland::X11Surface;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::wm::rules;

static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);

pub fn alloc_window_id() -> u64 {
    NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Default)]
pub struct GtkMenuProps {
    pub application_id: Option<String>,
    pub app_menu_object_path: Option<String>,
    pub menubar_object_path: Option<String>,
    pub window_object_path: Option<String>,
    pub unique_bus_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherOrigin {
    pub desktop_id: String,
    pub monitor: String,
    pub rect: RectI32,
}

#[derive(Debug, Clone)]
pub struct WindowMeta {
    pub id: u64,
    pub workspace: usize,
    pub monitor: String,
    pub saved_floating_rect: Option<RectI32>,
    pub tiled: TiledState,
    pub is_tiled: bool,
    pub tiled_rect: Option<RectI32>,
    pub tile_workarea: Option<RectI32>,
    pub tile_ratios: Option<crate::wm::tiling::TileRatios>,
    pub needs_workarea_refit: bool,
    pub minimized: bool,
    pub hidden_helper: bool,
    pub fullscreen_space: Option<usize>,
    pub return_workspace: Option<usize>,
    pub sticky: bool,
    pub last_rect: RectI32,
    pub gtk_menu: GtkMenuProps,
    pub mapped: bool,
    pub first_buffer_committed: bool,
    pub ssd_enabled: bool,
    pub applied_ssd_h: i32,
    pub cached_steam_game_pid: Option<(u32, bool)>,
    pub cached_pid: Option<u32>,
    pub launcher_origin: Option<LauncherOrigin>,
}

impl WindowMeta {
    pub fn new(id: u64, workspace: usize, monitor: String) -> Self {
        Self {
            id,
            workspace,
            monitor,
            saved_floating_rect: None,
            tiled: TiledState::None,
            is_tiled: false,
            tiled_rect: None,
            tile_workarea: None,
            tile_ratios: None,
            needs_workarea_refit: false,
            minimized: false,
            hidden_helper: false,
            fullscreen_space: None,
            return_workspace: None,
            sticky: false,
            last_rect: RectI32::default(),
            gtk_menu: GtkMenuProps::default(),
            mapped: false,
            first_buffer_committed: false,
            ssd_enabled: false,
            applied_ssd_h: 0,
            cached_steam_game_pid: None,
            cached_pid: None,
            launcher_origin: None,
        }
    }
}

/// Unified compositor handle for either a native Wayland toplevel or an X11 window.
#[derive(Debug, Clone, PartialEq)]
pub enum RingoWindowKind {
    Wayland(Window),
    X11(X11Surface),
}

#[derive(Debug, Clone)]
pub struct RingoWindow {
    pub id: u64,
    pub kind: RingoWindowKind,
    pub meta: Arc<Mutex<WindowMeta>>,
}

impl PartialEq for RingoWindow {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for RingoWindow {}

impl RingoWindow {
    pub fn new_wayland(window: Window, workspace: usize, monitor: String) -> Self {
        let id = alloc_window_id();
        Self {
            id,
            kind: RingoWindowKind::Wayland(window),
            meta: Arc::new(Mutex::new(WindowMeta::new(id, workspace, monitor))),
        }
    }

    pub fn new_x11(surface: X11Surface, workspace: usize, monitor: String) -> Self {
        let id = alloc_window_id();
        let rect = surface.geometry();
        let mut meta = WindowMeta::new(id, workspace, monitor);
        let ssd_h = if !surface.is_override_redirect()
            && !surface.is_decorated()
            && matches!(
                surface.window_type(),
                None | Some(WmWindowType::Normal | WmWindowType::Dialog | WmWindowType::Utility)
            )
            && !surface.is_fullscreen()
            && !rules::is_spotlight_window(&surface.class())
            && !rules::is_desktop_icons_window(&surface.class())
        {
            crate::render::SSD_TITLEBAR_HEIGHT
        } else {
            0
        };
        meta.last_rect = RectI32::new(
            rect.loc.x,
            rect.loc.y - ssd_h,
            rect.size.w,
            rect.size.h + ssd_h,
        );
        meta.applied_ssd_h = ssd_h;
        Self {
            id,
            kind: RingoWindowKind::X11(surface),
            meta: Arc::new(Mutex::new(meta)),
        }
    }

    /// Returns `true` when `ringo-comp` renders macOS Server-Side Decorations (SSD) for this window.
    ///
    /// Note Smithay 0.7.1's inverted naming on `X11Surface::is_decorated()`: it returns `true`
    /// when `_MOTIF_WM_HINTS` sets `decorations == 0` (client-side decorated) and `false` when
    /// the client expects the window manager to draw server-side decorations.
    pub fn has_ssd(&self) -> bool {
        if self.is_fullscreen() || self.is_hidden_helper() {
            return false;
        }
        let app_id = self.app_id();
        if rules::is_spotlight_window(&app_id)
            || rules::is_desktop_icons_window(&app_id)
            || rules::is_shell_ui_window(&app_id)
        {
            return false;
        }
        match &self.kind {
            RingoWindowKind::Wayland(_) => self.meta.lock().map(|m| m.ssd_enabled).unwrap_or(false),
            RingoWindowKind::X11(s) => {
                !s.is_override_redirect()
                    && !s.is_decorated()
                    && matches!(
                        s.window_type(),
                        None | Some(
                            WmWindowType::Normal | WmWindowType::Dialog | WmWindowType::Utility
                        )
                    )
            }
        }
    }

    pub fn ssd_height(&self) -> i32 {
        if self.has_ssd() {
            crate::render::SSD_TITLEBAR_HEIGHT
        } else {
            0
        }
    }

    pub fn is_x11(&self) -> bool {
        matches!(self.kind, RingoWindowKind::X11(_))
    }

    pub fn is_override_redirect(&self) -> bool {
        match &self.kind {
            RingoWindowKind::Wayland(_) => false,
            RingoWindowKind::X11(s) => s.is_override_redirect(),
        }
    }

    pub fn wl_surface(&self) -> Option<WlSurface> {
        match &self.kind {
            RingoWindowKind::Wayland(w) => w.toplevel().map(|t| t.wl_surface().clone()),
            RingoWindowKind::X11(s) => s.wl_surface(),
        }
    }

    pub fn as_wayland(&self) -> Option<&Window> {
        match &self.kind {
            RingoWindowKind::Wayland(w) => Some(w),
            RingoWindowKind::X11(_) => None,
        }
    }

    pub fn as_x11(&self) -> Option<&X11Surface> {
        match &self.kind {
            RingoWindowKind::Wayland(_) => None,
            RingoWindowKind::X11(s) => Some(s),
        }
    }

    pub fn matches_space_window(&self, space_win: &Window) -> bool {
        match &self.kind {
            RingoWindowKind::Wayland(w) => w == space_win,
            RingoWindowKind::X11(s) => space_win.x11_surface() == Some(s),
        }
    }

    pub fn alive(&self) -> bool {
        match &self.kind {
            RingoWindowKind::Wayland(w) => w.alive(),
            RingoWindowKind::X11(s) => s.alive(),
        }
    }

    pub fn app_id(&self) -> String {
        match &self.kind {
            RingoWindowKind::Wayland(w) => w
                .toplevel()
                .and_then(|t| {
                    with_states(t.wl_surface(), |states| {
                        states
                            .data_map
                            .get::<XdgToplevelSurfaceData>()
                            .and_then(|d| d.lock().ok())
                            .and_then(|d| d.app_id.clone())
                    })
                })
                .unwrap_or_default(),
            RingoWindowKind::X11(s) => s.class(),
        }
    }

    pub fn wm_class_instance(&self) -> String {
        match &self.kind {
            RingoWindowKind::Wayland(_) => self.app_id(),
            RingoWindowKind::X11(s) => s.instance(),
        }
    }

    pub fn title(&self) -> String {
        match &self.kind {
            RingoWindowKind::Wayland(w) => w
                .toplevel()
                .and_then(|t| {
                    with_states(t.wl_surface(), |states| {
                        states
                            .data_map
                            .get::<XdgToplevelSurfaceData>()
                            .and_then(|d| d.lock().ok())
                            .and_then(|d| d.title.clone())
                    })
                })
                .unwrap_or_default(),
            RingoWindowKind::X11(s) => s.title(),
        }
    }

    pub fn pid(&self) -> Option<u32> {
        match &self.kind {
            RingoWindowKind::Wayland(_) => None,
            RingoWindowKind::X11(s) => s.pid(),
        }
    }

    pub fn set_activated(&self, active: bool) {
        match &self.kind {
            RingoWindowKind::Wayland(w) => {
                if let Some(tl) = w.toplevel() {
                    tl.with_pending_state(|state| {
                        if active {
                            state.states.set(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Activated);
                        } else {
                            state.states.unset(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Activated);
                        }
                    });
                    if tl.is_initial_configure_sent() {
                        tl.send_pending_configure();
                    }
                }
            }
            RingoWindowKind::X11(s) => {
                let _ = s.set_activated(active);
            }
        }
    }

    pub fn set_fullscreen(&self, fs: bool) {
        match &self.kind {
            RingoWindowKind::Wayland(w) => {
                if let Some(tl) = w.toplevel() {
                    tl.with_pending_state(|state| {
                        if fs {
                            state.states.set(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Fullscreen);
                        } else {
                            state.states.unset(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Fullscreen);
                        }
                    });
                    if tl.is_initial_configure_sent() {
                        tl.send_pending_configure();
                    }
                }
            }
            RingoWindowKind::X11(s) => {
                let _ = s.set_fullscreen(fs);
            }
        }
    }

    pub fn set_maximized(&self, max: bool) {
        match &self.kind {
            RingoWindowKind::Wayland(w) => {
                if let Some(tl) = w.toplevel() {
                    tl.with_pending_state(|state| {
                        if max {
                            state.states.set(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Maximized);
                        } else {
                            state.states.unset(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Maximized);
                        }
                    });
                    if tl.is_initial_configure_sent() {
                        tl.send_pending_configure();
                    }
                }
            }
            RingoWindowKind::X11(s) => {
                let _ = s.set_maximized(max);
            }
        }
    }

    pub fn is_fullscreen(&self) -> bool {
        if let Ok(m) = self.meta.lock() {
            if m.tiled == TiledState::Fullscreen || m.fullscreen_space.is_some() {
                return true;
            }
        }
        match &self.kind {
            RingoWindowKind::Wayland(w) => w
                .toplevel()
                .map(|tl| {
                    tl.current_state()
                        .states
                        .contains(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Fullscreen)
                })
                .unwrap_or(false),
            RingoWindowKind::X11(s) => s.is_fullscreen(),
        }
    }

    pub fn send_close(&self) {
        match &self.kind {
            RingoWindowKind::Wayland(w) => {
                if let Some(tl) = w.toplevel() {
                    tl.send_close();
                }
            }
            RingoWindowKind::X11(s) => {
                let _ = s.close();
            }
        }
    }

    /// Configures the window using its **outer frame** rectangle (including SSD titlebar height).
    /// Client content rect is derived as `(rect.x, rect.y + ssd_h, rect.width, rect.height - ssd_h)`.
    pub fn configure_rect(&self, rect: RectI32) {
        self.configure_rect_inner(rect, false);
    }

    /// Like [`configure_rect`](Self::configure_rect), but unconditionally emits a fresh
    /// `xdg_toplevel::configure` event even when the pending state equals the last sent state.
    /// Used when a client ignores the dimensions of its initial pre-buffer configure (e.g. Wine
    /// Wayland) and commits an oversized or mismatched first buffer.
    pub fn configure_rect_force(&self, rect: RectI32) {
        self.configure_rect_inner(rect, true);
    }

    fn configure_rect_inner(&self, rect: RectI32, force: bool) {
        let ssd_h = self.ssd_height();
        if let Ok(mut meta) = self.meta.lock() {
            meta.last_rect = rect;
            meta.applied_ssd_h = ssd_h;
        }
        let client_w = rect.width.max(64);
        let client_h = (rect.height - ssd_h).max(64);
        match &self.kind {
            RingoWindowKind::Wayland(w) => {
                if let Some(tl) = w.toplevel() {
                    tl.with_pending_state(|state| {
                        state.size = Some((client_w, client_h).into());
                    });
                    if tl.is_initial_configure_sent() {
                        if force {
                            tl.send_configure();
                        } else {
                            tl.send_pending_configure();
                        }
                    }
                }
            }
            RingoWindowKind::X11(s) => {
                let _ = s.configure(Rectangle::new(
                    (rect.x, rect.y + ssd_h).into(),
                    (client_w, client_h).into(),
                ));
            }
        }
    }

    /// Returns the client content dimensions (excluding any compositor-drawn SSD titlebar).
    pub fn content_size(&self) -> (i32, i32) {
        match &self.kind {
            RingoWindowKind::Wayland(w) => {
                let g = w.geometry();
                if g.size.w > 0 && g.size.h > 0 {
                    (g.size.w, g.size.h)
                } else {
                    w.toplevel()
                        .and_then(|t| {
                            with_states(t.wl_surface(), |states| {
                                states
                                    .cached_state
                                    .get::<SurfaceCachedState>()
                                    .current()
                                    .geometry
                                    .map(|r| (r.size.w, r.size.h))
                            })
                        })
                        .unwrap_or((800, 600))
                }
            }
            RingoWindowKind::X11(s) => {
                let g = s.geometry();
                (g.size.w.max(1), g.size.h.max(1))
            }
        }
    }

    /// Returns the **outer frame** dimensions (including any compositor-drawn SSD titlebar).
    pub fn current_size(&self) -> (i32, i32) {
        let (cw, ch) = self.content_size();
        (cw, ch + self.ssd_height())
    }

    pub fn geometry_loc(&self) -> Point<i32, Logical> {
        match &self.kind {
            RingoWindowKind::Wayland(w) => w.geometry().loc,
            RingoWindowKind::X11(_) => (0, 0).into(),
        }
    }

    pub fn send_frame_done(&self, output: &smithay::output::Output, time: std::time::Duration) {
        if let RingoWindowKind::Wayland(w) = &self.kind {
            w.send_frame(output, time, Some(std::time::Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
    }

    pub fn on_commit(&self) {
        if let RingoWindowKind::Wayland(w) = &self.kind {
            w.on_commit();
        }
    }

    pub fn is_minimized(&self) -> bool {
        self.meta.lock().map(|m| m.minimized).unwrap_or(false)
    }

    pub fn is_hidden_helper(&self) -> bool {
        self.meta.lock().map(|m| m.hidden_helper).unwrap_or(false)
    }

    pub fn workspace(&self) -> usize {
        self.meta.lock().map(|m| m.workspace).unwrap_or(0)
    }

    pub fn populate_steam_game_cache(&self) {
        let _ = self.is_steam_game_cached();
    }

    pub fn is_steam_game_cached(&self) -> bool {
        let app_id = self.app_id();
        let wm_class_instance = self.wm_class_instance();
        self.resolve_steam_game_cached(&app_id, &wm_class_instance, None).1
    }

    pub fn is_vm_or_steam_game_cached(&self) -> bool {
        let app_id = self.app_id();
        let wm_class_instance = self.wm_class_instance();
        rules::is_vm_window_class(&app_id)
            || rules::is_vm_window_class(&wm_class_instance)
            || self.resolve_steam_game_cached(&app_id, &wm_class_instance, None).1
    }

    fn resolve_steam_game_cached(
        &self,
        app_id: &str,
        wm_class_instance: &str,
        resolved_pid: Option<u32>,
    ) -> (Option<u32>, bool) {
        let mut guard = self.meta.lock().unwrap_or_else(|e| e.into_inner());
        let pid = guard.cached_pid.or_else(|| self.pid()).or(resolved_pid);
        if pid.is_some() && guard.cached_pid.is_none() {
            guard.cached_pid = pid;
        }
        if rules::is_steam_game_class(app_id) || rules::is_steam_game_class(wm_class_instance) {
            return (pid, true);
        }
        let Some(p) = pid else {
            return (None, false);
        };
        let is_steam = match guard.cached_steam_game_pid {
            Some((cp, val)) if cp == p => val,
            _ => {
                let val = rules::is_steam_game_pid(p);
                guard.cached_steam_game_pid = Some((p, val));
                val
            }
        };
        (pid, is_steam)
    }

    pub fn snapshot(&self, focused_id: Option<u64>, resolved_pid: Option<u32>) -> WindowSnapshot {
        let meta = self
            .meta
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let app_id = self.app_id();
        let wm_class_instance = self.wm_class_instance();
        let title = self.title();
        let (pid, is_steam_game) =
            self.resolve_steam_game_cached(&app_id, &wm_class_instance, resolved_pid);
        let is_vm = rules::is_vm_window_class(&app_id)
            || rules::is_vm_window_class(&wm_class_instance)
            || is_steam_game;
        let fullscreen = self.is_fullscreen();
        let (w, h) = self.current_size();
        let rect = if meta.last_rect.width > 0 && meta.last_rect.height > 0 {
            RectI32::new(meta.last_rect.x, meta.last_rect.y, w.max(meta.last_rect.width), h.max(meta.last_rect.height))
        } else {
            RectI32::new(meta.last_rect.x, meta.last_rect.y, w, h)
        };

        WindowSnapshot {
            id: self.id,
            app_id: app_id.clone(),
            title,
            wm_class: app_id,
            wm_class_instance,
            pid,
            workspace: meta.workspace,
            monitor: meta.monitor,
            rect,
            focused: focused_id == Some(self.id),
            minimized: meta.minimized,
            fullscreen,
            tiled: meta.tiled,
            is_x11: self.is_x11(),
            is_steam_game,
            is_vm,
            gtk_application_id: meta.gtk_menu.application_id,
            gtk_app_menu_object_path: meta.gtk_menu.app_menu_object_path,
            gtk_menubar_object_path: meta.gtk_menu.menubar_object_path,
            gtk_window_object_path: meta.gtk_menu.window_object_path,
            gtk_unique_bus_name: meta.gtk_menu.unique_bus_name,
        }
    }

    pub fn last_ping_serial(&self) -> Option<Serial> {
        None
    }
}
