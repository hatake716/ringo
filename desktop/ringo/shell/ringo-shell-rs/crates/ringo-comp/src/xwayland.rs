//! Rootless XWayland lifecycle and `X11Wm` handler integration for Chrome/Steam/Fcitx5 X11 clients.

use ringo_ipc::{RectI32, TiledState};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::x11rb::connection::Connection as _;
use smithay::reexports::x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
use smithay::reexports::x11rb::rust_connection::RustConnection;
use smithay::reexports::x11rb::wrapper::ConnectionExt as _;
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::selection::SelectionTarget;
use smithay::xwayland::xwm::{Reorder, WmWindowProperty, WmWindowType, XwmId};
use smithay::xwayland::{X11Surface, X11Wm, XWayland, XWaylandEvent};
use std::os::unix::io::OwnedFd;
use std::process::Stdio;

use crate::render::WindowAnimKind;
use crate::state::RingoState;
use crate::wm::rules::{is_desktop_icons_window, is_shell_ui_window, is_spotlight_window};
use crate::wm::{apply_spotlight_rule, RingoWindow};

/// Lightweight auxiliary X11 connection used solely to keep root `_NET_ACTIVE_WINDOW`
/// synchronized with compositor keyboard focus (Smithay 0.7.1's `X11Wm` does not update
/// `_NET_ACTIVE_WINDOW` on normal focus transitions).
pub struct X11EwmhHelper {
    conn: RustConnection,
    root: u32,
    net_active_window: u32,
}

impl X11EwmhHelper {
    pub fn connect(display_name: &str) -> Option<Self> {
        let (conn, screen_num) = match RustConnection::connect(Some(display_name)) {
            Ok(pair) => pair,
            Err(err) => {
                tracing::debug!("X11EwmhHelper connect failed for {display_name}: {err}");
                return None;
            }
        };
        let root = conn.setup().roots.get(screen_num)?.root;
        let cookie = match conn.intern_atom(false, b"_NET_ACTIVE_WINDOW") {
            Ok(cookie) => cookie,
            Err(err) => {
                tracing::debug!("X11EwmhHelper intern_atom request failed: {err}");
                return None;
            }
        };
        let atom = match cookie.reply() {
            Ok(reply) => reply.atom,
            Err(err) => {
                tracing::debug!("X11EwmhHelper intern_atom reply failed: {err}");
                return None;
            }
        };
        Some(Self {
            conn,
            root,
            net_active_window: atom,
        })
    }

    pub fn set_active_window(&self, window: u32) {
        if let Err(err) = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.net_active_window,
            AtomEnum::WINDOW,
            &[window],
        ) {
            tracing::debug!("X11EwmhHelper change_property32 failed: {err}");
            return;
        }
        if let Err(err) = self.conn.flush() {
            tracing::debug!("X11EwmhHelper flush failed: {err}");
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct X11MapPolicy {
    is_popup_like: bool,
    skip_focus: bool,
    preserve_client_pos: bool,
}

fn classify_x11_map_policy(
    window_type: Option<WmWindowType>,
    is_transient: bool,
    client_geo: Rectangle<i32, Logical>,
    outputs: &[Rectangle<i32, Logical>],
) -> X11MapPolicy {
    let is_popup_like = matches!(
        window_type,
        Some(
            WmWindowType::PopupMenu
                | WmWindowType::DropdownMenu
                | WmWindowType::Menu
                | WmWindowType::Tooltip
                | WmWindowType::Notification
                | WmWindowType::Splash
        )
    );
    let skip_focus = matches!(
        window_type,
        Some(WmWindowType::Tooltip | WmWindowType::Notification | WmWindowType::Splash)
    );
    let intersects_output = outputs.iter().any(|og| {
        if client_geo.size.w > 0 && client_geo.size.h > 0 {
            og.overlaps(client_geo)
        } else {
            og.contains(client_geo.loc)
        }
    });
    let has_client_placed_transient =
        is_transient && (client_geo.loc.x != 0 || client_geo.loc.y != 0) && intersects_output;
    X11MapPolicy {
        is_popup_like,
        skip_focus,
        preserve_client_pos: is_popup_like || has_client_placed_transient,
    }
}

/// Reorders `ids` (bottom-to-top stacking order) so `window_id` sits immediately
/// above `above_sibling`, or at the topmost end if `above_sibling` is `None` or absent.
fn reorder_override_redirect_ids(ids: &mut Vec<u32>, window_id: u32, above_sibling: Option<u32>) {
    ids.retain(|&id| id != window_id);
    if let Some(above) = above_sibling {
        if let Some(pos) = ids.iter().position(|&id| id == above) {
            ids.insert(pos + 1, window_id);
            return;
        }
    }
    ids.push(window_id);
}

pub fn spawn_xwayland(
    handle: LoopHandle<'static, RingoState>,
    display_handle: &smithay::reexports::wayland_server::DisplayHandle,
) {
    let xwayland_bin = std::env::var("XWAYLAND_BIN").unwrap_or_else(|_| "Xwayland".to_string());
    let (xwayland, client) = match XWayland::spawn(
        display_handle,
        None,
        std::iter::empty::<(&str, &str)>(),
        true,
        Stdio::null(),
        Stdio::null(),
        |_| {},
    ) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::warn!("failed to spawn {xwayland_bin}: {err}");
            return;
        }
    };

    let wm_handle = handle.clone();
    if let Err(err) = handle.insert_source(xwayland, move |event, _, state| match event {
        XWaylandEvent::Ready {
            x11_socket,
            display_number,
        } => {
            tracing::info!("XWayland ready on :{display_number}");
            state.xdisplay = Some(display_number);
            let display_str = format!(":{display_number}");
            if !state.is_nested_or_headless && state.session_env_exported {
                crate::session::export_session_environment(&state.socket_name, Some(&display_str));
            }
            match X11Wm::start_wm(wm_handle.clone(), x11_socket, client.clone()) {
                Ok(wm) => {
                    state.xwm = Some(wm);
                    state.x11_ewmh = X11EwmhHelper::connect(&display_str);
                }
                Err(err) => {
                    tracing::error!("failed to start X11Wm: {err}");
                }
            }
        }
        XWaylandEvent::Error => {
            tracing::warn!("XWayland exited with error");
            state.x11_ewmh = None;
            state.xwm = None;
            state.xdisplay = None;
        }
    }) {
        tracing::warn!("failed to register XWayland event source: {err}");
    }
}

impl smithay::xwayland::XwmHandler for RingoState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("X11Wm initialized")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_mapped(true);
        let output = self.active_output();
        let active_mon_name = output.as_ref().map(|o| o.name()).unwrap_or_default();
        let wa = output
            .as_ref()
            .map(|o| self.output_workarea(o))
            .unwrap_or_else(|| RectI32::new(0, 32, 1920, 970));

        let mon_ws = self.workspace_for_output(&active_mon_name);
        let rw = RingoWindow::new_x11(window.clone(), mon_ws, active_mon_name.clone());
        rw.populate_steam_game_cache();
        let id = rw.id;
        let app_id = rw.app_id();
        let ssd_h = rw.ssd_height();
        let g = window.geometry();
        let output_infos: Vec<(String, Rectangle<i32, Logical>)> = self
            .outputs
            .iter()
            .filter_map(|o| self.space.output_geometry(o).map(|og| (o.name(), og)))
            .collect();
        let output_geos: Vec<Rectangle<i32, Logical>> =
            output_infos.iter().map(|(_, og)| *og).collect();
        let policy = classify_x11_map_policy(
            window.window_type(),
            window.is_transient_for().is_some(),
            g,
            &output_geos,
        );
        let (cw, ch) = if policy.is_popup_like {
            (g.size.w.max(1), g.size.h.max(1))
        } else {
            (g.size.w.max(64), g.size.h.max(64))
        };
        let explicit_pos = g.loc.x != 0 || g.loc.y != 0;
        let borderless_target: Option<(String, Rectangle<i32, Logical>)> = if !policy.is_popup_like
            && ssd_h == 0
            && !is_spotlight_window(&app_id)
            && !is_desktop_icons_window(&app_id)
            && !is_shell_ui_window(&app_id)
        {
            output_infos
                .iter()
                .find(|(_, og)| {
                    explicit_pos
                        && (cw - og.size.w).abs() <= 2
                        && (ch - og.size.h).abs() <= 2
                        && (g.loc.x - og.loc.x).abs() <= 2
                        && (g.loc.y - og.loc.y).abs() <= 2
                })
                .cloned()
                .or_else(|| {
                    output_infos
                        .iter()
                        .find(|(name, og)| {
                            name == &active_mon_name
                                && (cw - og.size.w).abs() <= 2
                                && (ch - og.size.h).abs() <= 2
                        })
                        .cloned()
                })
        } else {
            None
        };
        let outer_w = cw;
        let outer_h = ch + ssd_h;
        let (outer_x, outer_y) = if is_spotlight_window(&app_id) {
            apply_spotlight_rule(wa, cw, ch)
        } else if let Some((_, og)) = &borderless_target {
            (og.loc.x, og.loc.y)
        } else if policy.preserve_client_pos {
            (g.loc.x, g.loc.y - ssd_h)
        } else {
            (
                wa.x + ((wa.width - outer_w) / 2).max(0),
                wa.y + ((wa.height - outer_h) / 2).max(0),
            )
        };
        let outer_rect = RectI32::new(outer_x, outer_y, outer_w, outer_h);
        let client_x = outer_x;
        let client_y = outer_y + ssd_h;
        if self.is_hidden_helper_candidate(&rw) {
            let _ = window.configure(Rectangle::new((client_x, client_y).into(), (cw, ch).into()));
            if let Ok(mut meta) = rw.meta.lock() {
                meta.last_rect = RectI32::new(outer_x, outer_y, cw, ch);
                meta.applied_ssd_h = 0;
                meta.mapped = true;
                meta.first_buffer_committed = true;
                meta.hidden_helper = true;
                meta.minimized = true;
            }
            let space_win = smithay::desktop::Window::new_x11_window(window.clone());
            self.map_window_at_bottom(&space_win, (client_x, client_y));
            self.windows.push(rw);
            self.rebuild_window_indices();
            return;
        }
        let _ = window.configure(Rectangle::new((client_x, client_y).into(), (cw, ch).into()));
        if let Ok(mut meta) = rw.meta.lock() {
            if let Some((ref target_mon, _)) = borderless_target {
                if meta.monitor != *target_mon {
                    meta.monitor = target_mon.clone();
                    meta.workspace = self.workspace_for_output(target_mon);
                }
            }
            meta.last_rect = outer_rect;
            meta.applied_ssd_h = ssd_h;
            meta.mapped = true;
            meta.first_buffer_committed = true;
        }
        let is_desktop_icons = is_desktop_icons_window(&app_id);
        // Map X11 window inside Space as well so rendering and hit-testing share one unified pipeline.
        let space_win = smithay::desktop::Window::new_x11_window(window.clone());
        if is_desktop_icons {
            self.map_window_at_bottom(&space_win, (client_x, client_y));
        } else {
            self.space
                .map_element(space_win, (client_x, client_y), !policy.skip_focus);
        }
        self.windows.push(rw);
        self.rebuild_window_indices();
        self.reconcile_workspaces();
        if !is_desktop_icons && !policy.skip_focus {
            let is_transient = window.is_transient_for().is_some();
            let rw_opt = self.windows.iter().find(|w| w.id == id).cloned();
            let tiling_mode_win = self.tiling.settings.tiling_window_mode
                && borderless_target.is_none()
                && rw_opt
                    .as_ref()
                    .is_some_and(|w| self.is_auto_tile_candidate(w));
            if tiling_mode_win {
                self.auto_tile_on_window_open(id, false);
            }
            let launcher_origin = rw_opt.as_ref().and_then(|rw| {
                let resolved = self.consume_pending_launch_for_window(rw, is_transient);
                if let Some(ref origin) = resolved {
                    if let Ok(mut meta) = rw.meta.lock() {
                        meta.launcher_origin = Some(origin.clone());
                    }
                }
                resolved
            });
            let win_mon = rw_opt
                .as_ref()
                .and_then(|rw| rw.meta.lock().ok().map(|m| m.monitor.clone()))
                .unwrap_or_default();
            let kind = if is_spotlight_window(&app_id) {
                WindowAnimKind::SpotlightMap
            } else if let Some(ref origin) = launcher_origin {
                if self.rect_belongs_to_output(&win_mon, origin.rect) {
                    WindowAnimKind::LauncherOpen { from: origin.rect }
                } else if tiling_mode_win {
                    WindowAnimKind::TilingMap
                } else {
                    WindowAnimKind::Map
                }
            } else if tiling_mode_win {
                WindowAnimKind::TilingMap
            } else {
                WindowAnimKind::Map
            };
            self.animations
                .start_window_on_output(id, kind, None, win_mon);
            self.focus_window(id);
        }
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.override_redirect_x11.retain(|s| s != &window);
        self.override_redirect_x11.push(window);
        crate::input::sync_pointer_focus_if_target_changed(self);
        self.needs_redraw = true;
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let prev_or_len = self.override_redirect_x11.len();
        self.override_redirect_x11.retain(|s| s != &window);
        if self.override_redirect_x11.len() < prev_or_len {
            crate::input::sync_pointer_focus_if_target_changed(self);
            self.needs_redraw = true;
        }
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&window))
            .map(|w| w.id)
        {
            self.remove_window_by_id(id);
        }
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let prev_or_len = self.override_redirect_x11.len();
        self.override_redirect_x11.retain(|s| s != &window);
        if self.override_redirect_x11.len() < prev_or_len {
            crate::input::sync_pointer_focus_if_target_changed(self);
            self.needs_redraw = true;
        }
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&window))
            .map(|w| w.id)
        {
            self.remove_window_by_id(id);
        }
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        // Respect WM-assigned geometry for tiled, maximized, or fullscreen X11 windows.
        if let Some(rw) = self.windows.iter().find(|win| win.as_x11() == Some(&window)).cloned() {
            let (tiled, wm_rect) = rw
                .meta
                .lock()
                .map(|m| (m.tiled, m.last_rect))
                .unwrap_or((TiledState::None, RectI32::default()));
            if tiled != TiledState::None && wm_rect.width > 0 && wm_rect.height > 0 {
                rw.configure_rect(wm_rect);
                self.place_space_window(&rw, (wm_rect.x, wm_rect.y));
                self.needs_redraw = true;
                return;
            }
            let ssd_h = rw.ssd_height();
            let mut g = window.geometry();
            if let Some(v) = x {
                g.loc.x = v;
            }
            if let Some(v) = y {
                g.loc.y = v;
            }
            if let Some(v) = w {
                g.size.w = v.max(1) as i32;
            }
            if let Some(v) = h {
                g.size.h = v.max(1) as i32;
            }
            // Prevent X11 apps restoring saved top-of-workarea coordinates from tucking their SSD
            // titlebar underneath the top Menu Bar.
            if ssd_h > 0 && y.is_some() {
                if let Some(out) = self.output_for_window(&rw) {
                    let wa = self.output_workarea(&out);
                    if g.loc.y < wa.y + ssd_h && g.loc.y >= wa.y - ssd_h {
                        g.loc.y = wa.y + ssd_h;
                    }
                }
            }
            if let Ok(mut meta) = rw.meta.lock() {
                meta.last_rect = RectI32::new(
                    g.loc.x,
                    g.loc.y - ssd_h,
                    g.size.w,
                    g.size.h + ssd_h,
                );
                meta.applied_ssd_h = ssd_h;
            }
            if let Some(elem) = self.space_window_for(&rw) {
                self.move_window_preserving_z_order(&elem, (g.loc.x, g.loc.y));
            }
            let _ = window.configure(g);
            self.needs_redraw = true;
            return;
        }
        let mut g = window.geometry();
        if let Some(v) = x {
            g.loc.x = v;
        }
        if let Some(v) = y {
            g.loc.y = v;
        }
        if let Some(v) = w {
            g.size.w = v.max(1) as i32;
        }
        if let Some(v) = h {
            g.size.h = v.max(1) as i32;
        }
        let _ = window.configure(g);
        self.needs_redraw = true;
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        above: Option<smithay::reexports::x11rb::protocol::xproto::Window>,
    ) {
        if window.is_override_redirect() {
            let win_id = window.window_id();
            let mut ids: Vec<u32> = self
                .override_redirect_x11
                .iter()
                .map(|s| s.window_id())
                .collect();
            if ids.contains(&win_id) {
                reorder_override_redirect_ids(&mut ids, win_id, above);
                let mut existing = std::mem::take(&mut self.override_redirect_x11);
                for id in ids {
                    if let Some(pos) = existing.iter().position(|s| s.window_id() == id) {
                        self.override_redirect_x11.push(existing.remove(pos));
                    }
                }
                self.override_redirect_x11.extend(existing);
            }
            crate::input::sync_pointer_focus_if_target_changed(self);
            self.needs_redraw = true;
            return;
        }
        if let Some(rw) = self.windows.iter().find(|w| w.as_x11() == Some(&window)).cloned() {
            let ssd_h = rw.ssd_height();
            if let Ok(mut meta) = rw.meta.lock() {
                meta.last_rect = RectI32::new(
                    geometry.loc.x,
                    geometry.loc.y - ssd_h,
                    geometry.size.w,
                    geometry.size.h + ssd_h,
                );
                meta.applied_ssd_h = ssd_h;
            }
            if let Some(elem) = self.space_window_for(&rw) {
                self.move_window_preserving_z_order(&elem, (geometry.loc.x, geometry.loc.y));
            }
        }
        self.needs_redraw = true;
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if let Some(rw) = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&window))
            .cloned()
        {
            if property == WmWindowProperty::Class && self.sync_hidden_helper_state(&rw) {
                return;
            }
            if rw.is_hidden_helper() {
                return;
            }
        }
        self.snapshot_dirty = true;
        match property {
            WmWindowProperty::Title => {
                self.needs_redraw = true;
            }
            WmWindowProperty::MotifHints | WmWindowProperty::WindowType => {
                if let Some(rw) = self.windows.iter().find(|w| w.as_x11() == Some(&window)).cloned() {
                    let new_ssd_h = rw.ssd_height();
                    let (prev_ssd_h, tiled, last_rect) = {
                        let mut meta = rw.meta.lock().unwrap_or_else(|e| e.into_inner());
                        let prev = meta.applied_ssd_h;
                        meta.applied_ssd_h = new_ssd_h;
                        (prev, meta.tiled, meta.last_rect)
                    };
                    if prev_ssd_h != new_ssd_h {
                        if tiled != TiledState::None
                            && last_rect.width > 0
                            && last_rect.height > 0
                        {
                            rw.configure_rect(last_rect);
                            self.place_space_window(&rw, (last_rect.x, last_rect.y));
                        } else {
                            let wa_y = self
                                .output_for_window(&rw)
                                .map(|o| self.output_workarea(&o).y)
                                .unwrap_or(0);
                            let g = window.geometry();
                            let outer = RectI32::new(
                                g.loc.x,
                                (g.loc.y - new_ssd_h).max(wa_y),
                                g.size.w.max(64),
                                g.size.h.max(64) + new_ssd_h,
                            );
                            rw.configure_rect(outer);
                            self.place_space_window(&rw, (outer.x, outer.y));
                        }
                        self.needs_redraw = true;
                    }
                }
            }
            _ => {}
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&window))
            .map(|w| w.id)
        {
            self.apply_tile_state(id, TiledState::Maximized);
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&window))
            .map(|w| w.id)
        {
            self.apply_tile_state(id, TiledState::None);
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&window))
            .map(|w| w.id)
        {
            self.toggle_fullscreen_space(id);
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&window))
            .map(|w| w.id)
        {
            let is_fs = self
                .windows
                .iter()
                .find(|w| w.id == id)
                .map(|w| w.is_fullscreen())
                .unwrap_or(false);
            if is_fs {
                self.toggle_fullscreen_space(id);
            }
        }
    }

    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&window))
            .map(|w| w.id)
        {
            self.minimize_window(id);
        }
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&window))
            .map(|w| w.id)
        {
            let pos = self.pointer_location;
            self.start_window_move_grab(id, pos);
        }
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _button: u32,
        edges: smithay::xwayland::xwm::ResizeEdge,
    ) {
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&window))
            .map(|w| w.id)
        {
            let left_edge = matches!(
                edges,
                smithay::xwayland::xwm::ResizeEdge::Left
                    | smithay::xwayland::xwm::ResizeEdge::TopLeft
                    | smithay::xwayland::xwm::ResizeEdge::BottomLeft
            );
            let right_edge = matches!(
                edges,
                smithay::xwayland::xwm::ResizeEdge::Right
                    | smithay::xwayland::xwm::ResizeEdge::TopRight
                    | smithay::xwayland::xwm::ResizeEdge::BottomRight
            );
            let top_edge = matches!(
                edges,
                smithay::xwayland::xwm::ResizeEdge::Top
                    | smithay::xwayland::xwm::ResizeEdge::TopLeft
                    | smithay::xwayland::xwm::ResizeEdge::TopRight
            );
            let bottom_edge = matches!(
                edges,
                smithay::xwayland::xwm::ResizeEdge::Bottom
                    | smithay::xwayland::xwm::ResizeEdge::BottomLeft
                    | smithay::xwayland::xwm::ResizeEdge::BottomRight
            );
            let pos = self.pointer_location;
            self.start_window_resize_grab(id, pos, left_edge, right_edge, top_edge, bottom_edge);
        }
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
        true
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        let seat = self.seat.clone();
        match selection {
            SelectionTarget::Clipboard => {
                let _ = smithay::wayland::selection::data_device::request_data_device_client_selection(
                    &seat, mime_type, fd,
                );
            }
            SelectionTarget::Primary => {
                let _ = smithay::wayland::selection::primary_selection::request_primary_client_selection(
                    &seat, mime_type, fd,
                );
            }
        }
    }

    fn new_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_types: Vec<String>,
    ) {
        let seat = self.seat.clone();
        match selection {
            SelectionTarget::Clipboard => {
                smithay::wayland::selection::data_device::set_data_device_selection(
                    &self.display_handle,
                    &seat,
                    mime_types,
                    (),
                );
            }
            SelectionTarget::Primary => {
                smithay::wayland::selection::primary_selection::set_primary_selection(
                    &self.display_handle,
                    &seat,
                    mime_types,
                    (),
                );
            }
        }
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        let seat = self.seat.clone();
        match selection {
            SelectionTarget::Clipboard => {
                smithay::wayland::selection::data_device::clear_data_device_selection(
                    &self.display_handle,
                    &seat,
                );
            }
            SelectionTarget::Primary => {
                smithay::wayland::selection::primary_selection::clear_primary_selection(
                    &self.display_handle,
                    &seat,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorders_override_redirect_stacking_for_submenus_and_remap() {
        let mut stack = vec![10, 20, 30];
        // Move window 10 above sibling 20 -> [20, 10, 30].
        reorder_override_redirect_ids(&mut stack, 10, Some(20));
        assert_eq!(stack, vec![20, 10, 30]);

        // Sibling not present (e.g. parent Chrome window frame) -> move to topmost end.
        reorder_override_redirect_ids(&mut stack, 20, Some(999));
        assert_eq!(stack, vec![10, 30, 20]);

        // None (e.g. remap or unanchored raise) -> move to topmost end.
        reorder_override_redirect_ids(&mut stack, 10, None);
        assert_eq!(stack, vec![30, 20, 10]);
    }

    #[test]
    fn classifies_x11_popup_and_transient_map_policies() {
        let outputs = vec![Rectangle::new((0, 0).into(), (1920, 1080).into())];

        for ty in [
            WmWindowType::PopupMenu,
            WmWindowType::DropdownMenu,
            WmWindowType::Menu,
        ] {
            let p = classify_x11_map_policy(
                Some(ty),
                false,
                Rectangle::new((400, 120).into(), (220, 300).into()),
                &outputs,
            );
            assert!(p.is_popup_like);
            assert!(p.preserve_client_pos);
            assert!(!p.skip_focus);
        }

        for ty in [WmWindowType::Tooltip, WmWindowType::Notification] {
            let p = classify_x11_map_policy(
                Some(ty),
                false,
                Rectangle::new((50, 50).into(), (120, 28).into()),
                &outputs,
            );
            assert!(p.is_popup_like);
            assert!(p.preserve_client_pos);
            assert!(p.skip_focus);
        }

        let normal = classify_x11_map_policy(
            Some(WmWindowType::Normal),
            false,
            Rectangle::new((100, 100).into(), (800, 600).into()),
            &outputs,
        );
        assert!(!normal.is_popup_like);
        assert!(!normal.preserve_client_pos);
        assert!(!normal.skip_focus);

        let transient_placed = classify_x11_map_policy(
            Some(WmWindowType::Dialog),
            true,
            Rectangle::new((300, 200).into(), (400, 260).into()),
            &outputs,
        );
        assert!(!transient_placed.is_popup_like);
        assert!(transient_placed.preserve_client_pos);
        assert!(!transient_placed.skip_focus);

        let transient_offscreen = classify_x11_map_policy(
            Some(WmWindowType::Dialog),
            true,
            Rectangle::new((9000, 9000).into(), (400, 260).into()),
            &outputs,
        );
        assert!(!transient_offscreen.preserve_client_pos);
    }
}
