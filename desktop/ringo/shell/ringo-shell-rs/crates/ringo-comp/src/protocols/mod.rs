//! Smithay protocol handler implementations and `delegate_*!` registrations for `RingoState`.

pub mod screencopy;

use ringo_ipc::motion::{menu_pivot, AnchorEdge};
use ringo_ipc::RectI32;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer as AllocBuffer, Modifier};
use smithay::wayland::seat::WaylandFocus;
use smithay::backend::renderer::sync::Fence;
use smithay::backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state};
use smithay::desktop::{
    find_popup_root_surface, layer_map_for_output, LayerSurface, PopupKind, PopupManager, Window,
};
use smithay::backend::input::KeyState;
use smithay::input::keyboard::{KeyboardTarget, KeysymHandle, ModifiersState};
use smithay::input::pointer::{CursorImageStatus, PointerHandle};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as XdgDecorationMode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Serial};
use std::borrow::Cow;
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    add_blocker, add_pre_commit_hook, with_states, CompositorClientState, CompositorHandler,
    CompositorState,
};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
use smithay::wayland::drm_syncobj::{DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState};
use smithay::wayland::fractional_scale::FractionalScaleHandler;
use smithay::wayland::idle_inhibit::IdleInhibitHandler;
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::wayland::input_method::{InputMethodHandler, PopupSurface as ImPopupSurface};
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::pointer_constraints::{
    with_pointer_constraint, PointerConstraint, PointerConstraintsHandler,
};
use smithay::wayland::selection::data_device::{
    set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
    ServerDndGrabHandler,
};
use smithay::wayland::selection::primary_selection::{
    set_primary_focus, PrimarySelectionHandler, PrimarySelectionState,
};
use smithay::wayland::selection::wlr_data_control::{DataControlHandler, DataControlState};
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::session_lock::{
    LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
};
use smithay::wayland::shell::wlr_layer::{
    Layer, LayerSurface as WlrLayerSurface, LayerSurfaceCachedState, LayerSurfaceConfigure,
    LayerSurfaceData, WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgPopupSurfaceData, XdgShellHandler,
    XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::X11Surface;
use smithay::{
    delegate_compositor, delegate_content_type, delegate_cursor_shape, delegate_data_control,
    delegate_data_device, delegate_dmabuf, delegate_drm_syncobj, delegate_foreign_toplevel_list,
    delegate_fractional_scale, delegate_idle_inhibit, delegate_idle_notify,
    delegate_input_method_manager, delegate_keyboard_shortcuts_inhibit, delegate_layer_shell,
    delegate_output, delegate_pointer_constraints, delegate_pointer_gestures,
    delegate_presentation, delegate_primary_selection, delegate_relative_pointer, delegate_seat,
    delegate_session_lock, delegate_shm, delegate_single_pixel_buffer,
    delegate_text_input_manager, delegate_viewporter, delegate_virtual_keyboard_manager,
    delegate_xdg_activation, delegate_xdg_decoration, delegate_xdg_shell, delegate_xwayland_shell,
};

use crate::render::{wl_surface_key, WindowAnimKind};
use crate::state::{ClientState, PopupTrackMeta, RingoState};
use crate::wm::{is_desktop_icons_window, is_spotlight_window};

fn surface_has_buffer(surface: &WlSurface) -> bool {
    with_renderer_surface_state(surface, |st| st.buffer().is_some()).unwrap_or(false)
}

fn layer_cached_state_eq(a: &LayerSurfaceCachedState, b: &LayerSurfaceCachedState) -> bool {
    a.size == b.size
        && a.anchor == b.anchor
        && a.exclusive_zone == b.exclusive_zone
        && a.margin.top == b.margin.top
        && a.margin.right == b.margin.right
        && a.margin.bottom == b.margin.bottom
        && a.margin.left == b.margin.left
        && a.keyboard_interactivity == b.keyboard_interactivity
        && a.layer == b.layer
}

fn compute_popup_track_meta(
    state: &RingoState,
    popup: &PopupSurface,
    positioner: &PositionerState,
    parent_layer_hint: Option<(&Output, &WlrLayerSurface)>,
    resolved_output: Option<&Output>,
) -> PopupTrackMeta {
    let mut output_name = resolved_output
        .map(|o| o.name())
        .or_else(|| state.active_output().map(|o| o.name()))
        .unwrap_or_default();
    let mut anchor_edge = AnchorEdge::Top;
    let mut parent_geo = Rectangle::<i32, Logical>::new((0, 0).into(), (1920, 32).into());

    if let Some((out, ls)) = parent_layer_hint {
        output_name = out.name();
        let map = layer_map_for_output(out);
        if let Some(found) = state
            .layer_surfaces
            .iter()
            .find(|(_, l, _)| l.wl_surface() == ls.wl_surface())
        {
            if let Some(g) = map.layer_geometry(&found.1) {
                parent_geo = g;
                let out_h = state
                    .space
                    .output_geometry(out)
                    .map(|og| og.size.h)
                    .unwrap_or(1080);
                if found.2 == "ringo-glass-dock" || g.loc.y > out_h / 2 {
                    anchor_edge = AnchorEdge::Bottom;
                }
            }
        }
    }

    let pop_geo = popup.with_pending_state(|s| s.geometry);
    let anchor = positioner.anchor_rect;
    let anchor_cx = anchor.loc.x as f32 + anchor.size.w as f32 * 0.5;
    let anchor_cy = anchor.loc.y as f32 + anchor.size.h as f32 * 0.5;
    let pop_w = pop_geo.size.w.max(32) as f32;
    let pop_h = pop_geo.size.h.max(24) as f32;

    if parent_layer_hint.is_none() {
        if pop_geo.loc.y + pop_geo.size.h <= anchor.loc.y + 4 {
            anchor_edge = AnchorEdge::Bottom;
        } else if pop_geo.loc.x >= anchor.loc.x + anchor.size.w - 4 {
            anchor_edge = AnchorEdge::Left;
        } else if pop_geo.loc.x + pop_geo.size.w <= anchor.loc.x + 4 {
            anchor_edge = AnchorEdge::Right;
        } else {
            anchor_edge = AnchorEdge::Top;
        }
    }

    let origin = match anchor_edge {
        AnchorEdge::Top | AnchorEdge::Bottom => anchor_cx - pop_geo.loc.x as f32,
        AnchorEdge::Left | AnchorEdge::Right => anchor_cy - pop_geo.loc.y as f32,
    };
    let pivot = menu_pivot(anchor_edge, pop_w, pop_h, origin);
    let last_rect = RectI32::new(
        parent_geo.loc.x + pop_geo.loc.x,
        parent_geo.loc.y + pop_geo.loc.y,
        pop_geo.size.w.max(32),
        pop_geo.size.h.max(24),
    );
    PopupTrackMeta {
        output_name,
        anchor_edge,
        pivot,
        last_rect,
        has_buffer: false,
    }
}

/// Selects the output index that best owns a popup or cursor anchor.
///
/// Priority:
/// 1. The output whose logical geometry contains `anchor_point` (e.g. text caret or menu trigger).
/// 2. The output with the largest overlap area with `parent_rect` (prevents CSD shadow overhang
///    from snapping a primary-monitor window's popups onto an adjacent secondary monitor).
fn select_output_index_for_anchor(
    outputs: &[Rectangle<i32, Logical>],
    anchor_point: Point<i32, Logical>,
    parent_rect: Rectangle<i32, Logical>,
) -> Option<usize> {
    if let Some(idx) = outputs.iter().position(|og| og.contains(anchor_point)) {
        return Some(idx);
    }
    let mut best_idx = None;
    let mut best_area: i64 = 0;
    for (idx, og) in outputs.iter().enumerate() {
        if let Some(inter) = og.intersection(parent_rect) {
            let area = inter.size.w.max(0) as i64 * inter.size.h.max(0) as i64;
            if area > best_area {
                best_area = area;
                best_idx = Some(idx);
            }
        }
    }
    best_idx
}

fn select_output_for_anchor(
    state: &RingoState,
    anchor_point: Point<i32, Logical>,
    parent_rect: Rectangle<i32, Logical>,
) -> Option<Output> {
    let output_geos: Vec<Rectangle<i32, Logical>> = state
        .outputs
        .iter()
        .map(|o| {
            state
                .space
                .output_geometry(o)
                .unwrap_or_else(|| Rectangle::new((0, 0).into(), (1920, 1080).into()))
        })
        .collect();
    select_output_index_for_anchor(&output_geos, anchor_point, parent_rect)
        .and_then(|idx| state.outputs.get(idx).cloned())
}

/// Computes the global logical top-left coordinate for an `zwp_input_popup_surface_v2` candidate
/// window so that it sits cleanly below the text cursor (flipping above when near the bottom edge
/// or Dock) and stays clamped inside `bounds` on the cursor's own monitor.
fn compute_im_popup_global_location(
    parent_surface_global: Point<i32, Logical>,
    cursor_rect: Rectangle<i32, Logical>,
    popup_size: smithay::utils::Size<i32, Logical>,
    bounds: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let cursor_x = parent_surface_global.x + cursor_rect.loc.x;
    let cursor_y = parent_surface_global.y + cursor_rect.loc.y;
    let cursor_h = cursor_rect.size.h.max(0);
    let cursor_bottom = cursor_y + cursor_h;

    let pw = popup_size.w.max(0);
    let ph = popup_size.h.max(0);
    let bounds_right = bounds.loc.x + bounds.size.w.max(1);
    let bounds_bottom = bounds.loc.y + bounds.size.h.max(1);

    let mut gx = cursor_x;
    if pw > 0 {
        if gx + pw > bounds_right {
            gx = bounds_right - pw;
        }
        if gx < bounds.loc.x {
            gx = bounds.loc.x;
        }
    } else {
        gx = gx.clamp(bounds.loc.x, bounds_right);
    }

    let mut gy = cursor_bottom;
    if ph > 0 {
        if gy + ph > bounds_bottom {
            let above_y = cursor_y - ph;
            if above_y >= bounds.loc.y {
                gy = above_y;
            } else {
                let space_below = (bounds_bottom - cursor_bottom).max(0);
                let space_above = (cursor_y - bounds.loc.y).max(0);
                let preferred = if space_above > space_below { above_y } else { cursor_bottom };
                let max_y = (bounds_bottom - ph).max(bounds.loc.y);
                gy = preferred.clamp(bounds.loc.y, max_y);
            }
        }
        if gy < bounds.loc.y {
            gy = bounds.loc.y;
        }
    } else {
        gy = gy.clamp(bounds.loc.y, bounds_bottom);
    }

    Point::from((gx, gy))
}

struct ImPopupParentInfo {
    /// Global logical top-left coordinate of the focused parent `wl_surface` (buffer origin).
    surface_global_loc: Point<i32, Logical>,
    /// Visible logical rectangle of the parent window/layer in global coordinates.
    parent_rect: Rectangle<i32, Logical>,
    /// Extra offset added by Smithay's renderer (`self.geometry().loc` for `Window`, `(0, 0)` for `LayerSurface`)
    /// plus any ancestor `xdg_popup` offsets accumulated by `PopupTree::iter_popups_relative_to`.
    renderer_anchor_offset: Point<i32, Logical>,
    /// Explicit output if anchored to a `LayerSurface`.
    fixed_output: Option<Output>,
    /// True when the parent window is fullscreen (so workarea chrome is hidden).
    is_fullscreen: bool,
}

fn resolve_im_popup_parent_info(state: &RingoState, parent: &WlSurface) -> Option<ImPopupParentInfo> {
    // Walk up subsurfaces and nested xdg_popups to reach the root toplevel or layer surface.
    let mut cur = parent.clone();
    let mut xdg_chain_offset = Point::<i32, Logical>::from((0, 0));
    let mut direct_xdg_geo_loc = Point::<i32, Logical>::from((0, 0));
    let mut direct_is_xdg = false;
    let mut depth = 0usize;

    loop {
        if depth >= 16 {
            break;
        }
        depth += 1;
        if let Some(up) = smithay::wayland::compositor::get_parent(&cur) {
            cur = up;
            continue;
        }
        if let Some(PopupKind::Xdg(xdg)) = state.popups.find_popup(&cur) {
            if !direct_is_xdg {
                direct_xdg_geo_loc = PopupKind::Xdg(xdg.clone()).geometry().loc;
                direct_is_xdg = true;
            }
            let pgeo = with_states(xdg.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgPopupSurfaceData>()
                    .map(|d| d.lock().unwrap_or_else(|e| e.into_inner()).current.geometry)
            })
            .unwrap_or_else(|| xdg.with_pending_state(|s| s.geometry));
            xdg_chain_offset += pgeo.loc;
            if let Some(up) = xdg.get_parent_surface() {
                cur = up;
                continue;
            }
        }
        break;
    }

    if let Some(rw) = state
        .windows
        .iter()
        .find(|w| w.wl_surface().as_ref() == Some(&cur))
    {
        let elem_loc = state
            .space_window_for(rw)
            .and_then(|elem| state.space.element_location(&elem))
            .unwrap_or_else(|| {
                let r = rw.meta.lock().map(|m| m.last_rect).unwrap_or_default();
                (r.x, r.y + rw.ssd_height()).into()
            });
        let win_geo_loc = rw.geometry_loc();
        let (w, h) = rw.content_size();
        let parent_rect = Rectangle::new(elem_loc, (w.max(1), h.max(1)).into());
        let surface_global_loc = if direct_is_xdg {
            Point::from((
                elem_loc.x + xdg_chain_offset.x - direct_xdg_geo_loc.x,
                elem_loc.y + xdg_chain_offset.y - direct_xdg_geo_loc.y,
            ))
        } else {
            Point::from((elem_loc.x - win_geo_loc.x, elem_loc.y - win_geo_loc.y))
        };
        let renderer_anchor_offset = Point::from((
            (elem_loc.x - win_geo_loc.x) + win_geo_loc.x + xdg_chain_offset.x,
            (elem_loc.y - win_geo_loc.y) + win_geo_loc.y + xdg_chain_offset.y,
        ));
        return Some(ImPopupParentInfo {
            surface_global_loc,
            parent_rect,
            renderer_anchor_offset,
            fixed_output: None,
            is_fullscreen: rw.is_fullscreen(),
        });
    }

    for (out, ls, _) in &state.layer_surfaces {
        if ls.wl_surface() == &cur {
            let out_loc = state
                .space
                .output_geometry(out)
                .map(|g| g.loc)
                .unwrap_or_default();
            let map = layer_map_for_output(out);
            if let Some(geo) = map.layer_geometry(ls) {
                let layer_global = out_loc + geo.loc;
                let surface_global_loc = if direct_is_xdg {
                    Point::from((
                        layer_global.x + xdg_chain_offset.x - direct_xdg_geo_loc.x,
                        layer_global.y + xdg_chain_offset.y - direct_xdg_geo_loc.y,
                    ))
                } else {
                    layer_global
                };
                let renderer_anchor_offset = layer_global + xdg_chain_offset;
                return Some(ImPopupParentInfo {
                    surface_global_loc,
                    parent_rect: Rectangle::new(layer_global, geo.size),
                    renderer_anchor_offset,
                    fixed_output: Some(out.clone()),
                    is_fullscreen: false,
                });
            }
        }
    }

    None
}

/// Recomputes and updates `popup.set_location(...)` so Smithay renders the Fcitx5/IME
/// candidate popup right below (or above) the text cursor on the focused monitor.
pub fn reposition_im_popup(state: &RingoState, popup: &ImPopupSurface) {
    let Some(parent) = popup.get_parent() else {
        return;
    };
    let Some(info) = resolve_im_popup_parent_info(state, &parent.surface) else {
        return;
    };

    let cursor_rect = popup.text_input_rectangle();
    let cursor_anchor = Point::from((
        info.surface_global_loc.x + cursor_rect.loc.x + cursor_rect.size.w.max(0) / 2,
        info.surface_global_loc.y + cursor_rect.loc.y + cursor_rect.size.h.max(0) / 2,
    ));

    let output = info
        .fixed_output
        .or_else(|| select_output_for_anchor(state, cursor_anchor, info.parent_rect))
        .or_else(|| state.active_output());
    let Some(output) = output else {
        return;
    };
    let Some(out_geo) = state.space.output_geometry(&output) else {
        return;
    };

    let nz = {
        let map = layer_map_for_output(&output);
        map.non_exclusive_zone()
    };
    let wa_rect = if nz.size.w > 0 && nz.size.h > 0 {
        Rectangle::new(out_geo.loc + nz.loc, nz.size)
    } else {
        out_geo
    };
    let bounds = if !info.is_fullscreen && wa_rect.contains(cursor_anchor) {
        wa_rect
    } else {
        out_geo
    };

    let popup_size = smithay::desktop::utils::bbox_from_surface_tree(popup.wl_surface(), (0, 0)).size;
    let desired_global = compute_im_popup_global_location(
        info.surface_global_loc,
        cursor_rect,
        popup_size,
        bounds,
    );

    // Smithay renders `PopupKind::InputMethod` at:
    //   `renderer_anchor_offset + popup.location() - popup.geometry().loc - out_geo.loc`
    // where `popup.geometry().loc == parent.location.loc`.
    // Solving for `popup.location()` guarantees exact placement even if CSD geometry changes
    // (e.g. toggling maximize) after `new_popup`.
    let popup_geo_loc = parent.location.loc;
    let rel_loc = Point::from((
        desired_global.x - info.renderer_anchor_offset.x + popup_geo_loc.x,
        desired_global.y - info.renderer_anchor_offset.y + popup_geo_loc.y,
    ));
    popup.set_location(rel_loc);
}

/// Refreshes active `PopupKind::InputMethod` locations before rendering so candidate popups
/// track window moves, resizes, tiling, and monitor transitions without lag.
pub fn reposition_active_im_popups(state: &RingoState) {
    for win in state.space.elements() {
        if let Some(wl) = win.wl_surface() {
            for (popup, _) in PopupManager::popups_for_surface(&wl) {
                if let PopupKind::InputMethod(im_popup) = popup {
                    reposition_im_popup(state, &im_popup);
                }
            }
        }
    }
    for (_, ls, _) in &state.layer_surfaces {
        for (popup, _) in PopupManager::popups_for_surface(ls.wl_surface()) {
            if let PopupKind::InputMethod(im_popup) = popup {
                reposition_im_popup(state, &im_popup);
            }
        }
    }
}

fn unconstrain_popup_to_output(
    state: &RingoState,
    popup: &PopupSurface,
    positioner: PositionerState,
) -> Option<Output> {
    // Walk up any nested popup / subsurface chain to find the root parent surface
    // (layer surface or toplevel window) and accumulate popup offsets so submenus
    // and client-side IME popups constrain cleanly within their parent's real output.
    let mut cur_parent = popup.get_parent_surface();
    let mut nested_offset = Point::<i32, Logical>::from((0, 0));
    let mut depth = 0;
    while let Some(pwl) = cur_parent.clone() {
        if depth >= 16 {
            break;
        }
        depth += 1;
        if let Some(up) = smithay::wayland::compositor::get_parent(&pwl) {
            cur_parent = Some(up);
            continue;
        }
        if let Some(PopupKind::Xdg(parent_pop)) = state.popups.find_popup(&pwl) {
            let pgeo = parent_pop.with_pending_state(|s| s.geometry);
            nested_offset += pgeo.loc;
            cur_parent = parent_pop.get_parent_surface();
            continue;
        }
        break;
    }

    let mut parent_out: Option<Output> = None;
    let mut parent_offset = Point::<i32, Logical>::from((0, 0));

    if let Some(pwl) = cur_parent {
        // Check layer surfaces first.
        for (o, ls, _) in &state.layer_surfaces {
            if ls.wl_surface() == &pwl {
                parent_out = Some(o.clone());
                let map = layer_map_for_output(o);
                if let Some(g) = map.layer_geometry(ls) {
                    parent_offset = g.loc;
                }
                break;
            }
        }
        // Otherwise check toplevel windows in Space (using window geometry location in output-local coords).
        if parent_out.is_none() {
            for win in state.space.elements() {
                if win.wl_surface().as_deref() == Some(&pwl) {
                    if let Some(win_loc) = state.space.element_location(win) {
                        let win_size = win.geometry().size;
                        let win_rect = Rectangle::new(
                            win_loc,
                            (win_size.w.max(1), win_size.h.max(1)).into(),
                        );
                        let anchor_pt = Point::from((
                            win_loc.x
                                + nested_offset.x
                                + positioner.anchor_rect.loc.x
                                + positioner.anchor_rect.size.w.max(0) / 2,
                            win_loc.y
                                + nested_offset.y
                                + positioner.anchor_rect.loc.y
                                + positioner.anchor_rect.size.h.max(0) / 2,
                        ));
                        let out = select_output_for_anchor(state, anchor_pt, win_rect)
                            .or_else(|| {
                                state
                                    .windows
                                    .iter()
                                    .find(|rw| rw.wl_surface().as_ref() == Some(&pwl))
                                    .and_then(|rw| state.output_for_window(rw))
                            })
                            .or_else(|| state.active_output());
                        if let Some(o) = out {
                            if let Some(og) = state.space.output_geometry(&o) {
                                parent_offset = win_loc - og.loc;
                            }
                            parent_out = Some(o);
                        }
                    }
                    break;
                }
            }
        }
    }

    let out = parent_out.or_else(|| state.active_output())?;
    let out_geo = state.space.output_geometry(&out)?;
    let total_offset = parent_offset + nested_offset;
    let target = Rectangle::new(
        (-total_offset.x, -total_offset.y).into(),
        out_geo.size,
    );
    let unconstrained = positioner.get_unconstrained_geometry(target);
    popup.with_pending_state(|s| {
        s.geometry = unconstrained;
        s.positioner = positioner;
    });
    Some(out)
}

impl CompositorHandler for RingoState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(xwl) = client.get_data::<smithay::xwayland::XWaylandClientData>() {
            return &xwl.compositor_state;
        }
        &client
            .get_data::<ClientState>()
            .expect("ClientState attached")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        self.live_surface_count = self.live_surface_count.saturating_add(1);
        // Attach explicit-sync (`wp_linux_drm_syncobj_v1`) acquire-fence pre-commit blocker so
        // GPU rendering waits asynchronously for client Vulkan/GLES fences before sampling.
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            // Work around Smithay 0.7.1 `wlr_layer` bug: hiding a `gtk4-layer-shell` window
            // destroys `zwlr_layer_surface_v1` (resetting pending size/anchor to 0/empty) and
            // then commits a null buffer on the `wl_surface`, causing Smithay's lingering
            // `pre_commit_hook` to post `InvalidSize` and disconnect `ringo-shell-ui`.
            let is_live_layer = state
                .layer_surfaces
                .iter()
                .any(|(_, ls, _)| ls.wl_surface() == surface);
            if !is_live_layer {
                with_states(surface, |states| {
                    if states.data_map.get::<LayerSurfaceData>().is_some() {
                        let mut cached = states
                            .cached_state
                            .get::<smithay::wayland::shell::wlr_layer::LayerSurfaceCachedState>();
                        let pending = cached.pending();
                        if pending.size.w == 0 && !pending.anchor.anchored_horizontally() {
                            pending.size.w = 1;
                        }
                        if pending.size.h == 0 && !pending.anchor.anchored_vertically() {
                            pending.size.h = 1;
                        }
                    }
                });
            }

            let maybe_acquire = with_states(surface, |states| {
                let mut guard = states.cached_state.get::<DrmSyncobjCachedState>();
                guard.pending().acquire_point.clone()
            });
            if let Some(acquire_point) = maybe_acquire {
                if !acquire_point.is_signaled() {
                    if let Ok((blocker, source)) = acquire_point.generate_blocker() {
                        let client = surface.client();
                        let surf_for_cb = surface.clone();
                        if state
                            .loop_handle
                            .insert_source(source, move |_, _, data| {
                                let dh = data.display_handle.clone();
                                if let Some(client) = &client {
                                    data.client_compositor_state(client).blocker_cleared(data, &dh);
                                }
                                data.mark_surface_dirty(&surf_for_cb);
                                Ok(())
                            })
                            .is_ok()
                        {
                            add_blocker(surface, blocker);
                        }
                    }
                }
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.popups.commit(surface);

        let mut single_dirty_output: Option<String> = None;
        let mut force_all_redraw = false;
        let mut matched_role = false;
        let mut skip_redraw = false;

        // Update matching Wayland window, send initial XDG configure if pending, & Spotlight centering.
        if let Some(win) = self.ringo_window_by_surface(surface).cloned() {
            matched_role = true;
            if let Some(wl) = win.as_wayland() {
                if let Some(toplevel) = wl.toplevel() {
                    let sent = with_states(surface, |states| {
                        states
                            .data_map
                            .get::<XdgToplevelSurfaceData>()
                            .map(|d| d.lock().unwrap_or_else(|e| e.into_inner()).initial_configure_sent)
                    })
                    .unwrap_or(true);
                    if !sent {
                        if self.sync_hidden_helper_state(&win) {
                            toplevel.send_configure();
                        } else if is_desktop_icons_window(&win.app_id()) {
                            let wa = self
                                .output_for_window(&win)
                                .map(|o| self.output_workarea(&o))
                                .unwrap_or_else(|| RectI32::new(0, 32, 1920, 970));
                            if let Ok(mut meta) = win.meta.lock() {
                                meta.sticky = true;
                                meta.last_rect = RectI32::new(
                                    wa.x,
                                    wa.y,
                                    meta.last_rect.width,
                                    meta.last_rect.height,
                                );
                            }
                            self.place_space_window(&win, (wa.x, wa.y));
                            self.reconcile_workspaces();
                            self.snapshot_dirty = true;
                            self.needs_redraw = true;
                            toplevel.send_configure();
                        } else {
                            if self.tiling.settings.tiling_window_mode && self.is_auto_tile_candidate(&win) {
                                self.auto_tile_on_window_open(win.id, false);
                            }
                            self.reconcile_workspaces();
                            self.focus_window(win.id);
                            self.snapshot_dirty = true;
                            self.needs_redraw = true;
                            toplevel.send_configure();
                        }
                    }
                }
            }
            win.on_commit();
            if win.is_x11() {
                if let Some(elem) = self.space_window_for(&win) {
                    elem.on_commit();
                }
            }
            self.reposition_spotlight_if_needed(surface);

            // Start macOS center bloom when a Wayland window commits its first real buffer.
            let should_animate_map = {
                let has_buf = surface_has_buffer(surface);
                if has_buf {
                    win.meta
                        .lock()
                        .map(|mut m| {
                            if !m.first_buffer_committed {
                                m.first_buffer_committed = true;
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false)
                } else {
                    false
                }
            };
            if win.is_hidden_helper() {
                skip_redraw = true;
            } else if should_animate_map {
                let app_id = win.app_id();
                let tiling_mode_win =
                    self.tiling.settings.tiling_window_mode && self.is_auto_tile_candidate(&win);
                if tiling_mode_win {
                    let already_tiled = win
                        .meta
                        .lock()
                        .map(|m| m.tiled != ringo_ipc::TiledState::None)
                        .unwrap_or(false);
                    if !already_tiled {
                        self.auto_tile_on_window_open(win.id, false);
                    } else {
                        let last_rect = win
                            .meta
                            .lock()
                            .map(|m| m.last_rect)
                            .unwrap_or_default();
                        let ssd_h = win.ssd_height();
                        let expected_cw = last_rect.width.max(64);
                        let expected_ch = (last_rect.height - ssd_h).max(64);
                        let (cw, ch) = win.content_size();
                        if last_rect.width > 0
                            && last_rect.height > 0
                            && (cw != expected_cw || ch != expected_ch)
                        {
                            win.configure_rect_force(last_rect);
                            self.place_space_window(&win, (last_rect.x, last_rect.y));
                            self.snapshot_dirty = true;
                        }
                    }
                } else {
                    self.center_window_on_first_commit(&win);
                }
                if !is_desktop_icons_window(&app_id) {
                    let is_transient = win
                        .as_wayland()
                        .and_then(|w| w.toplevel())
                        .and_then(|t| t.parent())
                        .is_some();
                    let win_mon = win
                        .meta
                        .lock()
                        .map(|m| m.monitor.clone())
                        .unwrap_or_default();
                    let existing_origin = win
                        .meta
                        .lock()
                        .ok()
                        .and_then(|m| m.launcher_origin.clone());
                    let launcher_origin = if let Some(origin) = existing_origin {
                        Some(origin)
                    } else {
                        let resolved = self.consume_pending_launch_for_window(&win, is_transient);
                        if let Some(ref origin) = resolved {
                            if let Ok(mut m) = win.meta.lock() {
                                m.launcher_origin = Some(origin.clone());
                            }
                        }
                        resolved
                    };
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
                        .start_window_on_output(win.id, kind, None, win_mon);
                }
                crate::input::sync_pointer_focus_if_target_changed(self);
                force_all_redraw = true;
            } else if !self.snapshot_dirty && !self.animations.is_animating() {
                if let Some(elem) = self.space_window_for(&win) {
                    let outs = self.space.outputs_for_element(&elem);
                    if outs.len() == 1 {
                        single_dirty_output = Some(outs[0].name());
                    } else {
                        force_all_redraw = true;
                    }
                } else {
                    force_all_redraw = true;
                }
            } else {
                force_all_redraw = true;
            }
        }

        // Send initial configure and drive macOS Liquid Glass bloom/retract for XDG popups,
        // and re-clamp IME candidate popups whenever their buffer size changes on commit.
        match self.popups.find_popup(surface) {
            Some(PopupKind::Xdg(popup)) => {
                matched_role = true;
                force_all_redraw = true;
                let sent = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<XdgPopupSurfaceData>()
                        .map(|d| d.lock().unwrap_or_else(|e| e.into_inner()).initial_configure_sent)
                })
                .unwrap_or(true);
                if !sent {
                    let _ = popup.send_configure();
                }
                let pop_key = wl_surface_key(surface);
                let has_buf = surface_has_buffer(surface);
                let mut open_args = None;
                let mut close_args = None;
                if let Some(pm) = self.popup_meta.get_mut(&pop_key) {
                    let pg = popup.with_pending_state(|s| s.geometry);
                    if pg.size.w > 0 && pg.size.h > 0 {
                        pm.last_rect.width = pg.size.w;
                        pm.last_rect.height = pg.size.h;
                    }
                    if has_buf && !pm.has_buffer {
                        pm.has_buffer = true;
                        open_args = Some((pm.anchor_edge, pm.pivot));
                    } else if !has_buf && pm.has_buffer {
                        pm.has_buffer = false;
                        close_args = Some((
                            pm.output_name.clone(),
                            pm.anchor_edge,
                            pm.pivot,
                            pm.last_rect,
                        ));
                    }
                }
                if let Some((edge, pivot)) = open_args {
                    self.animations.start_popup_open(pop_key, edge, pivot);
                } else if let Some((out_name, edge, pivot, rect)) = close_args {
                    self.animations
                        .start_popup_close(pop_key, out_name, edge, pivot, rect);
                }
            }
            Some(PopupKind::InputMethod(im_popup)) => {
                matched_role = true;
                force_all_redraw = true;
                reposition_im_popup(self, &im_popup);
            }
            None => {}
        }

        // Re-arrange layer shell zones, send initial configure, and drive layer open/close anims.
        if let Some((out, ls, ns)) = self
            .layer_surfaces
            .iter()
            .find(|(_, ls, _)| ls.wl_surface() == surface)
            .cloned()
        {
            matched_role = true;
            let sent = with_states(surface, |states| {
                states
                    .data_map
                    .get::<LayerSurfaceData>()
                    .map(|d| d.lock().unwrap_or_else(|e| e.into_inner()).initial_configure_sent)
            })
            .unwrap_or(true);
            let lkey = wl_surface_key(surface);
            let has_buf = surface_has_buffer(surface);
            let cur_layer_state = with_states(surface, |states| {
                *states
                    .cached_state
                    .get::<LayerSurfaceCachedState>()
                    .current()
            });
            let layer_props_changed = self
                .layer_last_cached_state
                .get(&lkey)
                .is_none_or(|prev| !layer_cached_state_eq(prev, &cur_layer_state));
            let mut map = layer_map_for_output(&out);
            let prev_rect = self.layer_last_rects.get(&lkey).copied();
            let pre_geo = map.layer_geometry(&ls);
            let pre_rect = pre_geo
                .map(|g| RectI32::new(g.loc.x, g.loc.y, g.size.w.max(1), g.size.h.max(1)));
            let needs_arrange = !sent
                || self.workarea_dirty
                || layer_props_changed
                || pre_rect != prev_rect
                || (has_buf && !self.layer_has_buffer.contains(&lkey))
                || (!has_buf && self.layer_has_buffer.contains(&lkey));
            let mut peer_layers_to_reconfigure: Vec<WlrLayerSurface> = Vec::new();
            let geo_opt = if needs_arrange {
                map.arrange();
                self.layer_last_cached_state.insert(lkey, cur_layer_state);
                if layer_props_changed {
                    for peer in map.layers() {
                        if peer.wl_surface() != surface {
                            let peer_sent = with_states(peer.wl_surface(), |states| {
                                states
                                    .data_map
                                    .get::<LayerSurfaceData>()
                                    .map(|d| {
                                        d.lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .initial_configure_sent
                                    })
                            })
                            .unwrap_or(false);
                            if peer_sent {
                                peer_layers_to_reconfigure.push(peer.layer_surface().clone());
                            }
                        }
                    }
                }
                map.layer_geometry(&ls)
            } else {
                pre_geo
            };
            let nz = map.non_exclusive_zone();
            drop(map);
            let out_geo = self.output_geometry_rect(&out);
            let cur_wa = RectI32::new(
                out_geo.x + nz.loc.x,
                out_geo.y + nz.loc.y,
                nz.size.w.max(64),
                nz.size.h.max(64),
            );
            let wa_differs = self.workarea_dirty
                || self.tiling.last_workareas.get(&out.name()).copied() != Some(cur_wa);

            if !sent {
                ls.layer_surface().send_configure();
                tracing::debug!("sent initial configure for layer surface {ns}");
            } else {
                ls.layer_surface().send_pending_configure();
            }
            for peer_ls in peer_layers_to_reconfigure {
                peer_ls.send_pending_configure();
            }

            let mut layer_state_changed = false;
            if has_buf {
                let cur_rect = geo_opt
                    .map(|g| RectI32::new(g.loc.x, g.loc.y, g.size.w.max(1), g.size.h.max(1)));
                if cur_rect != prev_rect {
                    layer_state_changed = true;
                }
                if !self.layer_has_buffer.contains(&lkey) {
                    layer_state_changed = true;
                    self.layer_has_buffer.insert(lkey);
                    self.animations.start_layer_open(&out.name(), &ns);
                } else if ns == "ringo-notch" {
                    if let (Some(prev), Some(cur)) = (prev_rect, cur_rect) {
                        if prev.height <= 52 && cur.height > 64 {
                            self.animations.start_notch_expand(&out.name());
                        } else if prev.height > 64 && cur.height <= 52 {
                            self.animations.start_notch_collapse(&out.name(), prev);
                        }
                    }
                }
                if let Some(rect) = cur_rect {
                    self.layer_last_rects.insert(lkey, rect);
                }
            } else if self.layer_has_buffer.remove(&lkey) {
                layer_state_changed = true;
                let prev = self.layer_last_rects.remove(&lkey);
                let rect_opt = geo_opt
                    .map(|g| RectI32::new(g.loc.x, g.loc.y, g.size.w.max(1), g.size.h.max(1)))
                    .or(prev);
                if let Some(rect) = rect_opt {
                    self.animations.start_layer_close(
                        &out.name(),
                        &ns,
                        ls.layer() == Layer::Overlay,
                        rect,
                    );
                }
            }
            let workarea_changed = if wa_differs {
                let changed = self.refit_tiled_windows_if_workarea_changed();
                self.workarea_dirty = false;
                changed
            } else {
                false
            };
            if workarea_changed || layer_state_changed {
                self.snapshot_dirty = true;
            }
            if layer_props_changed || layer_state_changed {
                crate::input::sync_pointer_focus_if_target_changed(self);
            }
            if workarea_changed {
                force_all_redraw = true;
            } else if !force_all_redraw {
                single_dirty_output = Some(out.name());
            }
        }

        if !matched_role {
            let mut cur = surface.clone();
            for _ in 0..16 {
                let Some(parent) = smithay::wayland::compositor::get_parent(&cur) else {
                    break;
                };
                if let Some(win) = self.ringo_window_by_surface(&parent) {
                    if win.is_hidden_helper() {
                        skip_redraw = true;
                        matched_role = true;
                    } else if let Some(elem) = self.space_window_for(win) {
                        let outs = self.space.outputs_for_element(&elem);
                        if outs.len() == 1 {
                            single_dirty_output = Some(outs[0].name());
                            matched_role = true;
                        }
                    }
                    break;
                }
                if let Some((out, _, _)) = self
                    .layer_surfaces
                    .iter()
                    .find(|(_, ls, _)| ls.wl_surface() == &parent)
                {
                    single_dirty_output = Some(out.name());
                    matched_role = true;
                    break;
                }
                cur = parent;
            }
        }

        if !skip_redraw {
            if !matched_role || force_all_redraw {
                self.needs_redraw = true;
            } else if let Some(out_name) = single_dirty_output {
                self.dirty_outputs.insert(out_name);
            } else {
                self.needs_redraw = true;
            }
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.live_surface_count = self.live_surface_count.saturating_sub(1);
        self.idle_inhibitors.remove(surface);
        self.shortcut_inhibitors.remove(surface);
        let skey = wl_surface_key(surface);
        self.layer_has_buffer.remove(&skey);
        self.layer_last_rects.remove(&skey);
        self.layer_last_cached_state.remove(&skey);
        if let Some(pm) = self.popup_meta.remove(&skey) {
            if pm.has_buffer {
                self.animations.start_popup_close(
                    skey,
                    pm.output_name,
                    pm.anchor_edge,
                    pm.pivot,
                    pm.last_rect,
                );
            }
        }
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface))
            .map(|w| w.id)
        {
            self.remove_window_by_id(id);
        }
        self.needs_redraw = true;
    }
}

impl BufferHandler for RingoState {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for RingoState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for RingoState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        if let Some(supported) = &self.primary_dmabuf_formats {
            let fmt = dmabuf.format();
            let ok = if fmt.modifier == Modifier::Invalid {
                supported.iter().any(|f| f.code == fmt.code)
            } else {
                supported.contains(&fmt)
            };
            if !ok {
                tracing::debug!(?fmt, "rejecting unsupported DMA-BUF format/modifier");
                notifier.failed();
                return;
            }
        }
        let _ = notifier.successful::<Self>();
    }
}

impl DrmSyncobjHandler for RingoState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.syncobj_state.as_mut()
    }
}

impl OutputHandler for RingoState {}

impl XdgShellHandler for RingoState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window = Window::new_wayland_window(surface.clone());
        // Initial configure MUST wait until the client's first commit per xdg-shell spec.
        self.register_wayland_window(window);
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        // Layer-shell popups arrive here first with `parent == None`, then get parented and
        // tracked in `WlrLayerShellHandler::new_popup`. Avoid double-tracking them here.
        if surface.get_parent_surface().is_some() {
            let resolved_out = unconstrain_popup_to_output(self, &surface, positioner);
            let meta = compute_popup_track_meta(self, &surface, &positioner, None, resolved_out.as_ref());
            let skey = wl_surface_key(surface.wl_surface());
            self.popup_meta.insert(skey, meta);
            let _ = self.popups.track_popup(PopupKind::Xdg(surface));
            self.needs_redraw = true;
        } else {
            surface.with_pending_state(|s| {
                s.geometry = positioner.get_geometry();
                s.positioner = positioner;
            });
        }
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: WlSeat, _serial: Serial) {}

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        unconstrain_popup_to_output(self, &surface, positioner);
        surface.send_repositioned(token);
        let _ = surface.send_configure();
        self.needs_redraw = true;
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(win) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface.wl_surface()))
            .cloned()
        {
            if !win.is_hidden_helper() {
                self.apply_tile_state(win.id, ringo_ipc::TiledState::Maximized);
            }
        }
        surface.send_configure();
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(win) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface.wl_surface()))
            .cloned()
        {
            if !win.is_hidden_helper()
                && (!self.tiling.settings.tiling_window_mode || !self.is_auto_tile_candidate(&win))
            {
                self.apply_tile_state(win.id, ringo_ipc::TiledState::None);
            }
        }
        surface.send_configure();
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        if let Some(win) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface.wl_surface()))
            .cloned()
        {
            if !win.is_hidden_helper() {
                self.toggle_fullscreen_space(win.id);
            }
        }
        surface.send_configure();
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(win) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface.wl_surface()))
            .cloned()
        {
            if !win.is_hidden_helper() && win.is_fullscreen() {
                self.toggle_fullscreen_space(win.id);
            }
        }
        surface.send_configure();
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface.wl_surface()))
            .map(|w| w.id)
        {
            self.minimize_window(id);
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: WlSeat, _serial: Serial) {
        if let Some(win) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface.wl_surface()))
            .cloned()
        {
            if win.is_hidden_helper() {
                return;
            }
            let pos = self.pointer_location;
            self.start_window_move_grab(win.id, pos);
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: WlSeat,
        _serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        if let Some(win) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface.wl_surface()))
            .cloned()
        {
            if win.is_hidden_helper() {
                return;
            }
            let left_edge = matches!(
                edges,
                xdg_toplevel::ResizeEdge::Left
                    | xdg_toplevel::ResizeEdge::TopLeft
                    | xdg_toplevel::ResizeEdge::BottomLeft
            );
            let right_edge = matches!(
                edges,
                xdg_toplevel::ResizeEdge::Right
                    | xdg_toplevel::ResizeEdge::TopRight
                    | xdg_toplevel::ResizeEdge::BottomRight
            );
            let top_edge = matches!(
                edges,
                xdg_toplevel::ResizeEdge::Top
                    | xdg_toplevel::ResizeEdge::TopLeft
                    | xdg_toplevel::ResizeEdge::TopRight
            );
            let bottom_edge = matches!(
                edges,
                xdg_toplevel::ResizeEdge::Bottom
                    | xdg_toplevel::ResizeEdge::BottomLeft
                    | xdg_toplevel::ResizeEdge::BottomRight
            );
            let pos = self.pointer_location;
            self.start_window_resize_grab(win.id, pos, left_edge, right_edge, top_edge, bottom_edge);
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface.wl_surface()))
            .map(|w| w.id)
        {
            self.remove_window_by_id(id);
        }
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        if let Some(rw) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(surface.wl_surface()))
            .cloned()
        {
            if self.sync_hidden_helper_state(&rw) {
                return;
            }
        }
        self.reposition_spotlight_if_needed(surface.wl_surface());
        self.snapshot_dirty = true;
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        if self
            .windows
            .iter()
            .any(|w| w.wl_surface().as_ref() == Some(surface.wl_surface()) && w.is_hidden_helper())
        {
            return;
        }
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }
}

impl RingoState {
    fn apply_wayland_decoration_mode(
        &mut self,
        toplevel: &ToplevelSurface,
        mode: XdgDecorationMode,
    ) {
        let resolved_mode = match mode {
            XdgDecorationMode::ClientSide => XdgDecorationMode::ClientSide,
            _ => XdgDecorationMode::ServerSide,
        };
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(resolved_mode);
        });
        let want_ssd = resolved_mode == XdgDecorationMode::ServerSide;
        let maybe_rw = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(toplevel.wl_surface()))
            .cloned();
        if let Some(rw) = maybe_rw {
            let (prev_applied, tiled, last_rect) = {
                let mut m = rw.meta.lock().unwrap_or_else(|e| e.into_inner());
                m.ssd_enabled = want_ssd;
                (m.applied_ssd_h, m.tiled, m.last_rect)
            };
            // Initial configure MUST wait for the client's first `wl_surface.commit()` so clients
            // like Obsidian/VSCodium/TradingView that send `get_toplevel_decoration` followed by
            // `set_mode(ClientSide)` before committing receive their exact mode cleanly.
            if toplevel.is_initial_configure_sent() {
                let new_ssd_h = rw.ssd_height();
                if prev_applied != new_ssd_h {
                    if tiled != ringo_ipc::TiledState::None
                        && last_rect.width > 0
                        && last_rect.height > 0
                    {
                        rw.configure_rect(last_rect);
                        self.place_space_window(&rw, (last_rect.x, last_rect.y));
                    } else {
                        let (cw, ch) = rw.content_size();
                        let outer = RectI32::new(last_rect.x, last_rect.y, cw, ch + new_ssd_h);
                        rw.configure_rect(outer);
                        self.place_space_window(&rw, (outer.x, outer.y));
                    }
                }
                toplevel.send_pending_configure();
                self.snapshot_dirty = true;
                self.needs_redraw = true;
            }
        } else if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}

impl XdgDecorationHandler for RingoState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.apply_wayland_decoration_mode(&toplevel, XdgDecorationMode::ServerSide);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: XdgDecorationMode) {
        self.apply_wayland_decoration_mode(&toplevel, mode);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.apply_wayland_decoration_mode(&toplevel, XdgDecorationMode::ServerSide);
    }
}

fn layer_surface_arrange_priority(namespace: &str) -> u8 {
    match namespace {
        "ringo-glass-panel" => 0,
        "ringo-glass-left-bar" => 1,
        "ringo-glass-corner" => 2,
        _ => 3,
    }
}

impl WlrLayerShellHandler for RingoState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let out = if let Some(wl_out) = output.as_ref() {
            Output::from_resource(wl_out)
                .filter(|o| self.outputs.iter().any(|live| live == o))
        } else {
            self.active_output()
        };
        let Some(out) = out else {
            tracing::debug!(
                "closing layer surface {namespace} requested on dead or unavailable output"
            );
            surface.send_close();
            return;
        };
        let layer_surf = LayerSurface::new(surface, namespace.clone());
        let mut map = layer_map_for_output(&out);
        let new_prio = layer_surface_arrange_priority(&namespace);
        let mut reordered: Vec<LayerSurface> = Vec::new();
        if new_prio < 3 {
            // Keep canonical outer-edge arrangement order on each output so exclusive zones
            // never depend on map order or get subtracted by bottom Dock (`Layer::Overlay`):
            //   0. "ringo-glass-panel" (owns full top width 0..W, 0..28)
            //   1. "ringo-glass-left-bar" (sits flush below top panel at 0..28, 28..H)
            //   2. "ringo-glass-corner" (topmost concave fillet at 27..48, 27..48)
            //   3. All other layers (preserving relative intra-layer Z-order)
            reordered.extend(
                map.layers()
                    .filter(|ls| layer_surface_arrange_priority(ls.namespace()) > new_prio)
                    .cloned(),
            );
            for ls in reordered.iter().rev() {
                map.unmap_layer(ls);
            }
            let _ = map.map_layer(&layer_surf);
            for ls in &reordered {
                let _ = map.map_layer(ls);
            }
        } else {
            let _ = map.map_layer(&layer_surf);
        }
        map.arrange();
        drop(map);
        for ls in &reordered {
            let initial_configure_sent = with_states(ls.wl_surface(), |states| {
                states
                    .data_map
                    .get::<LayerSurfaceData>()
                    .map(|d| d.lock().unwrap_or_else(|e| e.into_inner()).initial_configure_sent)
            })
            .unwrap_or(false);
            if initial_configure_sent {
                ls.layer_surface().send_pending_configure();
            }
        }
        tracing::debug!("mapped layer surface {namespace} on output {}", out.name());
        self.layer_surfaces.push((out, layer_surf, namespace));
        self.workarea_dirty = true;
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    fn new_popup(&mut self, parent: WlrLayerSurface, popup: PopupSurface) {
        let positioner = popup.with_pending_state(|s| s.positioner);
        let resolved_out = unconstrain_popup_to_output(self, &popup, positioner);
        let out_opt = self
            .layer_surfaces
            .iter()
            .find(|(_, ls, _)| ls.wl_surface() == parent.wl_surface())
            .map(|(o, _, _)| o.clone());
        let hint = out_opt.as_ref().map(|o| (o, &parent));
        let meta = compute_popup_track_meta(self, &popup, &positioner, hint, resolved_out.as_ref());
        let skey = wl_surface_key(popup.wl_surface());
        self.popup_meta.insert(skey, meta);
        let _ = self.popups.track_popup(PopupKind::Xdg(popup));
        self.needs_redraw = true;
    }

    fn ack_configure(&mut self, _surface: WlSurface, _configure: LayerSurfaceConfigure) {}

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let wl = surface.wl_surface().clone();
        let skey = wl_surface_key(&wl);
        let had_buf = self.layer_has_buffer.remove(&skey);
        let last_rect = self.layer_last_rects.remove(&skey);
        self.layer_last_cached_state.remove(&skey);
        let mut closing_info = None;
        self.layer_surfaces.retain(|(out, ls, ns)| {
            if ls.wl_surface() == &wl {
                let mut map = layer_map_for_output(out);
                if had_buf {
                    let rect_opt = map
                        .layer_geometry(ls)
                        .map(|g| RectI32::new(g.loc.x, g.loc.y, g.size.w.max(1), g.size.h.max(1)))
                        .or(last_rect);
                    if let Some(rect) = rect_opt {
                        closing_info = Some((
                            out.name(),
                            ns.clone(),
                            ls.layer() == Layer::Overlay,
                            rect,
                        ));
                    }
                }
                map.unmap_layer(ls);
                map.arrange();
                false
            } else {
                true
            }
        });
        if let Some((out_name, ns, is_overlay, rect)) = closing_info {
            self.animations
                .start_layer_close(&out_name, &ns, is_overlay, rect);
        }
        self.refit_tiled_windows_if_workarea_changed();
        self.workarea_dirty = false;
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum KeyboardFocusTarget {
    Wayland(WlSurface),
    X11(X11Surface),
}

impl KeyboardFocusTarget {
    pub fn wl_surface_owned(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(s) => Some(s.clone()),
            Self::X11(s) => s.wl_surface(),
        }
    }
}

impl IsAlive for KeyboardFocusTarget {
    fn alive(&self) -> bool {
        match self {
            Self::Wayland(s) => s.alive(),
            Self::X11(s) => s.alive(),
        }
    }
}

impl WaylandFocus for KeyboardFocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            Self::Wayland(s) => Some(Cow::Borrowed(s)),
            Self::X11(s) => s.wl_surface().map(Cow::Owned),
        }
    }
}

impl KeyboardTarget<RingoState> for KeyboardFocusTarget {
    fn enter(
        &self,
        seat: &Seat<RingoState>,
        data: &mut RingoState,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
        match self {
            Self::Wayland(s) => KeyboardTarget::enter(s, seat, data, keys, serial),
            Self::X11(s) => KeyboardTarget::enter(s, seat, data, keys, serial),
        }
    }

    fn leave(&self, seat: &Seat<RingoState>, data: &mut RingoState, serial: Serial) {
        match self {
            Self::Wayland(s) => KeyboardTarget::leave(s, seat, data, serial),
            Self::X11(s) => KeyboardTarget::leave(s, seat, data, serial),
        }
    }

    fn key(
        &self,
        seat: &Seat<RingoState>,
        data: &mut RingoState,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: u32,
    ) {
        match self {
            Self::Wayland(s) => KeyboardTarget::key(s, seat, data, key, state, serial, time),
            Self::X11(s) => KeyboardTarget::key(s, seat, data, key, state, serial, time),
        }
    }

    fn modifiers(
        &self,
        seat: &Seat<RingoState>,
        data: &mut RingoState,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        match self {
            Self::Wayland(s) => KeyboardTarget::modifiers(s, seat, data, modifiers, serial),
            Self::X11(s) => KeyboardTarget::modifiers(s, seat, data, modifiers, serial),
        }
    }
}

impl SeatHandler for RingoState {
    type KeyboardFocus = KeyboardFocusTarget;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&KeyboardFocusTarget>) {
        let dh = &self.display_handle;
        let client = focused
            .and_then(|f| f.wl_surface())
            .and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client.clone());
        set_primary_focus(dh, seat, client);
        self.sync_x11_active_window(focused);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.needs_redraw = true;
    }
}

impl SelectionHandler for RingoState {
    type SelectionUserData = ();

    fn new_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        source: Option<smithay::wayland::selection::SelectionSource>,
        _seat: Seat<Self>,
    ) {
        if let Some(xwm) = &mut self.xwm {
            if let Some(src) = source {
                let mimes = src.mime_types();
                let _ = xwm.new_selection(ty, Some(mimes));
            } else {
                let _ = xwm.new_selection(ty, None);
            }
        }
    }

    fn send_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        mime_type: String,
        fd: std::os::unix::io::OwnedFd,
        _seat: Seat<Self>,
        _user_data: &Self::SelectionUserData,
    ) {
        if let Some(xwm) = &mut self.xwm {
            let _ = xwm.send_selection(ty, mime_type, fd, self.loop_handle.clone());
        }
    }
}

impl DataDeviceHandler for RingoState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for RingoState {
    fn started(&mut self, _source: Option<WlDataSource>, icon: Option<WlSurface>, _seat: Seat<Self>) {
        self.dnd_icon = icon;
        self.needs_redraw = true;
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.dnd_icon = None;
        self.needs_redraw = true;
    }
}
impl ServerDndGrabHandler for RingoState {}

impl PrimarySelectionHandler for RingoState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

impl DataControlHandler for RingoState {
    fn data_control_state(&self) -> &DataControlState {
        &self.data_control_state
    }
}

impl FractionalScaleHandler for RingoState {}

impl PointerConstraintsHandler for RingoState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        crate::input::sync_pointer_focus_if_target_changed(self);
        if pointer
            .current_focus()
            .as_ref()
            .is_some_and(|f| f == surface)
        {
            let surf_loc = crate::input::surface_location_and_bounds(self, surface)
                .map(|(loc, _)| loc)
                .unwrap_or_default();
            crate::input::maybe_activate_pointer_constraint(self, surface, surf_loc);
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        if pointer
            .current_focus()
            .as_ref()
            .is_none_or(|f| f != surface)
        {
            return;
        }
        let is_locked = with_pointer_constraint(surface, pointer, |c| {
            matches!(c.as_deref(), Some(PointerConstraint::Locked(_)))
        });
        if !is_locked {
            return;
        }
        if let Some((surf_loc, _)) = crate::input::surface_location_and_bounds(self, surface) {
            self.pointer_location = surf_loc + location;
            crate::input::clamp_pointer(self);
            self.needs_redraw = true;
        }
    }
}

impl KeyboardShortcutsInhibitHandler for RingoState {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        inhibitor.activate();
        self.shortcut_inhibitors.insert(inhibitor.wl_surface().clone());
    }

    fn inhibitor_destroyed(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        self.shortcut_inhibitors.remove(inhibitor.wl_surface());
    }
}

impl IdleInhibitHandler for RingoState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.insert(surface);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.remove(&surface);
    }
}

impl IdleNotifierHandler for RingoState {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle_notifier_state
    }
}

impl InputMethodHandler for RingoState {
    fn new_popup(&mut self, surface: ImPopupSurface) {
        reposition_im_popup(self, &surface);
        let _ = self.popups.track_popup(PopupKind::InputMethod(surface));
        self.needs_redraw = true;
    }

    fn dismiss_popup(&mut self, surface: ImPopupSurface) {
        // Explicitly remove the reused `zwp_input_popup_surface_v2` from its previous parent's
        // `PopupTree`; `PopupManager::cleanup()` only drops dead surfaces and would leave a live
        // Fcitx5 popup orphaned on the previously focused window/monitor.
        let kind = PopupKind::InputMethod(surface);
        if let Ok(root) = find_popup_root_surface(&kind) {
            let _ = PopupManager::dismiss_popup(&root, &kind);
        }
        self.popups.cleanup();
        self.needs_redraw = true;
    }

    fn popup_repositioned(&mut self, surface: ImPopupSurface) {
        reposition_im_popup(self, &surface);
        self.needs_redraw = true;
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        // NOTE (Smithay 0.7.1): `PopupKind::InputMethod::geometry()` returns this rectangle
        // directly, and `Window::render_elements` / `surface_under` / `bbox_with_popups`
        // compute `self.geometry().loc + popup.location() - popup.geometry().loc` while
        // `LayerSurface` computes `geo.loc + popup.location() - popup.geometry().loc`.
        // Returning global monitor coordinates here would subtract the parent window's own
        // global position and kick primary-monitor IME popups onto the (0, 0) secondary monitor!
        // Instead, return the parent surface's local geometry offset so `popup.location()`
        // stays strictly in parent surface-local coordinates.
        let mut target = parent.clone();
        while let Some(up) = smithay::wayland::compositor::get_parent(&target) {
            target = up;
        }
        if let Some(rw) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(&target))
        {
            let geo_loc = rw.geometry_loc();
            let (w, h) = rw.content_size();
            return Rectangle::new(geo_loc, (w.max(1), h.max(1)).into());
        }
        for (out, ls, _) in &self.layer_surfaces {
            if ls.wl_surface() == &target {
                let map = layer_map_for_output(out);
                if let Some(geo) = map.layer_geometry(ls) {
                    return Rectangle::new((0, 0).into(), geo.size);
                }
            }
        }
        if let Some(popup) = self.popups.find_popup(&target) {
            return popup.geometry();
        }
        Rectangle::new((0, 0).into(), (100, 32).into())
    }
}

impl XdgActivationHandler for RingoState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        let launcher_origin = self.consume_pending_launch_by_token(token.as_str());
        self.xdg_activation_state.remove_token(&token);
        self.xdg_activation_state
            .retain_tokens(|_, d| d.timestamp.elapsed() < std::time::Duration::from_secs(30));

        let Some((id, app_id, hidden_helper, first_committed, win_mon)) = self
            .windows
            .iter()
            .find(|w| w.wl_surface().as_ref() == Some(&surface))
            .map(|w| {
                let (hidden, committed, mon) = w
                    .meta
                    .lock()
                    .map(|m| (m.hidden_helper, m.first_buffer_committed, m.monitor.clone()))
                    .unwrap_or((false, false, String::new()));
                (w.id, w.app_id(), hidden, committed, mon)
            })
        else {
            return;
        };
        if hidden_helper {
            return;
        }

        if let Some(ref origin) = launcher_origin {
            if let Some(win) = self.windows.iter().find(|w| w.id == id) {
                if let Ok(mut meta) = win.meta.lock() {
                    meta.launcher_origin = Some(origin.clone());
                }
            }
        }

        if self.should_grant_activation(&token_data, id) {
            self.focus_window(id);
            if let Some(origin) = launcher_origin {
                if first_committed
                    && !self.animations.is_window_launcher_opening(id)
                    && !is_spotlight_window(&app_id)
                    && !is_desktop_icons_window(&app_id)
                    && self.rect_belongs_to_output(&win_mon, origin.rect)
                {
                    self.animations.start_window_on_output(
                        id,
                        WindowAnimKind::LauncherOpen { from: origin.rect },
                        None,
                        win_mon,
                    );
                    self.needs_redraw = true;
                }
            }
        } else {
            tracing::debug!(
                target_window = id,
                focused_window = ?self.focused_window_id,
                has_serial = token_data.serial.is_some(),
                age_ms = token_data.timestamp.elapsed().as_millis(),
                "ignored unsolicited xdg_activation request to preserve active window"
            );
        }
    }
}

impl XWaylandShellHandler for RingoState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    fn surface_associated(
        &mut self,
        _xwm: smithay::xwayland::xwm::XwmId,
        wl_surface: WlSurface,
        surface: X11Surface,
    ) {
        let g = surface.geometry();
        for out in &self.outputs {
            if let Some(og) = self.space.output_geometry(out) {
                let on_out = if g.size.w > 0 && g.size.h > 0 {
                    og.overlaps(g)
                } else {
                    og.contains(g.loc)
                };
                if on_out {
                    out.enter(&wl_surface);
                }
            }
        }
        // Newly mapped X11 windows receive `focus_window` before their WlSurface is
        // associated; complete Wayland + X11 keyboard focus once XWayland binds the surface.
        let matches_focused = self
            .windows
            .iter()
            .find(|w| w.as_x11() == Some(&surface))
            .is_some_and(|w| self.focused_window_id == Some(w.id));
        if matches_focused {
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(
                    self,
                    Some(KeyboardFocusTarget::X11(surface.clone())),
                    smithay::utils::SERIAL_COUNTER.next_serial(),
                );
            }
        }
        if surface.is_override_redirect() {
            crate::input::sync_pointer_focus_if_target_changed(self);
        }
        self.needs_redraw = true;
    }
}

impl SessionLockHandler for RingoState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        crate::input::deactivate_active_pointer_constraint(self);
        self.cancel_mouse_gesture();
        self.overlays.begin_lock();
        self.cancel_interactive_grab();
        // Confirm the ext-session-lock-v1 lock immediately so external lockers don't hang.
        confirmation.lock();
        self.active_session_locker = None;
        self.notify_screen_lock_changed(true);
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    fn unlock(&mut self) {
        self.active_session_locker = None;
        self.overlays.locked = false;
        self.overlays.clear_cache_if_idle();
        self.snapshot_dirty = true;
        self.needs_redraw = true;
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        if let Some(out) = Output::from_resource(&output) {
            let size = out.current_mode().map(|m| m.size).unwrap_or((1920, 1080).into());
            surface.with_pending_state(|state| {
                state.size = Some((size.w as u32, size.h as u32).into());
            });
            surface.send_configure();
            self.lock_surfaces.insert(out.name(), surface);
        }
    }
}

impl smithay::wayland::tablet_manager::TabletSeatHandler for RingoState {}

impl smithay::wayland::foreign_toplevel_list::ForeignToplevelListHandler for RingoState {
    fn foreign_toplevel_list_state(
        &mut self,
    ) -> &mut smithay::wayland::foreign_toplevel_list::ForeignToplevelListState {
        &mut self.foreign_toplevel_state
    }
}

delegate_compositor!(RingoState);
delegate_xdg_shell!(RingoState);
delegate_xdg_decoration!(RingoState);
delegate_layer_shell!(RingoState);
delegate_shm!(RingoState);
delegate_dmabuf!(RingoState);
delegate_drm_syncobj!(RingoState);
delegate_output!(RingoState);
delegate_seat!(RingoState);
delegate_data_device!(RingoState);
delegate_primary_selection!(RingoState);
delegate_data_control!(RingoState);
delegate_viewporter!(RingoState);
delegate_single_pixel_buffer!(RingoState);
delegate_fractional_scale!(RingoState);
delegate_cursor_shape!(RingoState);
delegate_presentation!(RingoState);
delegate_content_type!(RingoState);
delegate_relative_pointer!(RingoState);
delegate_pointer_constraints!(RingoState);
delegate_pointer_gestures!(RingoState);
delegate_keyboard_shortcuts_inhibit!(RingoState);
delegate_idle_inhibit!(RingoState);
delegate_idle_notify!(RingoState);
delegate_text_input_manager!(RingoState);
delegate_input_method_manager!(RingoState);
delegate_virtual_keyboard_manager!(RingoState);
delegate_xdg_activation!(RingoState);
delegate_xwayland_shell!(RingoState);
delegate_session_lock!(RingoState);
delegate_foreign_toplevel_list!(RingoState);

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::utils::Size;

    /// Mirrors Smithay 0.7.1 `Window::render_elements` + `scene.rs` coordinate math so tests
    /// verify the exact output-local pixel position rendered on each monitor.
    fn simulate_window_im_popup_screen_pos(
        elem_loc: Point<i32, Logical>,
        win_geo_loc: Point<i32, Logical>,
        parent_geo_loc: Point<i32, Logical>,
        popup_location: Point<i32, Logical>,
        out_geo_loc: Point<i32, Logical>,
    ) -> Point<i32, Logical> {
        let rel_log = Point::from((
            elem_loc.x - win_geo_loc.x - out_geo_loc.x,
            elem_loc.y - win_geo_loc.y - out_geo_loc.y,
        ));
        let offset = Point::from((
            win_geo_loc.x + popup_location.x - parent_geo_loc.x,
            win_geo_loc.y + popup_location.y - parent_geo_loc.y,
        ));
        rel_log + offset
    }

    #[test]
    fn im_popup_on_right_primary_monitor_stays_on_primary_not_left_secondary() {
        let secondary = Rectangle::<i32, Logical>::new((0, 0).into(), (1920, 1080).into());
        let primary = Rectangle::<i32, Logical>::new((1920, 0).into(), (1920, 1080).into());
        let primary_wa = Rectangle::<i32, Logical>::new((1920, 32).into(), (1920, 976).into());

        // Window on primary monitor (DP-2 at x=1920, y=0) with cursor at (400, 500, 2x20).
        let elem_loc = Point::from((1920, 32));
        let win_geo_loc = Point::from((0, 0));
        let parent_geo_loc = win_geo_loc;
        let surface_global = elem_loc - win_geo_loc;
        let cursor = Rectangle::new((400, 500).into(), (2, 20).into());
        let popup_size = Size::from((320, 44));

        let desired = compute_im_popup_global_location(surface_global, cursor, popup_size, primary_wa);
        assert_eq!(desired, Point::from((2320, 552)));

        let popup_location = Point::from((
            desired.x - elem_loc.x + parent_geo_loc.x,
            desired.y - elem_loc.y + parent_geo_loc.y,
        ));

        // On primary monitor (DP-2), popup renders directly below the caret at (400, 552).
        let on_primary = simulate_window_im_popup_screen_pos(
            elem_loc,
            win_geo_loc,
            parent_geo_loc,
            popup_location,
            primary.loc,
        );
        assert_eq!(on_primary, Point::from((400, 552)));
        assert!(Rectangle::new((0, 0).into(), primary.size).contains(on_primary));

        // On secondary monitor (HDMI-A-1 at x=0), popup is far outside [0..1920) so never drawn there.
        let on_secondary = simulate_window_im_popup_screen_pos(
            elem_loc,
            win_geo_loc,
            parent_geo_loc,
            popup_location,
            secondary.loc,
        );
        assert_eq!(on_secondary, Point::from((2320, 552)));
        assert!(!Rectangle::new((0, 0).into(), secondary.size).contains(on_secondary));
    }

    #[test]
    fn im_popup_with_csd_shadow_and_maximize_transition_stays_pixel_exact() {
        let primary_loc = Point::from((1920, 0));
        let primary_wa = Rectangle::<i32, Logical>::new((1920, 32).into(), (1920, 976).into());

        // GTK4 CSD window on primary monitor with 26x20 drop-shadow margin.
        let elem_loc = Point::from((2100, 100));
        let initial_csd = Point::from((26, 20));
        let surface_global = elem_loc - initial_csd;
        let cursor = Rectangle::new((100, 200).into(), (2, 20).into());
        let popup_size = Size::from((280, 44));

        let desired = compute_im_popup_global_location(surface_global, cursor, popup_size, primary_wa);
        assert_eq!(desired, Point::from((2174, 300)));

        let popup_loc = Point::from((
            desired.x - elem_loc.x + initial_csd.x,
            desired.y - elem_loc.y + initial_csd.y,
        ));
        let on_primary = simulate_window_im_popup_screen_pos(
            elem_loc,
            initial_csd,
            initial_csd,
            popup_loc,
            primary_loc,
        );
        assert_eq!(on_primary, Point::from((254, 300)));

        // Window gets maximized -> CSD shadow becomes (0, 0) while cached parent_geo_loc stays (26, 20).
        let max_elem_loc = Point::from((1920, 32));
        let max_csd = Point::from((0, 0));
        let max_desired = compute_im_popup_global_location(max_elem_loc, cursor, popup_size, primary_wa);
        let compensated_loc = Point::from((
            max_desired.x - max_elem_loc.x + initial_csd.x,
            max_desired.y - max_elem_loc.y + initial_csd.y,
        ));
        let on_primary_max = simulate_window_im_popup_screen_pos(
            max_elem_loc,
            max_csd,
            initial_csd,
            compensated_loc,
            primary_loc,
        );
        assert_eq!(on_primary_max, Point::from((100, 252)));
    }

    #[test]
    fn im_popup_flips_above_near_dock_and_slides_left_at_right_edge() {
        let primary_wa = Rectangle::<i32, Logical>::new((1920, 32).into(), (1920, 976).into());
        let surface_global = Point::from((1920, 32));
        // Cursor near bottom-right corner (e.g. chat input above Dock).
        let cursor = Rectangle::new((1700, 940).into(), (2, 20).into());
        let popup_size = Size::from((300, 44));

        let desired = compute_im_popup_global_location(surface_global, cursor, popup_size, primary_wa);
        // X slides left to 1920 + 1920 - 300 = 3540; Y flips above caret to 972 - 44 = 928.
        assert_eq!(desired, Point::from((3540, 928)));
    }

    #[test]
    fn select_output_prefers_anchor_and_largest_overlap_over_csd_shadow_bleed() {
        // Secondary on left (listed first, mimicking worst-case HashMap iteration order), primary on right.
        let outputs = [
            Rectangle::<i32, Logical>::new((0, 0).into(), (1920, 1080).into()),
            Rectangle::<i32, Logical>::new((1920, 0).into(), (1920, 1080).into()),
        ];

        // Primary-monitor window whose CSD shadow extends 26px onto the secondary monitor.
        let win_rect = Rectangle::new((1894, 32).into(), (1000, 800).into());
        let anchor_on_primary = Point::from((2100, 300));
        assert_eq!(
            select_output_index_for_anchor(&outputs, anchor_on_primary, win_rect),
            Some(1)
        );

        // Window straddling both monitors with caret currently on the secondary side.
        let straddle_rect = Rectangle::new((1500, 100).into(), (1000, 700).into());
        let anchor_on_secondary = Point::from((1700, 400));
        assert_eq!(
            select_output_index_for_anchor(&outputs, anchor_on_secondary, straddle_rect),
            Some(0)
        );

        // Anchor out-of-bounds falls back to largest overlap area (primary).
        let out_of_bounds_anchor = Point::from((4000, 300));
        assert_eq!(
            select_output_index_for_anchor(&outputs, out_of_bounds_anchor, win_rect),
            Some(1)
        );
    }

    #[test]
    fn xdg_decoration_manager_honors_ssd_and_csd_negotiation() {
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;
        use std::collections::HashMap;
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        fn drain_events(sock: &mut UnixStream) -> Vec<(u32, u16, Vec<u8>)> {
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match sock.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("read events: {e}"),
                }
            }
            let mut out = Vec::new();
            let mut off = 0usize;
            while off + 8 <= raw.len() {
                let obj = u32::from_ne_bytes(raw[off..off + 4].try_into().unwrap());
                let size_op = u32::from_ne_bytes(raw[off + 4..off + 8].try_into().unwrap());
                let size = (size_op >> 16) as usize;
                let op = (size_op & 0xffff) as u16;
                assert!(size >= 8 && off + size <= raw.len(), "malformed Wayland message");
                out.push((obj, op, raw[off + 8..off + size].to_vec()));
                off += size;
            }
            out
        }

        let mut display: Display<RingoState> = Display::new().expect("display init");
        let event_loop: EventLoop<'static, RingoState> =
            EventLoop::try_new().expect("event loop init");
        let mut state = RingoState::new(
            display.handle(),
            event_loop.handle(),
            event_loop.get_signal(),
            "ringo-deco-test".into(),
            None,
        );

        let (server_sock, mut client_sock) = UnixStream::pair().expect("socket pair");
        display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let mut wire = Vec::new();
        TestWaylandClient::push_msg(&mut wire, 1, 1, &[2]); // wl_display.get_registry(2)
        client_sock.write_all(&wire).expect("send get_registry");
        display.dispatch_clients(&mut state).expect("server dispatch");
        display.flush_clients().expect("server flush");
        client_sock.set_nonblocking(true).expect("set_nonblocking");

        let mut globals: HashMap<String, (u32, u32)> = HashMap::new();
        for (obj, op, body) in drain_events(&mut client_sock) {
            if obj == 2 && op == 0 && body.len() >= 12 {
                let name = u32::from_ne_bytes(body[0..4].try_into().unwrap());
                let slen = u32::from_ne_bytes(body[4..8].try_into().unwrap()) as usize;
                let padded = (slen + 3) & !3;
                if slen > 1 && 8 + padded + 4 <= body.len() {
                    let iface = std::str::from_utf8(&body[8..8 + slen - 1]).expect("utf8 iface");
                    let ver = u32::from_ne_bytes(body[8 + padded..12 + padded].try_into().unwrap());
                    globals.insert(iface.to_string(), (name, ver));
                }
            }
        }

        assert!(globals.contains_key("xdg_wm_base"), "xdg_wm_base missing: {globals:?}");
        assert!(
            globals.contains_key("zxdg_decoration_manager_v1"),
            "zxdg_decoration_manager_v1 must be advertised: {globals:?}"
        );

        let (comp_name, comp_ver) = globals["wl_compositor"];
        let (xdg_name, xdg_ver) = globals["xdg_wm_base"];
        let (deco_name, deco_ver) = globals["zxdg_decoration_manager_v1"];

        let mut bind_wire = Vec::new();
        TestWaylandClient::push_bind(&mut bind_wire, 2, comp_name, "wl_compositor", comp_ver.min(4), 3);
        TestWaylandClient::push_bind(&mut bind_wire, 2, xdg_name, "xdg_wm_base", xdg_ver.min(2), 4);
        TestWaylandClient::push_bind(
            &mut bind_wire,
            2,
            deco_name,
            "zxdg_decoration_manager_v1",
            deco_ver.min(1),
            5,
        );
        client_sock.write_all(&bind_wire).expect("send binds");
        display.dispatch_clients(&mut state).expect("dispatch binds");
        display.flush_clients().expect("flush binds");
        let _ = drain_events(&mut client_sock);

        // 1. Client requests ServerSide (mode=2) before first commit (Blender/Spotify/Ark/Chromium --app).
        // Wayland client object IDs must be strictly sequential starting right after 5.
        let mut w1 = Vec::new();
        TestWaylandClient::push_msg(&mut w1, 3, 0, &[6]); // create_surface
        TestWaylandClient::push_msg(&mut w1, 4, 2, &[7, 6]); // get_xdg_surface
        TestWaylandClient::push_msg(&mut w1, 7, 1, &[8]); // get_toplevel
        TestWaylandClient::push_msg(&mut w1, 5, 1, &[9, 8]); // get_toplevel_decoration(new_id=9, tl=8)
        TestWaylandClient::push_msg(&mut w1, 9, 1, &[2]); // set_mode(ServerSide=2)
        TestWaylandClient::push_msg(&mut w1, 6, 6, &[]); // commit
        client_sock.write_all(&w1).expect("send ssd toplevel");
        display.dispatch_clients(&mut state).expect("dispatch ssd");
        display.flush_clients().expect("flush ssd");

        let ev1 = drain_events(&mut client_sock);
        let mode1 = ev1
            .iter()
            .find(|(obj, op, b)| *obj == 9 && *op == 0 && b.len() == 4)
            .map(|(_, _, b)| u32::from_ne_bytes(b[0..4].try_into().unwrap()));
        assert_eq!(mode1, Some(2), "compositor must configure ServerSide(2); events={ev1:?}");
        let rw1 = state.windows.last().expect("ssd window");
        assert!(rw1.has_ssd());
        assert_eq!(rw1.ssd_height(), crate::render::SSD_TITLEBAR_HEIGHT);

        // 2. Client requests ClientSide (mode=1) before first commit (Obsidian/VSCodium/TradingView).
        let mut w2 = Vec::new();
        TestWaylandClient::push_msg(&mut w2, 3, 0, &[10]);
        TestWaylandClient::push_msg(&mut w2, 4, 2, &[11, 10]);
        TestWaylandClient::push_msg(&mut w2, 11, 1, &[12]);
        TestWaylandClient::push_msg(&mut w2, 5, 1, &[13, 12]);
        TestWaylandClient::push_msg(&mut w2, 13, 1, &[1]); // set_mode(ClientSide=1)
        TestWaylandClient::push_msg(&mut w2, 10, 6, &[]);
        client_sock.write_all(&w2).expect("send csd toplevel");
        display.dispatch_clients(&mut state).expect("dispatch csd");
        display.flush_clients().expect("flush csd");

        let ev2 = drain_events(&mut client_sock);
        let mode2 = ev2
            .iter()
            .find(|(obj, op, b)| *obj == 13 && *op == 0 && b.len() == 4)
            .map(|(_, _, b)| u32::from_ne_bytes(b[0..4].try_into().unwrap()));
        assert_eq!(mode2, Some(1), "compositor must configure ClientSide(1); events={ev2:?}");
        let rw2 = state.windows.last().expect("csd window");
        assert!(!rw2.has_ssd());
        assert_eq!(rw2.ssd_height(), 0);

        // 3. Pure-CSD client does not bind/request decoration manager (GTK3/4, Thunderbird, LocalSend).
        let mut w3 = Vec::new();
        TestWaylandClient::push_msg(&mut w3, 3, 0, &[14]);
        TestWaylandClient::push_msg(&mut w3, 4, 2, &[15, 14]);
        TestWaylandClient::push_msg(&mut w3, 15, 1, &[16]);
        TestWaylandClient::push_msg(&mut w3, 14, 6, &[]);
        client_sock.write_all(&w3).expect("send pure-csd toplevel");
        display.dispatch_clients(&mut state).expect("dispatch pure-csd");
        display.flush_clients().expect("flush pure-csd");

        let rw3 = state.windows.last().expect("pure-csd window");
        assert!(!rw3.has_ssd());
        assert_eq!(rw3.ssd_height(), 0);
    }

    #[test]
    fn ssd_window_geometry_separates_outer_and_client_rects() {
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let mut display: Display<RingoState> = Display::new().expect("display init");
        let event_loop: EventLoop<'static, RingoState> =
            EventLoop::try_new().expect("event loop init");
        let mut state = RingoState::new(
            display.handle(),
            event_loop.handle(),
            event_loop.get_signal(),
            "ringo-ssd-geo".into(),
            None,
        );
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let (win_id, _tl_id) = client.create_toplevel(&mut display, &mut state, None);
        let rw = state.windows.iter().find(|w| w.id == win_id).unwrap().clone();
        rw.meta.lock().unwrap().ssd_enabled = true;
        assert_eq!(rw.ssd_height(), crate::render::SSD_TITLEBAR_HEIGHT);

        let outer = RectI32::new(100, 32, 1200, 800);
        rw.configure_rect(outer);
        state.place_space_window(&rw, (outer.x, outer.y));

        let elem = state.space_window_for(&rw).unwrap();
        let elem_loc = state.space.element_location(&elem).unwrap();
        assert_eq!(elem_loc, (100, 32 + crate::render::SSD_TITLEBAR_HEIGHT).into());
        let tl_pending = elem.toplevel().unwrap().with_pending_state(|s| s.size);
        assert_eq!(
            tl_pending,
            Some((1200, 800 - crate::render::SSD_TITLEBAR_HEIGHT).into())
        );

        // Fullscreen disables SSD height automatically.
        rw.meta.lock().unwrap().tiled = ringo_ipc::TiledState::Fullscreen;
        assert!(!rw.has_ssd());
        assert_eq!(rw.ssd_height(), 0);
    }

    /// Minimal raw-wire Wayland test client so compositor Z-order, workarea refit,
    /// focus handoff, and `xdg_activation_v1` invariants can be verified in-process
    /// without external processes or dlopen'ing `libwayland-client`.
    struct TestWaylandClient {
        sock: std::os::unix::net::UnixStream,
        client: Client,
        globals: std::collections::HashMap<String, (u32, u32)>,
        next_id: u32,
        compositor_id: u32,
        xdg_base_id: u32,
        seat_id: u32,
        spb_id: u32,
        viewporter_id: u32,
    }

    impl TestWaylandClient {
        fn push_msg(buf: &mut Vec<u8>, obj: u32, opcode: u16, payload: &[u32]) {
            let size = (8 + payload.len() * 4) as u32;
            buf.extend_from_slice(&obj.to_ne_bytes());
            buf.extend_from_slice(&((size << 16) | u32::from(opcode)).to_ne_bytes());
            for word in payload {
                buf.extend_from_slice(&word.to_ne_bytes());
            }
        }

        fn push_bind(buf: &mut Vec<u8>, registry: u32, name: u32, iface: &str, version: u32, new_id: u32) {
            let mut body = Vec::new();
            body.extend_from_slice(&name.to_ne_bytes());
            let str_len = (iface.len() + 1) as u32;
            body.extend_from_slice(&str_len.to_ne_bytes());
            body.extend_from_slice(iface.as_bytes());
            body.push(0);
            while body.len() % 4 != 0 {
                body.push(0);
            }
            body.extend_from_slice(&version.to_ne_bytes());
            body.extend_from_slice(&new_id.to_ne_bytes());

            let size = (8 + body.len()) as u32;
            buf.extend_from_slice(&registry.to_ne_bytes());
            buf.extend_from_slice(&(size << 16).to_ne_bytes());
            buf.extend_from_slice(&body);
        }

        fn connect(
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
        ) -> Self {
            use std::io::{Read, Write};
            use std::os::unix::net::UnixStream;
            use std::sync::Arc;

            let (server_sock, mut client_sock) = UnixStream::pair().expect("socket pair");
            let client = display
                .handle()
                .insert_client(server_sock, Arc::new(ClientState::default()))
                .expect("insert client");

            let mut wire = Vec::new();
            Self::push_msg(&mut wire, 1, 1, &[2]); // wl_display.get_registry(2)
            client_sock.write_all(&wire).expect("send get_registry");
            display.dispatch_clients(state).expect("dispatch registry");
            display.flush_clients().expect("flush registry");

            client_sock.set_nonblocking(true).expect("nonblocking");
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match client_sock.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("read globals: {e}"),
                }
            }

            let mut globals = std::collections::HashMap::<String, (u32, u32)>::new();
            let mut off = 0usize;
            while off + 8 <= raw.len() {
                let obj = u32::from_ne_bytes(raw[off..off + 4].try_into().unwrap());
                let size_op = u32::from_ne_bytes(raw[off + 4..off + 8].try_into().unwrap());
                let size = (size_op >> 16) as usize;
                let op = size_op & 0xffff;
                if obj == 2 && op == 0 && size >= 20 {
                    let name = u32::from_ne_bytes(raw[off + 8..off + 12].try_into().unwrap());
                    let slen = u32::from_ne_bytes(raw[off + 12..off + 16].try_into().unwrap()) as usize;
                    let padded = (slen + 3) & !3;
                    if slen > 1 && off + 16 + padded + 4 <= off + size {
                        let iface = std::str::from_utf8(&raw[off + 16..off + 16 + slen - 1])
                            .expect("utf8 iface");
                        let ver = u32::from_ne_bytes(
                            raw[off + 16 + padded..off + 20 + padded].try_into().unwrap(),
                        );
                        globals.insert(iface.to_string(), (name, ver));
                    }
                }
                off += size;
            }

            let (comp_name, comp_ver) = globals["wl_compositor"];
            let (xdg_name, xdg_ver) = globals["xdg_wm_base"];
            let (seat_name, seat_ver) = globals["wl_seat"];
            let (spb_name, spb_ver) = globals["wp_single_pixel_buffer_manager_v1"];
            let (vp_name, vp_ver) = globals["wp_viewporter"];

            let mut bind_wire = Vec::new();
            Self::push_bind(&mut bind_wire, 2, comp_name, "wl_compositor", comp_ver.min(4), 3);
            Self::push_bind(&mut bind_wire, 2, xdg_name, "xdg_wm_base", xdg_ver.min(2), 4);
            Self::push_bind(&mut bind_wire, 2, seat_name, "wl_seat", seat_ver.min(5), 5);
            Self::push_bind(
                &mut bind_wire,
                2,
                spb_name,
                "wp_single_pixel_buffer_manager_v1",
                spb_ver.min(1),
                6,
            );
            Self::push_bind(&mut bind_wire, 2, vp_name, "wp_viewporter", vp_ver.min(1), 7);
            client_sock.write_all(&bind_wire).expect("send binds");
            display.dispatch_clients(state).expect("dispatch binds");
            display.flush_clients().expect("flush binds");

            Self {
                sock: client_sock,
                client,
                globals,
                next_id: 8,
                compositor_id: 3,
                xdg_base_id: 4,
                seat_id: 5,
                spb_id: 6,
                viewporter_id: 7,
            }
        }

        fn wl_fixed(v: f64) -> u32 {
            ((v * 256.0).round() as i32) as u32
        }

        fn wl_fixed_to_f64(bits: u32) -> f64 {
            (bits as i32) as f64 / 256.0
        }

        fn bind_global(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            iface: &str,
            max_ver: u32,
        ) -> u32 {
            use std::io::Write;
            let (name, ver) = self.globals[iface];
            let new_id = self.next_id;
            self.next_id += 1;
            let mut wire = Vec::new();
            Self::push_bind(&mut wire, 2, name, iface, ver.min(max_ver), new_id);
            self.sock.write_all(&wire).expect("send bind");
            display.dispatch_clients(state).expect("dispatch bind");
            display.flush_clients().expect("flush bind");
            new_id
        }

        fn drain_raw_events(&mut self) -> Vec<(u32, u16, Vec<u8>)> {
            use std::io::Read;
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match self.sock.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("read raw events: {e}"),
                }
            }
            let mut events = Vec::new();
            let mut off = 0usize;
            while off + 8 <= raw.len() {
                let obj = u32::from_ne_bytes(raw[off..off + 4].try_into().unwrap());
                let size_op = u32::from_ne_bytes(raw[off + 4..off + 8].try_into().unwrap());
                let size = (size_op >> 16) as usize;
                let op = (size_op & 0xffff) as u16;
                if size < 8 || off + size > raw.len() {
                    break;
                }
                events.push((obj, op, raw[off + 8..off + size].to_vec()));
                off += size;
            }
            events
        }

        fn send_words(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            wire: &[u8],
        ) {
            use std::io::Write;
            self.sock.write_all(wire).expect("send wire");
            display.dispatch_clients(state).expect("dispatch wire");
            display.flush_clients().expect("flush wire");
        }

        fn get_pointer(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
        ) -> u32 {
            let ptr_id = self.next_id;
            self.next_id += 1;
            let mut wire = Vec::new();
            Self::push_msg(&mut wire, self.seat_id, 0, &[ptr_id]); // wl_seat.get_pointer
            self.send_words(display, state, &wire);
            ptr_id
        }

        fn get_keyboard(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
        ) -> u32 {
            let kbd_id = self.next_id;
            self.next_id += 1;
            let mut wire = Vec::new();
            Self::push_msg(&mut wire, self.seat_id, 1, &[kbd_id]); // wl_seat.get_keyboard
            self.send_words(display, state, &wire);
            kbd_id
        }

        fn create_mapped_toplevel_with_surface(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            width: i32,
            height: i32,
        ) -> (u64, u32) {
            let surf_id = self.next_id;
            let (win_id, _xdg_surf_id, _toplevel_id) =
                self.create_mapped_toplevel_detailed(display, state, width, height, None, None);
            (win_id, surf_id)
        }

        fn create_mapped_layer_surface(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            layer: u32,
            anchor: u32,
            width: i32,
            height: i32,
            namespace: &str,
        ) -> u32 {
            self.create_mapped_layer_surface_with_exclusive_zone(
                display,
                state,
                layer,
                anchor,
                width,
                height,
                height,
                namespace,
            )
            .0
        }

        #[allow(clippy::too_many_arguments)]
        fn create_mapped_layer_surface_with_exclusive_zone(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            layer: u32,
            anchor: u32,
            width: i32,
            height: i32,
            exclusive_zone: i32,
            namespace: &str,
        ) -> (u32, u32, u32, Vec<(u32, u16, Vec<u8>)>) {
            self.create_mapped_layer_surface_with_exclusive_zone_and_margin(
                display,
                state,
                layer,
                anchor,
                width,
                height,
                exclusive_zone,
                (0, 0, 0, 0),
                namespace,
            )
        }

        #[allow(clippy::too_many_arguments)]
        fn create_mapped_layer_surface_with_exclusive_zone_and_margin(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            layer: u32,
            anchor: u32,
            width: i32,
            height: i32,
            exclusive_zone: i32,
            margin_trbl: (i32, i32, i32, i32),
            namespace: &str,
        ) -> (u32, u32, u32, Vec<(u32, u16, Vec<u8>)>) {
            let ls_mgr = self.bind_global(display, state, "zwlr_layer_shell_v1", 4);
            let _ = self.drain_raw_events();

            let surf_id = self.next_id;
            let ls_id = self.next_id + 1;
            self.next_id += 2;

            let mut wire = Vec::new();
            Self::push_msg(&mut wire, self.compositor_id, 0, &[surf_id]); // create_surface

            // zwlr_layer_shell_v1.get_layer_surface(id, surface, output=0, layer, namespace)
            let mut body = Vec::new();
            body.extend_from_slice(&ls_id.to_ne_bytes());
            body.extend_from_slice(&surf_id.to_ne_bytes());
            body.extend_from_slice(&0u32.to_ne_bytes());
            body.extend_from_slice(&layer.to_ne_bytes());
            let slen = (namespace.len() + 1) as u32;
            body.extend_from_slice(&slen.to_ne_bytes());
            body.extend_from_slice(namespace.as_bytes());
            body.push(0);
            while body.len() % 4 != 0 {
                body.push(0);
            }
            let size = (8 + body.len()) as u32;
            wire.extend_from_slice(&ls_mgr.to_ne_bytes());
            wire.extend_from_slice(&(size << 16).to_ne_bytes());
            wire.extend_from_slice(&body);

            Self::push_msg(&mut wire, ls_id, 0, &[width as u32, height as u32]); // set_size
            Self::push_msg(&mut wire, ls_id, 1, &[anchor]); // set_anchor
            Self::push_msg(&mut wire, ls_id, 2, &[exclusive_zone as u32]); // set_exclusive_zone
            if margin_trbl != (0, 0, 0, 0) {
                Self::push_msg(
                    &mut wire,
                    ls_id,
                    3,
                    &[
                        margin_trbl.0 as u32,
                        margin_trbl.1 as u32,
                        margin_trbl.2 as u32,
                        margin_trbl.3 as u32,
                    ],
                ); // set_margin(top, right, bottom, left)
            }
            Self::push_msg(&mut wire, surf_id, 6, &[]); // initial commit
            self.send_words(display, state, &wire);

            let mut all_events = self.drain_raw_events();
            let (serial, cfg_w, cfg_h) = all_events
                .iter()
                .find_map(|(obj, op, payload)| {
                    if *obj == ls_id && *op == 0 && payload.len() >= 12 {
                        let serial = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                        let w = u32::from_ne_bytes(payload[4..8].try_into().unwrap()) as i32;
                        let h = u32::from_ne_bytes(payload[8..12].try_into().unwrap()) as i32;
                        Some((serial, w, h))
                    } else {
                        None
                    }
                })
                .expect("zwlr_layer_surface_v1.configure serial");
            let buf_w = if width > 0 { width } else { cfg_w.max(1) };
            let buf_h = if height > 0 { height } else { cfg_h.max(1) };

            let buf_id = self.next_id;
            let vp_id = self.next_id + 1;
            self.next_id += 2;
            let mut commit_wire = Vec::new();
            Self::push_msg(&mut commit_wire, ls_id, 6, &[serial]); // ack_configure
            Self::push_msg(
                &mut commit_wire,
                self.spb_id,
                1,
                &[buf_id, u32::MAX, u32::MAX, u32::MAX, u32::MAX],
            );
            Self::push_msg(&mut commit_wire, self.viewporter_id, 1, &[vp_id, surf_id]);
            Self::push_msg(&mut commit_wire, vp_id, 2, &[buf_w as u32, buf_h as u32]);
            Self::push_msg(&mut commit_wire, surf_id, 1, &[buf_id, 0, 0]);
            Self::push_msg(&mut commit_wire, surf_id, 6, &[]);
            self.send_words(display, state, &commit_wire);
            all_events.extend(self.drain_raw_events());
            (surf_id, ls_id, vp_id, all_events)
        }

        fn ack_layer_surface_reconfigure(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            surf_id: u32,
            ls_id: u32,
            vp_id: u32,
            prior_events: &[(u32, u16, Vec<u8>)],
        ) -> (i32, i32) {
            let extra_events = self.drain_raw_events();
            let (serial, cfg_w, cfg_h) = prior_events
                .iter()
                .chain(extra_events.iter())
                .rev()
                .find_map(|(obj, op, payload)| {
                    if *obj == ls_id && *op == 0 && payload.len() >= 12 {
                        let serial = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                        let w = u32::from_ne_bytes(payload[4..8].try_into().unwrap()) as i32;
                        let h = u32::from_ne_bytes(payload[8..12].try_into().unwrap()) as i32;
                        Some((serial, w, h))
                    } else {
                        None
                    }
                })
                .expect("expected zwlr_layer_surface_v1 reconfigure event");
            let mut wire = Vec::new();
            Self::push_msg(&mut wire, ls_id, 6, &[serial]); // ack_configure
            Self::push_msg(&mut wire, vp_id, 2, &[cfg_w as u32, cfg_h as u32]); // set_destination
            Self::push_msg(&mut wire, surf_id, 6, &[]); // commit
            self.send_words(display, state, &wire);
            (cfg_w, cfg_h)
        }

        fn seat(&self, dh: &smithay::reexports::wayland_server::DisplayHandle) -> WlSeat {
            self.client
                .object_from_protocol_id::<WlSeat>(dh, self.seat_id)
                .expect("wl_seat resource")
        }

        /// Creates a new `xdg_toplevel` (with optional `parent_toplevel_proto_id`) and returns
        /// `(window_id, toplevel_proto_id)`.
        fn create_toplevel(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            parent_toplevel_proto_id: Option<u32>,
        ) -> (u64, u32) {
            use std::io::Write;
            let surf_id = self.next_id;
            let xdg_surf_id = self.next_id + 1;
            let toplevel_id = self.next_id + 2;
            self.next_id += 3;

            let mut wire = Vec::new();
            Self::push_msg(&mut wire, self.compositor_id, 0, &[surf_id]); // create_surface
            Self::push_msg(&mut wire, self.xdg_base_id, 2, &[xdg_surf_id, surf_id]); // get_xdg_surface
            Self::push_msg(&mut wire, xdg_surf_id, 1, &[toplevel_id]); // get_toplevel
            if let Some(parent_id) = parent_toplevel_proto_id {
                Self::push_msg(&mut wire, toplevel_id, 1, &[parent_id]); // set_parent
            }
            Self::push_msg(&mut wire, surf_id, 6, &[]); // wl_surface.commit
            self.sock.write_all(&wire).expect("send toplevel");
            display.dispatch_clients(state).expect("dispatch toplevel");
            display.flush_clients().expect("flush toplevel");

            let win_id = state.windows.last().expect("registered window").id;
            (win_id, toplevel_id)
        }

        fn push_str_msg(buf: &mut Vec<u8>, obj: u32, opcode: u16, s: &str) {
            let mut body = Vec::new();
            let str_len = (s.len() + 1) as u32;
            body.extend_from_slice(&str_len.to_ne_bytes());
            body.extend_from_slice(s.as_bytes());
            body.push(0);
            while body.len() % 4 != 0 {
                body.push(0);
            }
            let size = (8 + body.len()) as u32;
            buf.extend_from_slice(&obj.to_ne_bytes());
            buf.extend_from_slice(&((size << 16) | u32::from(opcode)).to_ne_bytes());
            buf.extend_from_slice(&body);
        }

        fn drain_events(&mut self) -> Vec<(u32, u16)> {
            use std::io::Read;
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match self.sock.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("read events: {e}"),
                }
            }
            let mut events = Vec::new();
            let mut off = 0usize;
            while off + 8 <= raw.len() {
                let obj = u32::from_ne_bytes(raw[off..off + 4].try_into().unwrap());
                let size_op = u32::from_ne_bytes(raw[off + 4..off + 8].try_into().unwrap());
                let size = (size_op >> 16) as usize;
                let op = (size_op & 0xffff) as u16;
                if size < 8 || off + size > raw.len() {
                    break;
                }
                events.push((obj, op));
                off += size;
            }
            events
        }

        /// Creates a mapped `xdg_toplevel` backed by a real 1x1 single-pixel buffer scaled via
        /// `wp_viewport.set_destination(width, height)` so hit-testing (`surface_under`) sees the
        /// exact logical geometry.
        fn create_mapped_toplevel(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            width: i32,
            height: i32,
        ) -> (u64, u32) {
            let (win_id, _xdg_surf_id, toplevel_id) =
                self.create_mapped_toplevel_detailed(display, state, width, height, None, None);
            (win_id, toplevel_id)
        }

        /// Creates a mapped `xdg_toplevel` with optional `app_id` and CSD window geometry
        /// `(gx, gy, gw, gh)`, returning `(window_id, xdg_surface_proto_id, toplevel_proto_id)`.
        fn create_mapped_toplevel_detailed(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            width: i32,
            height: i32,
            app_id: Option<&str>,
            window_geometry: Option<(i32, i32, i32, i32)>,
        ) -> (u64, u32, u32) {
            use std::io::{Read, Write};

            // Drain any stale events before creating the toplevel.
            let _ = self.drain_events();

            let surf_id = self.next_id;
            let xdg_surf_id = self.next_id + 1;
            let toplevel_id = self.next_id + 2;
            self.next_id += 3;

            let mut wire = Vec::new();
            Self::push_msg(&mut wire, self.compositor_id, 0, &[surf_id]); // create_surface
            Self::push_msg(&mut wire, self.xdg_base_id, 2, &[xdg_surf_id, surf_id]); // get_xdg_surface
            Self::push_msg(&mut wire, xdg_surf_id, 1, &[toplevel_id]); // get_toplevel
            if let Some(app_id) = app_id {
                Self::push_str_msg(&mut wire, toplevel_id, 3, app_id); // xdg_toplevel.set_app_id
            }
            Self::push_msg(&mut wire, surf_id, 6, &[]); // initial wl_surface.commit
            self.sock.write_all(&wire).expect("send toplevel");
            display.dispatch_clients(state).expect("dispatch toplevel");
            display.flush_clients().expect("flush toplevel");

            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match self.sock.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("read configure: {e}"),
                }
            }

            let mut configure_serial = None;
            let mut off = 0usize;
            while off + 8 <= raw.len() {
                let obj = u32::from_ne_bytes(raw[off..off + 4].try_into().unwrap());
                let size_op = u32::from_ne_bytes(raw[off + 4..off + 8].try_into().unwrap());
                let size = (size_op >> 16) as usize;
                let op = size_op & 0xffff;
                if obj == xdg_surf_id && op == 0 && size >= 12 {
                    configure_serial =
                        Some(u32::from_ne_bytes(raw[off + 8..off + 12].try_into().unwrap()));
                }
                off += size;
            }
            let serial = configure_serial.expect("xdg_surface.configure serial");

            let buf_id = self.next_id;
            let vp_id = self.next_id + 1;
            self.next_id += 2;

            let mut commit_wire = Vec::new();
            Self::push_msg(&mut commit_wire, xdg_surf_id, 4, &[serial]); // ack_configure
            if let Some((gx, gy, gw, gh)) = window_geometry {
                Self::push_msg(
                    &mut commit_wire,
                    xdg_surf_id,
                    3,
                    &[gx as u32, gy as u32, gw as u32, gh as u32],
                ); // set_window_geometry
            }
            Self::push_msg(
                &mut commit_wire,
                self.spb_id,
                1,
                &[buf_id, u32::MAX, u32::MAX, u32::MAX, u32::MAX],
            ); // create_u32_rgba_buffer
            Self::push_msg(&mut commit_wire, self.viewporter_id, 1, &[vp_id, surf_id]); // get_viewport
            Self::push_msg(
                &mut commit_wire,
                vp_id,
                2,
                &[width as u32, height as u32],
            ); // wp_viewport.set_destination
            Self::push_msg(&mut commit_wire, surf_id, 1, &[buf_id, 0, 0]); // wl_surface.attach
            Self::push_msg(&mut commit_wire, surf_id, 6, &[]); // wl_surface.commit
            self.sock.write_all(&commit_wire).expect("send buffer commit");
            display.dispatch_clients(state).expect("dispatch buffer commit");
            display.flush_clients().expect("flush buffer commit");

            let win_id = state.windows.last().expect("registered window").id;
            (win_id, xdg_surf_id, toplevel_id)
        }

        /// Creates a mapped `xdg_popup` parented to `parent_xdg_surf_id`, returning `popup_proto_id`.
        fn create_mapped_popup(
            &mut self,
            display: &mut smithay::reexports::wayland_server::Display<RingoState>,
            state: &mut RingoState,
            parent_xdg_surf_id: u32,
            anchor_x: i32,
            anchor_y: i32,
            width: i32,
            height: i32,
        ) -> u32 {
            use std::io::{Read, Write};

            let _ = self.drain_events();

            let pos_id = self.next_id;
            let surf_id = self.next_id + 1;
            let xdg_surf_id = self.next_id + 2;
            let popup_id = self.next_id + 3;
            self.next_id += 4;

            let mut wire = Vec::new();
            Self::push_msg(&mut wire, self.xdg_base_id, 1, &[pos_id]); // create_positioner
            Self::push_msg(&mut wire, pos_id, 1, &[width as u32, height as u32]); // set_size
            Self::push_msg(
                &mut wire,
                pos_id,
                2,
                &[anchor_x as u32, anchor_y as u32, 1, 1],
            ); // set_anchor_rect
            Self::push_msg(&mut wire, self.compositor_id, 0, &[surf_id]); // create_surface
            Self::push_msg(&mut wire, self.xdg_base_id, 2, &[xdg_surf_id, surf_id]); // get_xdg_surface
            Self::push_msg(
                &mut wire,
                xdg_surf_id,
                2,
                &[popup_id, parent_xdg_surf_id, pos_id],
            ); // get_popup
            Self::push_msg(&mut wire, surf_id, 6, &[]); // initial wl_surface.commit
            self.sock.write_all(&wire).expect("send popup");
            display.dispatch_clients(state).expect("dispatch popup");
            display.flush_clients().expect("flush popup");

            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match self.sock.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("read popup configure: {e}"),
                }
            }

            let mut configure_serial = None;
            let mut off = 0usize;
            while off + 8 <= raw.len() {
                let obj = u32::from_ne_bytes(raw[off..off + 4].try_into().unwrap());
                let size_op = u32::from_ne_bytes(raw[off + 4..off + 8].try_into().unwrap());
                let size = (size_op >> 16) as usize;
                let op = size_op & 0xffff;
                if obj == xdg_surf_id && op == 0 && size >= 12 {
                    configure_serial =
                        Some(u32::from_ne_bytes(raw[off + 8..off + 12].try_into().unwrap()));
                }
                off += size;
            }
            let serial = configure_serial.expect("popup xdg_surface.configure serial");

            let buf_id = self.next_id;
            let vp_id = self.next_id + 1;
            self.next_id += 2;

            let mut commit_wire = Vec::new();
            Self::push_msg(&mut commit_wire, xdg_surf_id, 4, &[serial]); // ack_configure
            Self::push_msg(
                &mut commit_wire,
                self.spb_id,
                1,
                &[buf_id, u32::MAX, u32::MAX, u32::MAX, u32::MAX],
            ); // create_u32_rgba_buffer
            Self::push_msg(&mut commit_wire, self.viewporter_id, 1, &[vp_id, surf_id]); // get_viewport
            Self::push_msg(
                &mut commit_wire,
                vp_id,
                2,
                &[width as u32, height as u32],
            ); // wp_viewport.set_destination
            Self::push_msg(&mut commit_wire, surf_id, 1, &[buf_id, 0, 0]); // wl_surface.attach
            Self::push_msg(&mut commit_wire, surf_id, 6, &[]); // wl_surface.commit
            self.sock.write_all(&commit_wire).expect("send popup buffer commit");
            display.dispatch_clients(state).expect("dispatch popup buffer commit");
            display.flush_clients().expect("flush popup buffer commit");

            popup_id
        }
    }

    fn init_test_compositor() -> (
        smithay::reexports::wayland_server::Display<RingoState>,
        smithay::reexports::calloop::EventLoop<'static, RingoState>,
        RingoState,
    ) {
        use smithay::output::{Mode, PhysicalProperties, Subpixel};
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_server::Display;

        let display: Display<RingoState> = Display::new().expect("display init");
        let event_loop: EventLoop<'static, RingoState> =
            EventLoop::try_new().expect("event loop init");
        let mut state = RingoState::new(
            display.handle(),
            event_loop.handle(),
            event_loop.get_signal(),
            "ringo-zorder-test".into(),
            None,
        );
        state.settings.tiling.tiling_window_mode = false;
        state.tiling.settings.tiling_window_mode = false;
        let output = Output::new(
            "DP-2".into(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "Ringo".into(),
                model: "Test".into(),
            },
        );
        let mode = Mode {
            size: (1920, 1080).into(),
            refresh: 60_000,
        };
        output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
        output.set_preferred(mode);
        state.add_output(output, (0, 0).into(), true);
        (display, event_loop, state)
    }

    fn space_window_ids(state: &RingoState) -> Vec<u64> {
        state
            .space
            .elements()
            .filter_map(|elem| state.ringo_window_for_space_elem(elem).map(|rw| rw.id))
            .collect()
    }

    fn is_window_pending_activated(state: &RingoState, id: u64) -> bool {
        state
            .windows
            .iter()
            .find(|w| w.id == id)
            .and_then(|w| w.as_wayland())
            .and_then(|w| w.toplevel())
            .is_some_and(|tl| {
                tl.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Activated))
            })
    }

    #[test]
    fn move_window_preserving_z_order_keeps_active_window_on_top() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (win_a, _) = client.create_toplevel(&mut display, &mut state, None);
        let (win_b, _) = client.create_toplevel(&mut display, &mut state, None);
        let (settings_win, _) = client.create_toplevel(&mut display, &mut state, None);

        assert_eq!(space_window_ids(&state), vec![win_a, win_b, settings_win]);
        assert_eq!(state.focused_window_id, Some(settings_win));

        let elem_a = state
            .space_window_for(&state.windows.iter().find(|w| w.id == win_a).unwrap().clone())
            .unwrap();
        let elem_b = state
            .space_window_for(&state.windows.iter().find(|w| w.id == win_b).unwrap().clone())
            .unwrap();

        state.move_window_preserving_z_order(&elem_a, (40, 80));
        state.move_window_preserving_z_order(&elem_b, (120, 140));

        assert_eq!(
            space_window_ids(&state),
            vec![win_a, win_b, settings_win],
            "repositioning background windows must preserve exact Z-order"
        );
        assert_eq!(state.space.element_location(&elem_a), Some((40, 80).into()));
        assert_eq!(state.space.element_location(&elem_b), Some((120, 140).into()));
        assert_eq!(state.focused_window_id, Some(settings_win));
        assert!(is_window_pending_activated(&state, settings_win));
        assert!(!is_window_pending_activated(&state, win_a));
        assert!(!is_window_pending_activated(&state, win_b));
    }

    #[test]
    fn workarea_refit_preserves_settings_window_z_order_activation_and_workspaces() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (bg_tiled, _) = client.create_toplevel(&mut display, &mut state, None);
        let (bg_ws1, _) = client.create_toplevel(&mut display, &mut state, None);
        let (settings_win, _) = client.create_toplevel(&mut display, &mut state, None);

        // Tile `bg_tiled` on workspace 0 and maximize `bg_ws1` on workspace 1.
        state.tile_window_to_rect(
            bg_tiled,
            RectI32::new(0, 0, 960, 1080),
            Some("DP-2".into()),
            false,
            true,
            false,
            None,
        );
        let ws1 = state.workspaces.create_desktop_space();
        if let Some(rw) = state.windows.iter().find(|w| w.id == bg_ws1) {
            let mut m = rw.meta.lock().unwrap();
            m.workspace = ws1;
            m.is_tiled = false;
            m.tiled = ringo_ipc::TiledState::Maximized;
            m.tiled_rect = Some(RectI32::new(0, 32, 1920, 970));
            m.tile_workarea = Some(RectI32::new(0, 32, 1920, 970));
        }
        // Mark `bg_tiled` with a stale workarea so refit executes as if Dock changed height.
        if let Some(rw) = state.windows.iter().find(|w| w.id == bg_tiled) {
            let mut m = rw.meta.lock().unwrap();
            m.tile_workarea = Some(RectI32::new(0, 32, 1920, 970));
        }

        // Bring System Settings to front & focus it above the background tiled windows.
        state.focus_window(settings_win);
        assert_eq!(state.focused_window_id, Some(settings_win));
        assert_eq!(space_window_ids(&state).last().copied(), Some(settings_win));
        assert!(is_window_pending_activated(&state, settings_win));

        // Simulate workarea change (e.g., toggling Dock visibility/autohide in System Settings).
        state.refit_tiled_windows_for_workareas(None);

        assert_eq!(
            space_window_ids(&state).last().copied(),
            Some(settings_win),
            "System Settings must remain topmost after workarea refit of background tiled windows"
        );
        assert_eq!(state.focused_window_id, Some(settings_win));
        assert!(
            is_window_pending_activated(&state, settings_win),
            "System Settings must remain Activated after workarea refit"
        );
        assert!(
            !is_window_pending_activated(&state, bg_tiled),
            "background tiled window must not steal Activated state during workarea refit"
        );
        assert!(
            !is_window_pending_activated(&state, bg_ws1),
            "other-workspace maximized window must not steal Activated state"
        );
        let bg_ws1_workspace = state
            .windows
            .iter()
            .find(|w| w.id == bg_ws1)
            .unwrap()
            .workspace();
        assert_eq!(
            bg_ws1_workspace, ws1,
            "workarea refit must not drag tiled windows from other workspaces onto active workspace"
        );
    }

    #[test]
    fn center_window_on_first_commit_does_not_raise_background_window_above_active() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (bg_win_id, _) = client.create_toplevel(&mut display, &mut state, None);
        let (settings_win, _) = client.create_toplevel(&mut display, &mut state, None);
        assert_eq!(space_window_ids(&state).last().copied(), Some(settings_win));

        let bg_rw = state.windows.iter().find(|w| w.id == bg_win_id).unwrap().clone();
        state.center_window_on_first_commit(&bg_rw);

        assert_eq!(space_window_ids(&state).last().copied(), Some(settings_win));
        assert_eq!(state.focused_window_id, Some(settings_win));
        assert!(is_window_pending_activated(&state, settings_win));
    }

    #[test]
    fn xdg_activation_blocks_unsolicited_background_focus_steal_and_allows_valid_handoffs() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client_bg = TestWaylandClient::connect(&mut display, &mut state);
        let mut client_settings = TestWaylandClient::connect(&mut display, &mut state);

        let (bg_win, _) = client_bg.create_toplevel(&mut display, &mut state, None);
        let (settings_win, _) = client_settings.create_toplevel(&mut display, &mut state, None);
        let bg_surf = state
            .windows
            .iter()
            .find(|w| w.id == bg_win)
            .unwrap()
            .wl_surface()
            .unwrap();
        let settings_surf = state
            .windows
            .iter()
            .find(|w| w.id == settings_win)
            .unwrap()
            .wl_surface()
            .unwrap();

        assert_eq!(state.focused_window_id, Some(settings_win));

        // 1. Unsolicited background activation without serial must be rejected.
        let unsolicited_no_serial = XdgActivationTokenData {
            client_id: Some(client_bg.client.id()),
            serial: None,
            app_id: None,
            surface: Some(bg_surf.clone()),
            timestamp: std::time::Instant::now(),
            user_data: Default::default(),
        };
        let tok1 = state
            .xdg_activation_state
            .create_external_token(unsolicited_no_serial.clone())
            .0
            .clone();
        XdgActivationHandler::request_activation(
            &mut state,
            tok1.clone(),
            unsolicited_no_serial,
            bg_surf.clone(),
        );
        assert_eq!(
            state.focused_window_id,
            Some(settings_win),
            "unsolicited background activation without serial must not steal focus"
        );
        assert_eq!(space_window_ids(&state).last().copied(), Some(settings_win));
        assert!(
            state.xdg_activation_state.data_for_token(&tok1).is_none(),
            "used activation token must be removed"
        );

        // 2. Background client presenting a serial from an unfocused surface must also be rejected.
        let unsolicited_with_serial = XdgActivationTokenData {
            client_id: Some(client_bg.client.id()),
            serial: Some((
                smithay::utils::SERIAL_COUNTER.next_serial(),
                client_bg.seat(&display.handle()),
            )),
            app_id: None,
            surface: Some(bg_surf.clone()),
            timestamp: std::time::Instant::now(),
            user_data: Default::default(),
        };
        let tok2 = state
            .xdg_activation_state
            .create_external_token(unsolicited_with_serial.clone())
            .0
            .clone();
        XdgActivationHandler::request_activation(
            &mut state,
            tok2,
            unsolicited_with_serial,
            bg_surf.clone(),
        );
        assert_eq!(
            state.focused_window_id,
            Some(settings_win),
            "unfocused background client must not steal focus even with a stale serial"
        );

        // 3. Expired external token (> 10s old) must be rejected.
        let expired_data = XdgActivationTokenData {
            client_id: None,
            serial: None,
            app_id: None,
            surface: None,
            timestamp: std::time::Instant::now() - std::time::Duration::from_secs(15),
            user_data: Default::default(),
        };
        let tok3 = state
            .xdg_activation_state
            .create_external_token(expired_data.clone())
            .0
            .clone();
        XdgActivationHandler::request_activation(&mut state, tok3, expired_data, bg_surf.clone());
        assert_eq!(state.focused_window_id, Some(settings_win));

        // 4. Fresh compositor-created external token (e.g. `LaunchApp` from Dock) must succeed.
        let (ext_tok, ext_data) = {
            let (t, d) = state.xdg_activation_state.create_external_token(None);
            (t.clone(), d.clone())
        };
        XdgActivationHandler::request_activation(&mut state, ext_tok, ext_data, bg_surf.clone());
        assert_eq!(
            state.focused_window_id,
            Some(bg_win),
            "compositor-created LaunchApp activation token must focus target window"
        );

        // 5. Focused client handing off focus with a valid serial must succeed.
        state.focus_window(settings_win);
        let handoff_data = XdgActivationTokenData {
            client_id: Some(client_settings.client.id()),
            serial: Some((
                smithay::utils::SERIAL_COUNTER.next_serial(),
                client_settings.seat(&display.handle()),
            )),
            app_id: None,
            surface: Some(settings_surf),
            timestamp: std::time::Instant::now(),
            user_data: Default::default(),
        };
        let tok5 = state
            .xdg_activation_state
            .create_external_token(handoff_data.clone())
            .0
            .clone();
        XdgActivationHandler::request_activation(&mut state, tok5, handoff_data, bg_surf);
        assert_eq!(
            state.focused_window_id,
            Some(bg_win),
            "focused window handoff with serial must be granted"
        );
    }

    #[test]
    fn closing_dialog_returns_focus_to_parent_or_mru_not_creation_order() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        // Create System Settings first, then another app later in creation order.
        let (settings_win, settings_proto) = client.create_toplevel(&mut display, &mut state, None);
        let (other_win, _) = client.create_toplevel(&mut display, &mut state, None);

        // User brings System Settings to front (MRU = [settings_win, other_win]).
        state.focus_window(settings_win);
        assert_eq!(state.focused_window_id, Some(settings_win));

        // 1. Non-parented dialog closes -> focus returns to MRU (`settings_win`), not `other_win`.
        let (unparented_dlg, _) = client.create_toplevel(&mut display, &mut state, None);
        assert_eq!(state.focused_window_id, Some(unparented_dlg));
        state.remove_window_by_id(unparented_dlg);
        assert_eq!(
            state.focused_window_id,
            Some(settings_win),
            "closing a dialog must return focus to MRU window rather than newest creation-order window"
        );
        assert_eq!(space_window_ids(&state).last().copied(), Some(settings_win));

        // 2. Parented dialog (`xdg_toplevel.set_parent(settings)`) closes -> returns to parent even
        //    if `other_win` was touched right before.
        state.focus_window(other_win);
        let (parented_dlg, _) =
            client.create_toplevel(&mut display, &mut state, Some(settings_proto));
        assert_eq!(state.focused_window_id, Some(parented_dlg));
        state.remove_window_by_id(parented_dlg);
        assert_eq!(
            state.focused_window_id,
            Some(settings_win),
            "closing a parented dialog must restore focus directly to its parent window"
        );
        assert_eq!(space_window_ids(&state).last().copied(), Some(settings_win));
    }

    #[test]
    fn clicking_background_window_raises_and_activates_clicked_window_not_first_window() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);
        let (win_b, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);
        let (win_c, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);

        let place = |state: &mut RingoState, id: u64, x: i32, y: i32| {
            let rw = state.windows.iter().find(|w| w.id == id).unwrap().clone();
            let elem = state.space_window_for(&rw).unwrap();
            state.move_window_preserving_z_order(&elem, (x, y));
            if let Ok(mut m) = rw.meta.lock() {
                m.last_rect = RectI32::new(x, y, 400, 300);
            };
        };
        place(&mut state, win_a, 50, 50);
        place(&mut state, win_b, 200, 100);
        place(&mut state, win_c, 350, 150);

        let wl_surface_of = |state: &RingoState, id: u64| {
            state.windows.iter().find(|w| w.id == id).unwrap().wl_surface()
        };

        assert_eq!(space_window_ids(&state), vec![win_a, win_b, win_c]);
        assert_eq!(state.focused_window_id, Some(win_c));

        // Click visible part of win_b (outside win_c).
        state.pointer_location = (250.0, 150.0).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 10);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 20);

        assert_eq!(state.focused_window_id, Some(win_b));
        assert_eq!(space_window_ids(&state), vec![win_a, win_c, win_b]);
        assert!(is_window_pending_activated(&state, win_b));
        assert!(!is_window_pending_activated(&state, win_a));
        assert!(!is_window_pending_activated(&state, win_c));
        assert_eq!(
            state.seat.get_keyboard().unwrap().current_focus(),
            wl_surface_of(&state, win_b).map(KeyboardFocusTarget::Wayland)
        );
        assert_eq!(
            state.seat.get_pointer().unwrap().current_focus(),
            wl_surface_of(&state, win_b)
        );

        // Click overlap region where win_b is now in front of win_c.
        state.pointer_location = (360.0, 160.0).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 30);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 40);
        assert_eq!(state.focused_window_id, Some(win_b));
        assert_eq!(space_window_ids(&state), vec![win_a, win_c, win_b]);

        // Click visible part of win_c (outside win_b).
        state.pointer_location = (650.0, 200.0).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 50);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 60);
        assert_eq!(state.focused_window_id, Some(win_c));
        assert_eq!(space_window_ids(&state), vec![win_a, win_b, win_c]);
        assert!(is_window_pending_activated(&state, win_c));
        assert!(!is_window_pending_activated(&state, win_b));
    }

    #[test]
    fn clicking_window_still_works_when_first_window_is_minimized_or_on_other_workspace() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);
        let (win_b, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);
        let (win_c, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);

        let place = |state: &mut RingoState, id: u64, x: i32, y: i32| {
            let rw = state.windows.iter().find(|w| w.id == id).unwrap().clone();
            let elem = state.space_window_for(&rw).unwrap();
            state.move_window_preserving_z_order(&elem, (x, y));
            if let Ok(mut m) = rw.meta.lock() {
                m.last_rect = RectI32::new(x, y, 400, 300);
            };
        };
        place(&mut state, win_b, 100, 100);
        place(&mut state, win_c, 500, 100);

        // Minimize win_a, focus win_c, then click win_b.
        state.minimize_window(win_a);
        state.focus_window(win_c);
        state.pointer_location = (200.0, 200.0).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 10);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 20);
        assert_eq!(state.focused_window_id, Some(win_b));
        assert_eq!(space_window_ids(&state).last().copied(), Some(win_b));

        // Unminimize win_a and move it to workspace 1, focus win_b, then click win_c.
        let ws1 = state.workspaces.create_desktop_space();
        if let Some(rw) = state.windows.iter().find(|w| w.id == win_a) {
            let mut m = rw.meta.lock().unwrap();
            m.minimized = false;
            m.workspace = ws1;
        }
        state.focus_window(win_b);
        state.pointer_location = (600.0, 200.0).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 30);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 40);
        assert_eq!(state.focused_window_id, Some(win_c));
        assert_eq!(space_window_ids(&state).last().copied(), Some(win_c));
    }

    #[test]
    fn stacked_tileable_windows_and_next_focus_candidate_follow_true_z_order() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);
        let (win_b, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);
        let (win_c, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);

        state.focus_window(win_b);
        assert_eq!(space_window_ids(&state), vec![win_a, win_c, win_b]);

        let stacked_ids: Vec<u64> = state
            .stacked_tileable_windows(None, false, false)
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(stacked_ids, vec![win_b, win_c, win_a]);

        state.mru_windows.clear();
        assert_eq!(state.next_focus_candidate(win_b, None), Some(win_c));
    }

    #[test]
    fn interactive_move_and_resize_grabs_raise_and_activate_background_window() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);
        let (win_b, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);
        let (win_c, _) = client.create_mapped_toplevel(&mut display, &mut state, 400, 300);
        assert_eq!(state.focused_window_id, Some(win_c));

        state.start_window_move_grab(win_b, (250.0, 150.0).into());
        assert_eq!(state.focused_window_id, Some(win_b));
        assert_eq!(space_window_ids(&state).last().copied(), Some(win_b));
        assert!(is_window_pending_activated(&state, win_b));

        state.start_window_resize_grab(win_a, (100.0, 100.0).into(), false, true, false, true);
        assert_eq!(state.focused_window_id, Some(win_a));
        assert_eq!(space_window_ids(&state).last().copied(), Some(win_a));
        assert!(is_window_pending_activated(&state, win_a));
    }

    #[test]
    fn clicking_spotlight_keeps_spotlight_activated_above_background_windows() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client_bg = TestWaylandClient::connect(&mut display, &mut state);
        let mut client_spot = TestWaylandClient::connect(&mut display, &mut state);

        let (bg_win, _) = client_bg.create_mapped_toplevel(&mut display, &mut state, 1920, 1080);
        let bg_elem = state
            .space_window_for(&state.windows.iter().find(|w| w.id == bg_win).unwrap().clone())
            .unwrap();
        state.move_window_preserving_z_order(&bg_elem, (0, 0));

        // Spotlight maps with CSD margin (12, 12) and app_id org.nixos.Spotlight.
        let (spot_win, _, _) = client_spot.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            784,
            444,
            Some("org.nixos.Spotlight"),
            Some((12, 12, 760, 420)),
        );
        assert_eq!(state.focused_window_id, Some(spot_win));
        assert!(is_window_pending_activated(&state, spot_win));

        let spot_rw = state.windows.iter().find(|w| w.id == spot_win).unwrap().clone();
        let spot_elem = state.space_window_for(&spot_rw).unwrap();
        let spot_loc = state.space.element_location(&spot_elem).unwrap();

        // Click inside Spotlight (e.g. scope tab, search entry, or result row).
        // Previously `rw.as_x11() == win.x11_surface()` matched `None == None` on `bg_win`,
        // stealing focus to `bg_win` and causing Spotlight's `is-active` handler to dismiss it.
        state.pointer_location = ((spot_loc.x + 200) as f64, (spot_loc.y + 120) as f64).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 10);
        assert_eq!(
            state.focused_window_id,
            Some(spot_win),
            "pressing mouse button inside Spotlight must keep Spotlight focused"
        );
        assert!(
            is_window_pending_activated(&state, spot_win),
            "Spotlight must remain Activated on press so it does not self-dismiss before click release"
        );
        assert!(!is_window_pending_activated(&state, bg_win));
        assert_eq!(space_window_ids(&state).last().copied(), Some(spot_win));

        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 20);
        assert_eq!(state.focused_window_id, Some(spot_win));
        assert!(is_window_pending_activated(&state, spot_win));

        // Repositioning Spotlight on content resize must also keep it Activated and topmost.
        let spot_surf = spot_rw.wl_surface().unwrap();
        state.reposition_spotlight_if_needed(&spot_surf);
        assert_eq!(state.focused_window_id, Some(spot_win));
        assert!(is_window_pending_activated(&state, spot_win));
        assert_eq!(space_window_ids(&state).last().copied(), Some(spot_win));
    }

    #[test]
    fn clicking_spotlight_popup_keeps_spotlight_activated_and_preserves_popup() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client_bg = TestWaylandClient::connect(&mut display, &mut state);
        let mut client_spot = TestWaylandClient::connect(&mut display, &mut state);

        let (bg_win, _) = client_bg.create_mapped_toplevel(&mut display, &mut state, 1920, 1080);
        let bg_elem = state
            .space_window_for(&state.windows.iter().find(|w| w.id == bg_win).unwrap().clone())
            .unwrap();
        state.move_window_preserving_z_order(&bg_elem, (0, 0));

        let (spot_win, spot_xdg_surf, _) = client_spot.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            784,
            444,
            Some("org.nixos.Spotlight"),
            Some((12, 12, 760, 420)),
        );
        let spot_rw = state.windows.iter().find(|w| w.id == spot_win).unwrap().clone();
        let spot_elem = state.space_window_for(&spot_rw).unwrap();
        let spot_loc = state.space.element_location(&spot_elem).unwrap();

        // Open a Spotlight popover (AI backend selector or context menu).
        let popup_id = client_spot.create_mapped_popup(
            &mut display,
            &mut state,
            spot_xdg_surf,
            520,
            48,
            180,
            120,
        );
        let _ = client_spot.drain_events();

        // Click inside the popup: must NOT dismiss the popup or deactivate Spotlight.
        state.pointer_location = ((spot_loc.x + 560) as f64, (spot_loc.y + 80) as f64).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 30);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 40);
        display.flush_clients().expect("flush after popup click");

        let events_after_popup_click = client_spot.drain_events();
        assert!(
            !events_after_popup_click.contains(&(popup_id, 1)),
            "clicking inside Spotlight popup must not send xdg_popup.popup_done"
        );
        assert_eq!(state.focused_window_id, Some(spot_win));
        assert!(is_window_pending_activated(&state, spot_win));

        // Click outside the popup but still inside Spotlight: dismisses only the popup, keeping Spotlight active.
        state.pointer_location = ((spot_loc.x + 120) as f64, (spot_loc.y + 80) as f64).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 50);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 60);
        display.flush_clients().expect("flush after spotlight body click");

        let events_after_body_click = client_spot.drain_events();
        assert!(
            events_after_body_click.contains(&(popup_id, 1)),
            "clicking outside popup inside Spotlight should dismiss the popup"
        );
        assert_eq!(state.focused_window_id, Some(spot_win));
        assert!(is_window_pending_activated(&state, spot_win));
    }

    #[test]
    fn spotlight_activation_handoff_focuses_existing_background_window_after_dismiss() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client_bg = TestWaylandClient::connect(&mut display, &mut state);
        let mut client_active = TestWaylandClient::connect(&mut display, &mut state);
        let mut client_spot = TestWaylandClient::connect(&mut display, &mut state);

        let (bg_win, _) = client_bg.create_mapped_toplevel(&mut display, &mut state, 800, 600);
        let (active_win, _) =
            client_active.create_mapped_toplevel(&mut display, &mut state, 800, 600);
        let (spot_win, _, _) = client_spot.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            760,
            420,
            Some("org.nixos.Spotlight"),
            None,
        );
        assert_eq!(state.focused_window_id, Some(spot_win));

        let bg_surf = state
            .windows
            .iter()
            .find(|w| w.id == bg_win)
            .unwrap()
            .wl_surface()
            .unwrap();
        let spot_surf = state
            .windows
            .iter()
            .find(|w| w.id == spot_win)
            .unwrap()
            .wl_surface()
            .unwrap();

        // Spotlight requests an activation token with serial + surface before dismissing.
        let token_data = XdgActivationTokenData {
            client_id: Some(client_spot.client.id()),
            serial: Some((
                smithay::utils::SERIAL_COUNTER.next_serial(),
                client_spot.seat(&display.handle()),
            )),
            app_id: None,
            surface: Some(spot_surf),
            timestamp: std::time::Instant::now(),
            user_data: Default::default(),
        };
        let token = state
            .xdg_activation_state
            .create_external_token(token_data.clone())
            .0
            .clone();

        // Spotlight dismisses (unmaps toplevel); focus returns temporarily to `active_win`.
        state.remove_window_by_id(spot_win);
        assert_eq!(state.focused_window_id, Some(active_win));

        // Existing background app activates itself using Spotlight's handoff token.
        XdgActivationHandler::request_activation(&mut state, token, token_data, bg_surf);
        assert_eq!(
            state.focused_window_id,
            Some(bg_win),
            "existing background app launched from Spotlight must receive focus after Spotlight dismisses"
        );
        assert_eq!(space_window_ids(&state).last().copied(), Some(bg_win));
        assert!(is_window_pending_activated(&state, bg_win));
    }

    #[test]
    fn keyboard_focus_target_wayland_reports_surface_and_alive() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 320, 240);
        let surf_a = state
            .windows
            .iter()
            .find(|w| w.id == win_a)
            .unwrap()
            .wl_surface()
            .unwrap();
        let target = KeyboardFocusTarget::Wayland(surf_a.clone());
        assert!(target.alive());
        assert_eq!(target.wl_surface().as_deref(), Some(&surf_a));
        assert_eq!(target.wl_surface_owned().as_ref(), Some(&surf_a));
        assert_eq!(
            state.seat.get_keyboard().unwrap().current_focus(),
            Some(target)
        );
    }

    #[test]
    fn first_commit_size_mismatch_forces_tiled_reconfigure() {
        use std::io::Read;

        let (mut display, _el, mut state) = init_test_compositor();
        state.tiling.settings.tiling_window_mode = true;
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        // Open one window first so the second window is tiled to right_half (smaller than 1904x1064).
        let (_win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 948, 1064);

        // Second window ignores the initial tiled configure and commits an oversized 1904x1064 buffer.
        let (win_b, xdg_surf_b, tl_b) = client.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            1904,
            1064,
            Some("line.exe"),
            Some((0, 0, 1904, 1064)),
        );

        let expected = state
            .windows
            .iter()
            .find(|w| w.id == win_b)
            .and_then(|w| w.meta.lock().ok().map(|m| m.last_rect))
            .expect("win_b last_rect");
        assert!(
            expected.width < 1904,
            "expected right_half tile narrower than 1904, got {expected:?}"
        );

        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match client.sock.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("read post-commit configure: {e}"),
            }
        }

        let mut tl_conf: Option<(i32, i32)> = None;
        let mut surf_serial: Option<u32> = None;
        let mut off = 0usize;
        while off + 8 <= raw.len() {
            let obj = u32::from_ne_bytes(raw[off..off + 4].try_into().unwrap());
            let size_op = u32::from_ne_bytes(raw[off + 4..off + 8].try_into().unwrap());
            let size = (size_op >> 16) as usize;
            let op = (size_op & 0xffff) as u16;
            if size < 8 || off + size > raw.len() {
                break;
            }
            if obj == tl_b && op == 0 && size >= 20 {
                let w = i32::from_ne_bytes(raw[off + 8..off + 12].try_into().unwrap());
                let h = i32::from_ne_bytes(raw[off + 12..off + 16].try_into().unwrap());
                tl_conf = Some((w, h));
            } else if obj == xdg_surf_b && op == 0 && size >= 12 {
                surf_serial = Some(u32::from_ne_bytes(raw[off + 8..off + 12].try_into().unwrap()));
            }
            off += size;
        }

        assert_eq!(
            tl_conf,
            Some((expected.width, expected.height)),
            "ringo-comp must re-send xdg_toplevel.configure matching the tile after mismatched first commit"
        );
        assert!(
            surf_serial.is_some(),
            "ringo-comp must send a fresh xdg_surface.configure serial"
        );
    }

    fn init_dual_monitor_test_compositor() -> (
        smithay::reexports::wayland_server::Display<RingoState>,
        smithay::reexports::calloop::EventLoop<'static, RingoState>,
        RingoState,
    ) {
        use smithay::output::{Mode, PhysicalProperties, Subpixel};

        let (display, event_loop, mut state) = init_test_compositor();
        let output = Output::new(
            "DP-3".into(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "Ringo".into(),
                model: "Test-2".into(),
            },
        );
        let mode = Mode {
            size: (1920, 1080).into(),
            refresh: 60_000,
        };
        output.change_current_state(Some(mode), None, None, Some((1920, 0).into()));
        output.set_preferred(mode);
        state.add_output(output, (1920, 0).into(), false);
        (display, event_loop, state)
    }

    #[test]
    fn tiling_mode_drag_window_to_adjacent_monitor_maximizes_remaining_window() {
        use smithay::backend::input::ButtonState;

        // 1. Quick drag drop within the 150ms monitor-switch grace period onto an empty DP-3.
        let (mut display, _el, mut state) = init_dual_monitor_test_compositor();
        state.tiling.settings.tiling_window_mode = true;
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let dp2 = state.output_by_name("DP-2").unwrap();
        let dp3 = state.output_by_name("DP-3").unwrap();
        let wa_dp2 = state.output_workarea(&dp2);
        let wa_dp3 = state.output_workarea(&dp3);
        let ws_dp2 = state.workspace_for_output("DP-2");
        let ws_dp3 = state.workspace_for_output("DP-3");
        assert_ne!(ws_dp2, ws_dp3);

        state.pointer_location = (400.0, 300.0).into();
        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 900);
        let (win_b, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 900);

        let rect_a_before = state
            .windows
            .iter()
            .find(|w| w.id == win_a)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .tiled_rect
            .unwrap();
        let rect_b_before = state
            .windows
            .iter()
            .find(|w| w.id == win_b)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .tiled_rect
            .unwrap();
        assert!(rect_a_before.width < wa_dp2.width);
        assert!(rect_b_before.width < wa_dp2.width);

        // Start dragging win_b on DP-2, cross the untile deadzone, then move onto DP-3 and drop immediately.
        let start_ptr = (
            rect_b_before.x as f64 + 100.0,
            rect_b_before.y as f64 + 24.0,
        );
        state.pointer_location = start_ptr.into();
        state.start_window_move_grab(win_b, start_ptr.into());
        state.pointer_location = (start_ptr.0 + 40.0, start_ptr.1 + 40.0).into();
        crate::input::update_pointer_focus(&mut state, 10);
        state.pointer_location = (2400.0, 300.0).into();
        crate::input::update_pointer_focus(&mut state, 20);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 30);

        let meta_a = state
            .windows
            .iter()
            .find(|w| w.id == win_a)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .clone();
        let meta_b = state
            .windows
            .iter()
            .find(|w| w.id == win_b)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .clone();

        let expected_max_rect = |wa: RectI32, settings: &ringo_ipc::TilingSettings| {
            if settings.maximize_with_gap {
                crate::wm::rect_add_gaps(wa, wa, settings)
            } else {
                wa
            }
        };
        assert_eq!(meta_a.monitor, "DP-2");
        assert_eq!(meta_a.workspace, ws_dp2);
        assert_eq!(meta_a.tiled_rect, Some(wa_dp2));
        assert_eq!(meta_a.tiled, ringo_ipc::TiledState::Maximized);
        assert_eq!(meta_a.last_rect, expected_max_rect(wa_dp2, &state.tiling.settings));

        assert_eq!(meta_b.monitor, "DP-3");
        assert_eq!(meta_b.workspace, ws_dp3);
        assert_eq!(meta_b.tiled_rect, Some(wa_dp3));
        assert_eq!(meta_b.tiled, ringo_ipc::TiledState::Maximized);
        assert_eq!(meta_b.last_rect, expected_max_rect(wa_dp3, &state.tiling.settings));

        // 2. Drag win_b onto DP-3 when DP-3 already holds win_c (exercises swap_target_id guard across monitors).
        state.pointer_location = (2400.0, 300.0).into();
        let (win_c, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 900);
        // Move win_c back onto DP-2? No, win_b is on DP-3 so win_c splits DP-3 with win_b.
        // Instead move win_a to DP-3 onto win_c via drag with grace period disabled so preview/swap_target triggers.
        state.tiling.settings.monitor_switch_grace_period = false;
        let rect_a_cur = state
            .windows
            .iter()
            .find(|w| w.id == win_a)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .tiled_rect
            .unwrap();
        let rect_c_cur = state
            .windows
            .iter()
            .find(|w| w.id == win_c)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .tiled_rect
            .unwrap();
        assert!(rect_c_cur.x >= 1920);
        assert_eq!(rect_a_cur, wa_dp2);

        // Put win_d on DP-2 so DP-2 is split 50/50 again, then drag win_d onto win_c on DP-3.
        state.pointer_location = (400.0, 300.0).into();
        let (win_d, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 900);
        let rect_d_cur = state
            .windows
            .iter()
            .find(|w| w.id == win_d)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .tiled_rect
            .unwrap();
        assert!(rect_d_cur.width < wa_dp2.width);

        let d_start = (rect_d_cur.x as f64 + 100.0, rect_d_cur.y as f64 + 24.0);
        state.pointer_location = d_start.into();
        state.start_window_move_grab(win_d, d_start.into());
        state.pointer_location = (d_start.0 + 40.0, d_start.1 + 40.0).into();
        crate::input::update_pointer_focus(&mut state, 40);
        state.pointer_location = (
            rect_c_cur.x as f64 + rect_c_cur.width as f64 * 0.5,
            rect_c_cur.y as f64 + rect_c_cur.height as f64 * 0.5,
        )
            .into();
        crate::input::update_pointer_focus(&mut state, 50);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 60);

        let meta_a_after = state
            .windows
            .iter()
            .find(|w| w.id == win_a)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .clone();
        assert_eq!(meta_a_after.monitor, "DP-2");
        assert_eq!(meta_a_after.workspace, ws_dp2);
        assert_eq!(meta_a_after.tiled_rect, Some(wa_dp2));
        assert_eq!(meta_a_after.tiled, ringo_ipc::TiledState::Maximized);
        assert_eq!(
            meta_a_after.last_rect,
            expected_max_rect(wa_dp2, &state.tiling.settings)
        );

        let dp3_rects: Vec<RectI32> = [win_b, win_c, win_d]
            .into_iter()
            .map(|id| {
                let m = state
                    .windows
                    .iter()
                    .find(|w| w.id == id)
                    .unwrap()
                    .meta
                    .lock()
                    .unwrap()
                    .clone();
                assert_eq!(m.monitor, "DP-3");
                assert_eq!(m.workspace, ws_dp3);
                m.tiled_rect.expect("tiled_rect on DP-3")
            })
            .collect();
        assert!(crate::wm::is_valid_full_partition(wa_dp3, &dp3_rects));
    }

    #[test]
    fn tiling_mode_move_window_to_adjacent_monitor_and_workspace_maximizes_remaining() {
        let (mut display, _el, mut state) = init_dual_monitor_test_compositor();
        state.tiling.settings.tiling_window_mode = true;
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let dp2 = state.output_by_name("DP-2").unwrap();
        let dp3 = state.output_by_name("DP-3").unwrap();
        let wa_dp2 = state.output_workarea(&dp2);
        let wa_dp3 = state.output_workarea(&dp3);
        let ws_dp2 = state.workspace_for_output("DP-2");
        let ws_dp3 = state.workspace_for_output("DP-3");

        state.pointer_location = (400.0, 300.0).into();
        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 900);
        let (win_b, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 900);

        state.focus_window(win_b);
        state.move_focused_to_monitor_direction(crate::wm::Direction::East);

        let meta_a = state
            .windows
            .iter()
            .find(|w| w.id == win_a)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .clone();
        let meta_b = state
            .windows
            .iter()
            .find(|w| w.id == win_b)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .clone();
        assert_eq!(meta_a.monitor, "DP-2");
        assert_eq!(meta_a.tiled_rect, Some(wa_dp2));
        assert_eq!(meta_a.tiled, ringo_ipc::TiledState::Maximized);
        assert_eq!(meta_b.monitor, "DP-3");
        assert_eq!(meta_b.workspace, ws_dp3);
        assert_eq!(meta_b.tiled_rect, Some(wa_dp3));
        assert_eq!(meta_b.tiled, ringo_ipc::TiledState::Maximized);

        // Move win_b back onto DP-2 via MoveWindowToWorkspace, then move it out to ws_dp3 again.
        state.apply_ipc_command(ringo_ipc::CompositorCommand::MoveWindowToWorkspace {
            window_id: win_b,
            workspace: ws_dp2,
        });
        let rect_a_split = state
            .windows
            .iter()
            .find(|w| w.id == win_a)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .tiled_rect
            .unwrap();
        let rect_b_split = state
            .windows
            .iter()
            .find(|w| w.id == win_b)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .tiled_rect
            .unwrap();
        assert!(rect_a_split.width < wa_dp2.width);
        assert!(rect_b_split.width < wa_dp2.width);

        state.apply_ipc_command(ringo_ipc::CompositorCommand::MoveWindowToWorkspace {
            window_id: win_b,
            workspace: ws_dp3,
        });
        let meta_a_final = state
            .windows
            .iter()
            .find(|w| w.id == win_a)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .clone();
        let meta_b_final = state
            .windows
            .iter()
            .find(|w| w.id == win_b)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .clone();
        assert_eq!(meta_a_final.monitor, "DP-2");
        assert_eq!(meta_a_final.workspace, ws_dp2);
        assert_eq!(meta_a_final.tiled_rect, Some(wa_dp2));
        assert_eq!(meta_a_final.tiled, ringo_ipc::TiledState::Maximized);
        assert_eq!(meta_b_final.monitor, "DP-3");
        assert_eq!(meta_b_final.workspace, ws_dp3);
        assert_eq!(meta_b_final.tiled_rect, Some(wa_dp3));
        assert_eq!(meta_b_final.tiled, ringo_ipc::TiledState::Maximized);
    }

    #[test]
    fn relative_pointer_motion_delivered_unconstrained_and_while_locked() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let ptr_id = client.get_pointer(&mut display, &mut state);
        let rel_mgr_id =
            client.bind_global(&mut display, &mut state, "zwp_relative_pointer_manager_v1", 1);
        let pc_mgr_id =
            client.bind_global(&mut display, &mut state, "zwp_pointer_constraints_v1", 1);
        let rel_ptr_id = client.next_id;
        client.next_id += 1;
        let mut wire = Vec::new();
        TestWaylandClient::push_msg(&mut wire, rel_mgr_id, 1, &[rel_ptr_id, ptr_id]); // get_relative_pointer
        client.send_words(&mut display, &mut state, &wire);

        let (win_id, surf_id) =
            client.create_mapped_toplevel_with_surface(&mut display, &mut state, 800, 600);
        let rw = state.windows.iter().find(|w| w.id == win_id).unwrap().clone();
        let elem = state.space_window_for(&rw).unwrap();
        state.move_window_preserving_z_order(&elem, (100, 100));
        rw.meta.lock().unwrap().last_rect = RectI32::new(100, 100, 800, 600);
        state.pointer_location = (200.0, 200.0).into();
        let _ = client.drain_raw_events();

        // Unconstrained motion must emit zwp_relative_pointer_v1.relative_motion.
        crate::input::process_pointer_motion(
            &mut state,
            (12.5, -7.5).into(),
            (10.0, -5.0).into(),
            100,
            100_000,
        );
        display.flush_clients().expect("flush relative motion");
        let events = client.drain_raw_events();
        let rel = events
            .iter()
            .find(|(obj, op, payload)| *obj == rel_ptr_id && *op == 0 && payload.len() == 24)
            .expect("expected zwp_relative_pointer_v1.relative_motion unconstrained");
        let dx = TestWaylandClient::wl_fixed_to_f64(u32::from_ne_bytes(
            rel.2[8..12].try_into().unwrap(),
        ));
        let dy = TestWaylandClient::wl_fixed_to_f64(u32::from_ne_bytes(
            rel.2[12..16].try_into().unwrap(),
        ));
        assert!((dx - 12.5).abs() < 0.01, "expected dx=12.5, got {dx}");
        assert!((dy - (-7.5)).abs() < 0.01, "expected dy=-7.5, got {dy}");

        // Lock pointer on the focused surface.
        let lock_id = client.next_id;
        client.next_id += 1;
        let mut lock_wire = Vec::new();
        TestWaylandClient::push_msg(
            &mut lock_wire,
            pc_mgr_id,
            1,
            &[lock_id, surf_id, ptr_id, 0, 2],
        ); // lock_pointer(lifetime=persistent)
        client.send_words(&mut display, &mut state, &lock_wire);
        let lock_events = client.drain_raw_events();
        assert!(
            lock_events.iter().any(|(obj, op, _)| *obj == lock_id && *op == 0),
            "expected zwp_locked_pointer_v1.locked event"
        );

        let locked_pos = state.pointer_location;
        crate::input::process_pointer_motion(
            &mut state,
            (500.0, 500.0).into(),
            (500.0, 500.0).into(),
            200,
            200_000,
        );
        display.flush_clients().expect("flush locked relative motion");
        assert_eq!(
            state.pointer_location, locked_pos,
            "pointer_location must not move while locked"
        );
        let events = client.drain_raw_events();
        let rel = events
            .iter()
            .find(|(obj, op, payload)| *obj == rel_ptr_id && *op == 0 && payload.len() == 24)
            .expect("expected zwp_relative_pointer_v1.relative_motion while locked");
        let dx = TestWaylandClient::wl_fixed_to_f64(u32::from_ne_bytes(
            rel.2[8..12].try_into().unwrap(),
        ));
        let dy = TestWaylandClient::wl_fixed_to_f64(u32::from_ne_bytes(
            rel.2[12..16].try_into().unwrap(),
        ));
        assert!((dx - 500.0).abs() < 0.01, "expected dx=500.0, got {dx}");
        assert!((dy - 500.0).abs() < 0.01, "expected dy=500.0, got {dy}");
    }

    #[test]
    fn locked_pointer_cursor_position_hint_updates_pointer_location() {
        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let ptr_id = client.get_pointer(&mut display, &mut state);
        let pc_mgr_id =
            client.bind_global(&mut display, &mut state, "zwp_pointer_constraints_v1", 1);

        let (win_id, surf_id) =
            client.create_mapped_toplevel_with_surface(&mut display, &mut state, 800, 600);
        let rw = state.windows.iter().find(|w| w.id == win_id).unwrap().clone();
        let elem = state.space_window_for(&rw).unwrap();
        state.move_window_preserving_z_order(&elem, (100, 100));
        rw.meta.lock().unwrap().last_rect = RectI32::new(100, 100, 800, 600);
        let surf_loc = crate::input::surface_location_and_bounds(&state, &rw.wl_surface().unwrap())
            .expect("surface bounds")
            .0;

        state.pointer_location = (surf_loc.x + 200.0, surf_loc.y + 200.0).into();
        crate::input::update_pointer_focus(&mut state, 10);
        let _ = client.drain_raw_events();

        let lock_id = client.next_id;
        client.next_id += 1;
        let mut lock_wire = Vec::new();
        TestWaylandClient::push_msg(
            &mut lock_wire,
            pc_mgr_id,
            1,
            &[lock_id, surf_id, ptr_id, 0, 2],
        );
        client.send_words(&mut display, &mut state, &lock_wire);
        let lock_events = client.drain_raw_events();
        assert!(lock_events
            .iter()
            .any(|(obj, op, _)| *obj == lock_id && *op == 0));

        let mut hint_wire = Vec::new();
        TestWaylandClient::push_msg(
            &mut hint_wire,
            lock_id,
            1,
            &[
                TestWaylandClient::wl_fixed(120.0),
                TestWaylandClient::wl_fixed(80.0),
            ],
        ); // set_cursor_position_hint
        TestWaylandClient::push_msg(&mut hint_wire, surf_id, 6, &[]); // wl_surface.commit
        client.send_words(&mut display, &mut state, &hint_wire);

        assert!((state.pointer_location.x - (surf_loc.x + 120.0)).abs() < 0.01);
        assert!((state.pointer_location.y - (surf_loc.y + 80.0)).abs() < 0.01);
    }

    #[test]
    fn fullscreen_window_skips_hidden_top_layer_for_pointer_hit_and_focus() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        // Layer::Top = 2, anchor = top(1) | left(4) | right(8) = 13
        let _top_bar_surf =
            client.create_mapped_layer_surface(&mut display, &mut state, 2, 13, 1920, 32, "panel");
        let (win_id, _) = client.create_mapped_toplevel(&mut display, &mut state, 1920, 1080);
        let rw = state.windows.iter().find(|w| w.id == win_id).unwrap().clone();
        let win_surf = rw.wl_surface().unwrap();

        // First verify the Top layer bar IS hit when the window is not fullscreen.
        state.pointer_location = (100.0, 10.0).into();
        match crate::input::pointer_target_under(&state, state.pointer_location) {
            Some(crate::input::PointerTarget::Surface { window_id: None, .. }) => {}
            _ => panic!("expected Layer::Top bar to intercept pointer when not fullscreen"),
        }

        // Toggle fullscreen and verify the hidden Layer::Top bar is skipped.
        state.toggle_fullscreen_space(win_id);
        state.pointer_location = (100.0, 10.0).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 10);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 20);

        match crate::input::pointer_target_under(&state, state.pointer_location) {
            Some(crate::input::PointerTarget::Surface {
                window_id: Some(hit_id),
                surface,
                ..
            }) => {
                assert_eq!(hit_id, win_id);
                assert_eq!(surface, win_surf);
            }
            _ => panic!("expected fullscreen window to receive hit at top edge"),
        }
        assert_eq!(
            state.seat.get_pointer().unwrap().current_focus(),
            Some(win_surf.clone())
        );
        assert_eq!(
            state.seat.get_keyboard().unwrap().current_focus(),
            Some(KeyboardFocusTarget::Wayland(win_surf))
        );
    }

    #[test]
    fn shortcuts_inhibited_blocks_compositor_super_click_and_forwards_keys() {
        use smithay::backend::input::{ButtonState, KeyState, Keycode};

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let _kbd_id = client.get_keyboard(&mut display, &mut state);
        let inhibit_mgr_id = client.bind_global(
            &mut display,
            &mut state,
            "zwp_keyboard_shortcuts_inhibit_manager_v1",
            1,
        );
        let (win_id, surf_id) =
            client.create_mapped_toplevel_with_surface(&mut display, &mut state, 800, 600);
        let rw = state.windows.iter().find(|w| w.id == win_id).unwrap().clone();
        let elem = state.space_window_for(&rw).unwrap();
        state.move_window_preserving_z_order(&elem, (100, 100));
        rw.meta.lock().unwrap().last_rect = RectI32::new(100, 100, 800, 600);
        let _ = client.drain_raw_events();

        let inhibitor_id = client.next_id;
        client.next_id += 1;
        let mut wire = Vec::new();
        TestWaylandClient::push_msg(
            &mut wire,
            inhibit_mgr_id,
            1,
            &[inhibitor_id, surf_id, client.seat_id],
        ); // inhibit_shortcuts
        client.send_words(&mut display, &mut state, &wire);
        let events = client.drain_raw_events();
        assert!(
            events
                .iter()
                .any(|(obj, op, _)| *obj == inhibitor_id && *op == 0),
            "expected zwp_keyboard_shortcuts_inhibitor_v1.active event"
        );

        // Press Super_L (evdev 125 -> xkb keycode 133).
        crate::input::process_keyboard_key(&mut state, Keycode::new(133), KeyState::Pressed, 10);
        assert!(state.seat.get_keyboard().unwrap().modifier_state().logo);

        // Super + LMB must NOT initiate compositor window move grab.
        state.pointer_location = (250.0, 250.0).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 20);
        assert!(
            state.interactive_grab.is_none(),
            "Super+LMB must not start compositor move grab while shortcuts are inhibited"
        );
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 30);

        // Release Super_L must NOT trigger Overview.
        crate::input::process_keyboard_key(&mut state, Keycode::new(133), KeyState::Released, 40);
        assert!(
            !state.overlays.overview_active,
            "Super tap must not open Overview while shortcuts are inhibited"
        );
    }

    fn move_pointer_to(state: &mut RingoState, target: (f64, f64), time: u32) {
        let delta = smithay::utils::Point::from((
            target.0 - state.pointer_location.x,
            target.1 - state.pointer_location.y,
        ));
        crate::input::process_pointer_motion(state, delta, delta, time, time as u64 * 1000);
    }

    #[test]
    fn super_single_tap_and_toggle_open_all_workspaces_and_second_tap_closes_immediately() {
        use std::time::{Duration, Instant};

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let (_win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 700);

        let t0 = Instant::now();
        state.handle_super_tap_at(t0);
        assert!(state.overlays.overview_active);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::AllWorkspaces);

        // Even a rapid second tap (< 160ms) closes 全体ビュー directly (no double-tap mode).
        state.handle_super_tap_at(t0 + Duration::from_millis(120));
        assert!(!state.overlays.overview_active);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::Closed);

        // ToggleOverview toggles Closed <-> AllWorkspaces.
        state.apply_ipc_command(ringo_ipc::CompositorCommand::ToggleOverview);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::AllWorkspaces);
        state.apply_ipc_command(ringo_ipc::CompositorCommand::ToggleOverview);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::Closed);

        // Legacy wire payload "standard" maps seamlessly to AllWorkspaces.
        let legacy_cmd: ringo_ipc::CompositorCommand =
            serde_json::from_str(r#"{"type":"set_overview_mode","payload":"standard"}"#).unwrap();
        state.apply_ipc_command(legacy_cmd);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::AllWorkspaces);
    }

    #[test]
    fn all_workspaces_click_window_without_drag_focuses_and_exits_without_slide() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let dp2 = state.output_by_name("DP-2").unwrap();
        let geo = state.space.output_geometry(&dp2).unwrap();
        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 700);
        let (win_b, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 700);
        state.apply_ipc_command(ringo_ipc::CompositorCommand::MoveWindowToWorkspace {
            window_id: win_a,
            workspace: 1,
        });
        assert_eq!(state.focused_window_id, Some(win_b));
        assert_eq!(state.workspaces.active(), 0);

        state.apply_ipc_command(ringo_ipc::CompositorCommand::ToggleOverview);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::AllWorkspaces);

        let win_ws: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps = state.workspaces.snapshots(&win_ws);
        let grid = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps,
        );
        let rw_a = state.windows.iter().find(|w| w.id == win_a).unwrap();
        let ws_a = rw_a.workspace();
        let rect_a = rw_a.meta.lock().unwrap().last_rect;
        let cell_a = grid.cell_for_workspace(ws_a).unwrap();
        let (ax, ay, aw, ah, _) = crate::render::overlay::compute_window_rect_in_cell(
            cell_a,
            rect_a,
            ringo_ipc::RectI32::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h),
        );
        let start = (
            geo.loc.x as f64 + (ax + aw * 0.5) as f64,
            geo.loc.y as f64 + (ay + ah * 0.5) as f64,
        );
        state.pointer_location = start.into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 10);
        assert!(state.overlays.overview_active, "press alone must wait for click/drag");
        assert!(state.overlays.overview_drag.as_ref().is_some_and(|d| !d.dragging));

        // Tiny jitter (< 8px) still counts as click.
        move_pointer_to(&mut state, (start.0 + 3.0, start.1 + 2.0), 15);
        assert!(state.overlays.overview_drag.as_ref().is_some_and(|d| !d.dragging));

        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 20);
        assert!(!state.overlays.overview_active);
        assert!(state.overlays.overview_drag.is_none());
        assert_eq!(state.focused_window_id, Some(win_a));
        assert_eq!(state.workspaces.active(), 1);
        assert!(
            state
                .animations
                .workspace_progress_2d(std::time::Instant::now())
                .is_none(),
            "Clicking a window in 全体ビュー must zoom directly without workspace slide"
        );
    }

    #[test]
    fn all_workspaces_drag_window_to_card_add_in_row_and_add_row_keeps_overview_open() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let dp2 = state.output_by_name("DP-2").unwrap();
        let geo = state.space.output_geometry(&dp2).unwrap();
        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 700);
        let (win_b, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 700);
        state.focus_window(win_a);
        assert!(state.workspaces.len() >= 2);

        state.apply_ipc_command(ringo_ipc::CompositorCommand::ToggleOverview);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::AllWorkspaces);

        // 1. Drag win_a onto Card 1 (empty trailing space in Row 0).
        let win_ws0: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps0 = state.workspaces.snapshots(&win_ws0);
        let grid0 = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps0,
        );
        let rect_a0 = state.windows.iter().find(|w| w.id == win_a).unwrap().meta.lock().unwrap().last_rect;
        let cell0 = grid0.cell_for_workspace(0).unwrap();
        let (ax0, ay0, aw0, ah0, _) = crate::render::overlay::compute_window_rect_in_cell(
            cell0,
            rect_a0,
            ringo_ipc::RectI32::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h),
        );
        let cell1 = grid0.cell_for_workspace(1).unwrap();
        state.pointer_location = (
            geo.loc.x as f64 + (ax0 + aw0 * 0.5) as f64,
            geo.loc.y as f64 + (ay0 + ah0 * 0.5) as f64,
        )
            .into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 10);
        move_pointer_to(
            &mut state,
            (
                geo.loc.x as f64 + (cell1.x + cell1.w * 0.5) as f64,
                geo.loc.y as f64 + (cell1.y + cell1.h * 0.5) as f64,
            ),
            20,
        );
        assert!(state.overlays.overview_drag.as_ref().is_some_and(|d| {
            d.dragging
                && d.hovered_target
                    == Some(crate::render::overlay::OverviewDropTarget::Workspace {
                        output_name: "DP-2".into(),
                        workspace: 1,
                    })
        }));
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 30);
        assert!(state.overlays.overview_active);
        assert!(state.overlays.overview_drag.is_none());
        assert_eq!(state.windows.iter().find(|w| w.id == win_a).unwrap().workspace(), 1);
        assert_eq!(state.windows.iter().find(|w| w.id == win_b).unwrap().workspace(), 0);
        assert_eq!(state.focused_window_id, Some(win_b));
        assert!(matches!(
            state.cursor_status,
            smithay::input::pointer::CursorImageStatus::Named(
                smithay::input::pointer::CursorIcon::Default
            )
        ));

        // 2. Drag win_a onto Row 1's right "+" button -> creates new space in Row 1 and moves win_a there.
        let win_ws1: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps1 = state.workspaces.snapshots(&win_ws1);
        let grid1 = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps1,
        );
        let rw_a1 = state.windows.iter().find(|w| w.id == win_a).unwrap();
        let ws_a1 = rw_a1.workspace();
        let rect_a1 = rw_a1.meta.lock().unwrap().last_rect;
        let cell_a1 = grid1.cell_for_workspace(ws_a1).unwrap();
        let (ax1, ay1, aw1, ah1, _) = crate::render::overlay::compute_window_rect_in_cell(
            cell_a1,
            rect_a1,
            ringo_ipc::RectI32::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h),
        );
        let (_, r1_add_x, r1_add_y, r1_add_w, r1_add_h) = grid1.row_add_buttons[1];
        state.pointer_location = (
            geo.loc.x as f64 + (ax1 + aw1 * 0.5) as f64,
            geo.loc.y as f64 + (ay1 + ah1 * 0.5) as f64,
        )
            .into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 40);
        move_pointer_to(
            &mut state,
            (
                geo.loc.x as f64 + (r1_add_x + r1_add_w * 0.5) as f64,
                geo.loc.y as f64 + (r1_add_y + r1_add_h * 0.5) as f64,
            ),
            50,
        );
        assert!(state.overlays.overview_drag.as_ref().is_some_and(|d| {
            d.dragging
                && d.hovered_target
                    == Some(crate::render::overlay::OverviewDropTarget::NewWorkspaceInRow {
                        output_name: "DP-2".into(),
                        row: 1,
                    })
        }));
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 60);
        assert!(state.overlays.overview_active);
        let ws_a2 = state.windows.iter().find(|w| w.id == win_a).unwrap().workspace();
        assert_eq!(state.workspaces.coords_of(ws_a2).map(|(r, _)| r), Some(1));

        // 3. Drag win_b (Row 0, active_row) onto bottom "+ 下に新しい段を追加" -> keeps Row 1 occupied and creates Row 2.
        let win_ws2: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps2 = state.workspaces.snapshots(&win_ws2);
        let grid2 = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps2,
        );
        let rw_b2 = state.windows.iter().find(|w| w.id == win_b).unwrap();
        let ws_b2 = rw_b2.workspace();
        let rect_b2 = rw_b2.meta.lock().unwrap().last_rect;
        let cell_b2 = grid2.cell_for_workspace(ws_b2).unwrap();
        let (bx2, by2, bw2, bh2, _) = crate::render::overlay::compute_window_rect_in_cell(
            cell_b2,
            rect_b2,
            ringo_ipc::RectI32::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h),
        );
        let (arx, ary, arw, arh) = grid2.add_row_button;
        state.pointer_location = (
            geo.loc.x as f64 + (bx2 + bw2 * 0.5) as f64,
            geo.loc.y as f64 + (by2 + bh2 * 0.5) as f64,
        )
            .into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 70);
        move_pointer_to(
            &mut state,
            (
                geo.loc.x as f64 + (arx + arw * 0.5) as f64,
                geo.loc.y as f64 + (ary + arh * 0.5) as f64,
            ),
            80,
        );
        assert!(state.overlays.overview_drag.as_ref().is_some_and(|d| {
            d.dragging
                && d.hovered_target
                    == Some(crate::render::overlay::OverviewDropTarget::NewWorkspaceRow {
                        output_name: "DP-2".into(),
                    })
        }));
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 90);
        assert!(state.overlays.overview_active);
        assert_eq!(state.workspaces.row_count(), 3);
        let ws_a3 = state.windows.iter().find(|w| w.id == win_a).unwrap().workspace();
        let ws_b3 = state.windows.iter().find(|w| w.id == win_b).unwrap().workspace();
        assert_eq!(state.workspaces.coords_of(ws_a3).map(|(r, _)| r), Some(1));
        assert_eq!(state.workspaces.coords_of(ws_b3).map(|(r, _)| r), Some(2));
    }

    #[test]
    fn all_workspaces_drag_cancel_on_empty_space_and_escape_keeps_window_in_place() {
        use smithay::backend::input::{ButtonState, KeyState};
        use smithay::input::keyboard::Keycode;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let dp2 = state.output_by_name("DP-2").unwrap();
        let geo = state.space.output_geometry(&dp2).unwrap();
        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 700);

        state.apply_ipc_command(ringo_ipc::CompositorCommand::ToggleOverview);
        let win_ws: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps = state.workspaces.snapshots(&win_ws);
        let grid = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps,
        );
        let rect_a = state.windows.iter().find(|w| w.id == win_a).unwrap().meta.lock().unwrap().last_rect;
        let cell0 = grid.cell_for_workspace(0).unwrap();
        let (ax, ay, aw, ah, _) = crate::render::overlay::compute_window_rect_in_cell(
            cell0,
            rect_a,
            ringo_ipc::RectI32::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h),
        );
        let start = (
            geo.loc.x as f64 + (ax + aw * 0.5) as f64,
            geo.loc.y as f64 + (ay + ah * 0.5) as f64,
        );

        // Dragging onto empty margin outside any cell and releasing keeps window on workspace 0.
        state.pointer_location = start.into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 10);
        move_pointer_to(
            &mut state,
            (geo.loc.x as f64 + 68.0, geo.loc.y as f64 + geo.size.h as f64 - 16.0),
            20,
        );
        assert!(state.overlays.overview_drag.as_ref().is_some_and(|d| d.dragging));
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 30);
        assert!(state.overlays.overview_active);
        assert_eq!(state.windows.iter().find(|w| w.id == win_a).unwrap().workspace(), 0);

        // Pressing Escape while actively dragging cancels only the drag, keeping 全体ビュー open.
        let cell1 = grid.cell_for_workspace(1).unwrap();
        state.pointer_location = start.into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 40);
        move_pointer_to(
            &mut state,
            (
                geo.loc.x as f64 + (cell1.x + cell1.w * 0.5) as f64,
                geo.loc.y as f64 + (cell1.y + cell1.h * 0.5) as f64,
            ),
            50,
        );
        assert!(state.overlays.overview_drag.as_ref().is_some_and(|d| d.dragging));

        // Escape (evdev 1 -> xkb keycode 9).
        crate::input::process_keyboard_key(&mut state, Keycode::new(9), KeyState::Pressed, 60);
        assert!(state.overlays.overview_active, "first Escape should cancel drag only");
        assert!(state.overlays.overview_drag.is_none());
        assert_eq!(state.windows.iter().find(|w| w.id == win_a).unwrap().workspace(), 0);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 70);

        // Second Escape exits 全体ビュー.
        crate::input::process_keyboard_key(&mut state, Keycode::new(9), KeyState::Pressed, 80);
        assert!(!state.overlays.overview_active);
    }

    #[test]
    fn all_workspaces_drag_window_across_dual_monitors_moves_to_target_monitor_workspace() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_dual_monitor_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let dp2 = state.output_by_name("DP-2").unwrap();
        let geo2 = state.space.output_geometry(&dp2).unwrap();
        let ws_dp2 = state.workspace_for_output("DP-2");
        let ws_dp3 = state.workspace_for_output("DP-3");
        assert_ne!(ws_dp2, ws_dp3);

        state.pointer_location = (400.0, 300.0).into();
        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 700);
        assert_eq!(state.windows.iter().find(|w| w.id == win_a).unwrap().workspace(), ws_dp2);

        state.apply_ipc_command(ringo_ipc::CompositorCommand::ToggleOverview);
        let win_ws: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps = state.workspaces.snapshots(&win_ws);
        let grid = crate::render::overlay::compute_all_workspaces_grid(
            geo2.size.w as f32,
            geo2.size.h as f32,
            &snaps,
        );
        let rect_a = state.windows.iter().find(|w| w.id == win_a).unwrap().meta.lock().unwrap().last_rect;
        let cell_src = grid.cell_for_workspace(ws_dp2).unwrap();
        let (ax, ay, aw, ah, _) = crate::render::overlay::compute_window_rect_in_cell(
            cell_src,
            rect_a,
            ringo_ipc::RectI32::new(geo2.loc.x, geo2.loc.y, geo2.size.w, geo2.size.h),
        );
        let cell_dst = grid.cell_for_workspace(ws_dp3).unwrap();

        state.pointer_location = (
            geo2.loc.x as f64 + (ax + aw * 0.5) as f64,
            geo2.loc.y as f64 + (ay + ah * 0.5) as f64,
        )
            .into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 10);
        move_pointer_to(
            &mut state,
            (
                geo2.loc.x as f64 + (cell_dst.x + cell_dst.w * 0.5) as f64,
                geo2.loc.y as f64 + (cell_dst.y + cell_dst.h * 0.5) as f64,
            ),
            20,
        );
        assert!(state.overlays.overview_drag.as_ref().is_some_and(|d| {
            d.dragging
                && d.hovered_target
                    == Some(crate::render::overlay::OverviewDropTarget::Workspace {
                        output_name: "DP-2".into(),
                        workspace: ws_dp3,
                    })
        }));

        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 30);
        assert!(state.overlays.overview_active);
        let rw = state.windows.iter().find(|w| w.id == win_a).unwrap();
        assert_eq!(rw.workspace(), ws_dp3);
        let mon = rw.meta.lock().unwrap().monitor.clone();
        assert_eq!(mon, "DP-3");
    }

    #[test]
    fn all_workspaces_click_add_in_row_add_row_and_select_card_buttons() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let dp2 = state.output_by_name("DP-2").unwrap();
        let geo = state.space.output_geometry(&dp2).unwrap();
        let (_win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 700);
        assert_eq!(state.workspaces.row_count(), 2);
        let initial_r0_len = state.workspaces.row_len(0);

        state.apply_ipc_command(ringo_ipc::CompositorCommand::ToggleOverview);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::AllWorkspaces);

        // 1. Click bottom "+ 下に新しい段を追加" -> adds Row 2 (3rd row) and switches to it.
        let win_ws0: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps0 = state.workspaces.snapshots(&win_ws0);
        let grid0 = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps0,
        );
        let (arx, ary, arw, arh) = grid0.add_row_button;
        state.pointer_location = (
            geo.loc.x as f64 + (arx + arw * 0.5) as f64,
            geo.loc.y as f64 + (ary + arh * 0.5) as f64,
        )
            .into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 10);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 12);

        assert_eq!(state.workspaces.row_count(), 3);
        assert_eq!(state.workspaces.active_row(), 2);
        assert_eq!(state.workspaces.row_len(2), 1);

        // 2. Click Row 2's right "+" button -> adds horizontal space inside Row 2 only.
        let win_ws1: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps1 = state.workspaces.snapshots(&win_ws1);
        let grid1 = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps1,
        );
        let (_, r2_add_x, r2_add_y, r2_add_w, r2_add_h) = grid1.row_add_buttons[2];
        state.pointer_location = (
            geo.loc.x as f64 + (r2_add_x + r2_add_w * 0.5) as f64,
            geo.loc.y as f64 + (r2_add_y + r2_add_h * 0.5) as f64,
        )
            .into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 20);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 22);

        assert_eq!(state.workspaces.active_row(), 2);
        assert_eq!(state.workspaces.active_col(), 1);
        assert_eq!(state.workspaces.row_len(2), 2);
        assert_eq!(state.workspaces.row_len(0), initial_r0_len);

        // 3. Clicking Row 0 Col 1 empty card switches to it and closes 全体ビュー without slide.
        let win_ws2: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps2 = state.workspaces.snapshots(&win_ws2);
        let grid2 = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps2,
        );
        let target_ws = state.workspaces.flat_index(0, 1).unwrap();
        let target_cell = grid2.cell_for_workspace(target_ws).unwrap();
        state.pointer_location = (
            geo.loc.x as f64 + (target_cell.x + target_cell.w * 0.5) as f64,
            geo.loc.y as f64 + (target_cell.y + target_cell.h * 0.5) as f64,
        )
            .into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 30);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 32);

        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::Closed);
        assert_eq!(state.workspaces.active_row(), 0);
        assert_eq!(state.workspaces.active_col(), 1);
        assert!(
            state
                .animations
                .workspace_progress_2d(std::time::Instant::now())
                .is_none()
        );
    }

    #[test]
    fn left_edge_mouse_wheel_switches_vertical_workspaces() {
        use smithay::backend::input::AxisSource;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let (_win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 700);
        assert_eq!(state.workspaces.row_count(), 2);
        assert_eq!(state.workspaces.active_row(), 0);

        // Scroll down (+120) inside the 32px left bar zone below menu bar -> Row 0 -> Row 1 with vertical transition.
        state.pointer_location = (20.0, 400.0).into();
        crate::input::process_pointer_axis_values(
            &mut state,
            AxisSource::Wheel,
            10,
            None,
            None,
            None,
            Some(120.0),
        );
        assert_eq!(state.workspaces.active_row(), 1);
        let tr = state
            .animations
            .workspace_progress_2d(std::time::Instant::now())
            .unwrap();
        assert_eq!(
            tr.2,
            crate::render::animations::WorkspaceSlideAxis::Vertical { dir_y: 1 }
        );

        // Scroll up (-120) at left edge -> Row 1 -> Row 0.
        crate::input::process_pointer_axis_values(
            &mut state,
            AxisSource::Wheel,
            20,
            None,
            None,
            None,
            Some(-120.0),
        );
        assert_eq!(state.workspaces.active_row(), 0);

        // Scrolling right of the 28px left bar or inside top 28px menu bar must not switch rows.
        state.pointer_location = (28.0, 400.0).into();
        crate::input::process_pointer_axis_values(
            &mut state,
            AxisSource::Wheel,
            30,
            None,
            None,
            None,
            Some(120.0),
        );
        assert_eq!(state.workspaces.active_row(), 0);

        state.pointer_location = (2.0, 12.0).into();
        crate::input::process_pointer_axis_values(
            &mut state,
            AxisSource::Wheel,
            40,
            None,
            None,
            None,
            Some(120.0),
        );
        assert_eq!(state.workspaces.active_row(), 0);
    }

    #[test]
    fn panel_and_left_bar_layer_surfaces_join_flush_without_gap_or_overlap() {
        for left_first in [false, true] {
            let (mut display, _el, mut state) = init_test_compositor();
            let mut client = TestWaylandClient::connect(&mut display, &mut state);
            let dp2 = state.output_by_name("DP-2").unwrap();

            // Layer::Top = 2; Top|Left|Right = 1|4|8 = 13; Top|Bottom|Left = 1|2|4 = 7.
            if left_first {
                let (left_surf, left_ls_id, left_vp_id, _) = client
                    .create_mapped_layer_surface_with_exclusive_zone(
                        &mut display,
                        &mut state,
                        2,
                        7,
                        28,
                        0,
                        28,
                        "ringo-glass-left-bar",
                    );
                let (_, _, _, panel_events) = client
                    .create_mapped_layer_surface_with_exclusive_zone(
                        &mut display,
                        &mut state,
                        2,
                        13,
                        0,
                        28,
                        28,
                        "ringo-glass-panel",
                    );
                let resized = client.ack_layer_surface_reconfigure(
                    &mut display,
                    &mut state,
                    left_surf,
                    left_ls_id,
                    left_vp_id,
                    &panel_events,
                );
                assert_eq!(resized, (28, 1052));
            } else {
                client.create_mapped_layer_surface_with_exclusive_zone(
                    &mut display,
                    &mut state,
                    2,
                    13,
                    0,
                    28,
                    28,
                    "ringo-glass-panel",
                );
                client.create_mapped_layer_surface_with_exclusive_zone(
                    &mut display,
                    &mut state,
                    2,
                    7,
                    28,
                    0,
                    28,
                    "ringo-glass-left-bar",
                );
            }

            let surf_corner = client.create_mapped_layer_surface_with_exclusive_zone_and_margin(
                &mut display,
                &mut state,
                2,
                5, // Top | Left = 1 | 4
                21,
                21,
                -1,
                (27, 0, 0, 27),
                "ringo-glass-corner",
            );
            let _ = surf_corner;

            let map = layer_map_for_output(&dp2);
            let panel_ls = map
                .layers_on(Layer::Top)
                .find(|ls| ls.namespace() == "ringo-glass-panel")
                .expect("panel layer surface");
            let left_ls = map
                .layers_on(Layer::Top)
                .find(|ls| ls.namespace() == "ringo-glass-left-bar")
                .expect("left bar layer surface");
            let corner_ls = map
                .layers_on(Layer::Top)
                .find(|ls| ls.namespace() == "ringo-glass-corner")
                .expect("corner fillet layer surface");
            let panel_geo = map.layer_geometry(panel_ls).expect("panel geo");
            let left_geo = map.layer_geometry(left_ls).expect("left geo");
            let corner_geo = map.layer_geometry(corner_ls).expect("corner geo");
            drop(map);

            assert_eq!(
                panel_geo,
                smithay::utils::Rectangle::new((0, 0).into(), (1920, 28).into()),
                "left_first={left_first}: top panel must span full width at y=0"
            );
            assert_eq!(
                left_geo,
                smithay::utils::Rectangle::new((0, 28).into(), (28, 1052).into()),
                "left_first={left_first}: left bar must sit flush below top panel"
            );
            assert_eq!(
                corner_geo,
                smithay::utils::Rectangle::new((27, 27).into(), (21, 21).into()),
                "left_first={left_first}: corner fillet must sit at (27, 27, 21, 21)"
            );
            assert_eq!(panel_geo.loc.y + panel_geo.size.h, left_geo.loc.y);
            assert_eq!(
                state.output_workarea(&dp2),
                ringo_ipc::RectI32::new(28, 28, 1892, 1052),
                "left_first={left_first}: workarea must exclude exact 28px top and left bars"
            );
        }
    }

    #[test]
    fn left_bar_stays_full_height_and_disjoint_from_dock_in_any_map_order() {
        // Case A: Dock and Control Center (Layer::Overlay = 3) map BEFORE left bar, panel, and corner (Layer::Top = 2).
        {
            let (mut display, _el, mut state) = init_test_compositor();
            let mut client = TestWaylandClient::connect(&mut display, &mut state);
            let dp2 = state.output_by_name("DP-2").unwrap();

            // Dock: Layer::Overlay = 3, anchor = Bottom = 2, 1892x140, ez = 77.
            let (_dock_surf, _dock_ls_id, _dock_vp_id, _) = client
                .create_mapped_layer_surface_with_exclusive_zone(
                    &mut display,
                    &mut state,
                    3,
                    2,
                    1892,
                    140,
                    77,
                    "ringo-glass-dock",
                );
            // Control Center: Layer::Overlay = 3, anchor = Top | Right = 9, 360x420, ez = -1.
            client.create_mapped_layer_surface_with_exclusive_zone(
                &mut display,
                &mut state,
                3,
                9,
                360,
                420,
                -1,
                "ringo-glass-control-center",
            );

            // Now left bar maps: Layer::Top = 2, anchor = Top|Bottom|Left = 7, 28x0, ez = 28.
            let (left_surf, left_ls_id, left_vp_id, _) = client
                .create_mapped_layer_surface_with_exclusive_zone(
                    &mut display,
                    &mut state,
                    2,
                    7,
                    28,
                    0,
                    28,
                    "ringo-glass-left-bar",
                );
            // Panel maps: Layer::Top = 2, anchor = Top|Left|Right = 13, 0x28, ez = 28.
            let (_, _, _, panel_events) = client
                .create_mapped_layer_surface_with_exclusive_zone(
                    &mut display,
                    &mut state,
                    2,
                    13,
                    0,
                    28,
                    28,
                    "ringo-glass-panel",
                );
            let resized = client.ack_layer_surface_reconfigure(
                &mut display,
                &mut state,
                left_surf,
                left_ls_id,
                left_vp_id,
                &panel_events,
            );
            assert_eq!(resized, (28, 1052));

            // Corner fillet maps: Layer::Top = 2, anchor = Top|Left = 5, 21x21, ez = -1, margin (27, 0, 0, 27).
            client.create_mapped_layer_surface_with_exclusive_zone_and_margin(
                &mut display,
                &mut state,
                2,
                5,
                21,
                21,
                -1,
                (27, 0, 0, 27),
                "ringo-glass-corner",
            );

            let map = layer_map_for_output(&dp2);
            let panel_ls = map
                .layers_on(Layer::Top)
                .find(|ls| ls.namespace() == "ringo-glass-panel")
                .expect("panel layer surface");
            let left_ls = map
                .layers_on(Layer::Top)
                .find(|ls| ls.namespace() == "ringo-glass-left-bar")
                .expect("left bar layer surface");
            let corner_ls = map
                .layers_on(Layer::Top)
                .find(|ls| ls.namespace() == "ringo-glass-corner")
                .expect("corner fillet layer surface");
            let dock_ls = map
                .layers_on(Layer::Overlay)
                .find(|ls| ls.namespace() == "ringo-glass-dock")
                .expect("dock layer surface");
            let panel_geo = map.layer_geometry(panel_ls).expect("panel geo");
            let left_geo = map.layer_geometry(left_ls).expect("left geo");
            let corner_geo = map.layer_geometry(corner_ls).expect("corner geo");
            let dock_geo = map.layer_geometry(dock_ls).expect("dock geo");
            let overlay_order: Vec<String> = map
                .layers_on(Layer::Overlay)
                .map(|ls| ls.namespace().to_string())
                .collect();
            drop(map);

            assert_eq!(
                panel_geo,
                smithay::utils::Rectangle::new((0, 0).into(), (1920, 28).into())
            );
            assert_eq!(
                left_geo,
                smithay::utils::Rectangle::new((0, 28).into(), (28, 1052).into())
            );
            assert_eq!(
                corner_geo,
                smithay::utils::Rectangle::new((27, 27).into(), (21, 21).into())
            );
            assert_eq!(
                dock_geo,
                smithay::utils::Rectangle::new((28, 940).into(), (1892, 140).into())
            );
            assert!(dock_geo.loc.x >= 28 && dock_geo.loc.x + dock_geo.size.w <= 1920);
            assert_eq!(
                state.output_workarea(&dp2),
                ringo_ipc::RectI32::new(28, 28, 1892, 975)
            );
            assert_eq!(
                overlay_order,
                vec![
                    "ringo-glass-dock".to_string(),
                    "ringo-glass-control-center".to_string()
                ]
            );
        }

        // Case B: Normal map order (panel, left_bar, corner, dock), then destroy & remap panel.
        {
            let (mut display, _el, mut state) = init_test_compositor();
            let mut client = TestWaylandClient::connect(&mut display, &mut state);
            let dp2 = state.output_by_name("DP-2").unwrap();

            let (panel_surf, panel_ls_id, _panel_vp_id, _) = client
                .create_mapped_layer_surface_with_exclusive_zone(
                    &mut display,
                    &mut state,
                    2,
                    13,
                    0,
                    28,
                    28,
                    "ringo-glass-panel",
                );
            let (left_surf, left_ls_id, left_vp_id, _) = client
                .create_mapped_layer_surface_with_exclusive_zone(
                    &mut display,
                    &mut state,
                    2,
                    7,
                    28,
                    0,
                    28,
                    "ringo-glass-left-bar",
                );
            client.create_mapped_layer_surface_with_exclusive_zone_and_margin(
                &mut display,
                &mut state,
                2,
                5,
                21,
                21,
                -1,
                (27, 0, 0, 27),
                "ringo-glass-corner",
            );
            client.create_mapped_layer_surface_with_exclusive_zone(
                &mut display,
                &mut state,
                3,
                2,
                1892,
                140,
                77,
                "ringo-glass-dock",
            );

            // Destroy panel (simulating hidePanel / toggle_user_hidden).
            let mut destroy_wire = Vec::new();
            TestWaylandClient::push_msg(&mut destroy_wire, panel_ls_id, 7, &[]); // zwlr_layer_surface_v1.destroy
            TestWaylandClient::push_msg(&mut destroy_wire, panel_surf, 0, &[]); // wl_surface.destroy
            client.send_words(&mut display, &mut state, &destroy_wire);
            let _ = client.drain_raw_events();

            // Remap panel while dock and left_bar remain mapped.
            let (_, _, _, remap_events) = client
                .create_mapped_layer_surface_with_exclusive_zone(
                    &mut display,
                    &mut state,
                    2,
                    13,
                    0,
                    28,
                    28,
                    "ringo-glass-panel",
                );
            let resized = client.ack_layer_surface_reconfigure(
                &mut display,
                &mut state,
                left_surf,
                left_ls_id,
                left_vp_id,
                &remap_events,
            );
            assert_eq!(resized, (28, 1052));

            let map = layer_map_for_output(&dp2);
            let left_ls = map
                .layers_on(Layer::Top)
                .find(|ls| ls.namespace() == "ringo-glass-left-bar")
                .expect("left bar layer surface");
            let dock_ls = map
                .layers_on(Layer::Overlay)
                .find(|ls| ls.namespace() == "ringo-glass-dock")
                .expect("dock layer surface");
            let left_geo = map.layer_geometry(left_ls).expect("left geo");
            let dock_geo = map.layer_geometry(dock_ls).expect("dock geo");
            drop(map);

            assert_eq!(
                left_geo,
                smithay::utils::Rectangle::new((0, 28).into(), (28, 1052).into())
            );
            assert!(dock_geo.loc.x >= 28 && dock_geo.loc.x + dock_geo.size.w <= 1920);
        }
    }

    #[test]
    fn all_workspaces_close_overview_close_desktop_and_evacuate_without_slide() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let dp2 = state.output_by_name("DP-2").unwrap();
        let geo = state.space.output_geometry(&dp2).unwrap();
        let (win_a, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 700);
        // Row 0 now has [0 (win_a), 1 (trailing empty)]; Row 1 has [2 (empty)].
        assert_eq!(state.workspaces.row_count(), 2);
        assert_eq!(state.workspaces.len(), 3);

        state.set_overview_mode(ringo_ipc::OverviewMode::AllWorkspaces);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::AllWorkspaces);

        // 1. Clicking top-right "× 閉じる" button closes AllWorkspaces cleanly.
        let win_ws0: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps0 = state.workspaces.snapshots(&win_ws0);
        let grid0 = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps0,
        );
        let (cbx, cby, cbw, cbh) = grid0.close_button;
        state.pointer_location = (
            geo.loc.x as f64 + (cbx + cbw * 0.5) as f64,
            geo.loc.y as f64 + (cby + cbh * 0.5) as f64,
        )
            .into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 10);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 15);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::Closed);

        // 2. Re-open AllWorkspaces and click card 0's close "×" badge -> evacuates win_a to space 1 (now 0).
        state.set_overview_mode(ringo_ipc::OverviewMode::AllWorkspaces);
        let c0 = grid0.cell_for_workspace(0).unwrap();
        let (c0x, c0y) = c0.close_center();
        state.pointer_location = (geo.loc.x as f64 + c0x as f64, geo.loc.y as f64 + c0y as f64).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 20);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 25);

        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::AllWorkspaces);
        assert_eq!(state.workspaces.len(), 2);
        assert_eq!(state.windows.iter().filter(|w| w.id == win_a).count(), 1);
        assert_eq!(state.windows.iter().find(|w| w.id == win_a).unwrap().workspace(), 0);

        // 3. Create an extra space in Row 1 (making Row 1 empty with 2 spaces) and close Row 1 via row_close_buttons.
        state.apply_ipc_command(ringo_ipc::CompositorCommand::CreateWorkspaceInRow(1));
        assert_eq!(state.workspaces.row_len(1), 2);
        let win_ws1: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps1 = state.workspaces.snapshots(&win_ws1);
        let grid1 = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps1,
        );
        let (_, rcx, rcy, _) = grid1.row_close_buttons[1];
        state.pointer_location = (geo.loc.x as f64 + rcx as f64, geo.loc.y as f64 + rcy as f64).into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 30);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 35);
        assert_eq!(state.workspaces.row_count(), 1);
        assert_eq!(state.workspaces.len(), 1);

        // 4. Last desktop cannot be closed.
        state.apply_ipc_command(ringo_ipc::CompositorCommand::RemoveWorkspace(0));
        assert_eq!(state.workspaces.len(), 1);

        // 5. Add a second desktop, click it inside AllWorkspaces -> closes cleanly with ZERO slide transition.
        state.apply_ipc_command(ringo_ipc::CompositorCommand::CreateWorkspace);
        state.apply_ipc_command(ringo_ipc::CompositorCommand::SwitchWorkspace(0));
        assert_eq!(state.workspaces.len(), 2);
        let win_ws2: Vec<usize> = state.windows.iter().map(|w| w.workspace()).collect();
        let snaps2 = state.workspaces.snapshots(&win_ws2);
        let grid2 = crate::render::overlay::compute_all_workspaces_grid(
            geo.size.w as f32,
            geo.size.h as f32,
            &snaps2,
        );
        let cell1 = grid2.cell_for_workspace(1).unwrap();
        state.pointer_location = (
            geo.loc.x as f64 + (cell1.x + cell1.w * 0.5) as f64,
            geo.loc.y as f64 + (cell1.y + cell1.h * 0.5) as f64,
        )
            .into();
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 40);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 45);
        assert_eq!(state.overlays.overview_mode, ringo_ipc::OverviewMode::Closed);
        assert_eq!(state.workspaces.active(), 1);
        assert!(
            state
                .animations
                .workspace_progress_2d(std::time::Instant::now())
                .is_none(),
            "Selecting a card in AllWorkspaces must zoom directly without sideways/vertical slide"
        );
    }

    #[test]
    fn shell_ui_widget_editor_window_stays_floating_and_moves_freely_across_edges_and_monitors() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_dual_monitor_test_compositor();
        state.tiling.settings.tiling_window_mode = true;
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let dp2 = state.output_by_name("DP-2").unwrap();
        let dp3 = state.output_by_name("DP-3").unwrap();
        let wa_dp2 = state.output_workarea(&dp2);
        let ws_dp2 = state.workspace_for_output("DP-2");
        let ws_dp3 = state.workspace_for_output("DP-3");

        // Map an existing normal window on DP-2; in tiling mode it occupies the full workarea.
        state.pointer_location = (400.0, 300.0).into();
        let (win_tiled, _) = client.create_mapped_toplevel(&mut display, &mut state, 900, 900);
        let tiled_rect_before = state
            .windows
            .iter()
            .find(|w| w.id == win_tiled)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .tiled_rect;
        assert_eq!(tiled_rect_before, Some(wa_dp2));

        // Map a floating ShellUI window (Widget Editor) on DP-2.
        let (win_editor, _, _) = client.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            820,
            460,
            Some("org.ringo.ShellUI"),
            None,
        );

        let editor_rw = state.windows.iter().find(|w| w.id == win_editor).unwrap().clone();
        assert!(!editor_rw.has_ssd(), "ShellUI CSD window must not receive SSD");
        assert!(!state.is_auto_tile_candidate(&editor_rw));
        let editor_meta = editor_rw.meta.lock().unwrap().clone();
        assert!(!editor_meta.is_tiled);
        assert_eq!(editor_meta.tiled, ringo_ipc::TiledState::None);
        assert_eq!(editor_meta.last_rect.width, 820);
        assert_eq!(editor_meta.last_rect.height, 460);
        assert_eq!(
            editor_meta.last_rect.x,
            wa_dp2.x + (wa_dp2.width - 820) / 2
        );
        assert_eq!(
            editor_meta.last_rect.y,
            wa_dp2.y + (wa_dp2.height - 460) / 2
        );
        // Existing tiled window on DP-2 must remain undisturbed.
        assert_eq!(
            state
                .windows
                .iter()
                .find(|w| w.id == win_tiled)
                .unwrap()
                .meta
                .lock()
                .unwrap()
                .tiled_rect,
            Some(wa_dp2)
        );

        // Drag near the left/top edge of DP-2: must stay at exact dropped coordinates (no edge tiling or snap-back).
        let start_ptr = (
            editor_meta.last_rect.x as f64 + 120.0,
            editor_meta.last_rect.y as f64 + 24.0,
        );
        state.pointer_location = start_ptr.into();
        state.start_window_move_grab(win_editor, start_ptr.into());
        assert!(state.tiling.drag.is_none(), "non-auto-tile window must not trigger tiling drag previews");

        let edge_ptr = (wa_dp2.x as f64 + 4.0, wa_dp2.y as f64 + 8.0);
        let dx1 = (edge_ptr.0 - start_ptr.0).round() as i32;
        let dy1 = (edge_ptr.1 - start_ptr.1).round() as i32;
        state.pointer_location = edge_ptr.into();
        crate::input::update_pointer_focus(&mut state, 10);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 20);

        let after_edge = editor_rw.meta.lock().unwrap().clone();
        assert_eq!(after_edge.monitor, "DP-2");
        assert_eq!(after_edge.workspace, ws_dp2);
        assert_eq!(after_edge.tiled, ringo_ipc::TiledState::None);
        assert_eq!(
            after_edge.last_rect,
            RectI32::new(
                editor_meta.last_rect.x + dx1,
                editor_meta.last_rect.y + dy1,
                820,
                460,
            )
        );

        // Drag onto DP-3 and release: must land freely on DP-3 without tiling or disturbing DP-2.
        let start_ptr2 = (
            after_edge.last_rect.x as f64 + 120.0,
            after_edge.last_rect.y as f64 + 24.0,
        );
        state.pointer_location = start_ptr2.into();
        state.start_window_move_grab(win_editor, start_ptr2.into());
        let dp3_ptr = (2400.0, 260.0);
        let dx2 = (dp3_ptr.0 - start_ptr2.0).round() as i32;
        let dy2 = (dp3_ptr.1 - start_ptr2.1).round() as i32;
        state.pointer_location = dp3_ptr.into();
        crate::input::update_pointer_focus(&mut state, 30);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 40);

        let after_dp3 = editor_rw.meta.lock().unwrap().clone();
        assert_eq!(after_dp3.monitor, "DP-3");
        assert_eq!(after_dp3.workspace, ws_dp3);
        assert!(!after_dp3.is_tiled);
        assert_eq!(after_dp3.tiled, ringo_ipc::TiledState::None);
        assert_eq!(
            after_dp3.last_rect,
            RectI32::new(
                after_edge.last_rect.x + dx2,
                after_edge.last_rect.y + dy2,
                820,
                460,
            )
        );
        assert_eq!(
            state
                .windows
                .iter()
                .find(|w| w.id == win_tiled)
                .unwrap()
                .meta
                .lock()
                .unwrap()
                .tiled_rect,
            Some(wa_dp2)
        );
        let _ = dp3;
    }

    fn encode_wl_string(buf: &mut Vec<u8>, s: &str) {
        let len_with_nul = (s.len() + 1) as u32;
        buf.extend_from_slice(&len_with_nul.to_ne_bytes());
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
    }

    fn push_wl_packet(buf: &mut Vec<u8>, obj: u32, op: u16, payload: &[u8]) {
        let total = (8 + payload.len()) as u32;
        buf.extend_from_slice(&obj.to_ne_bytes());
        buf.extend_from_slice(&((total << 16) | (op as u32)).to_ne_bytes());
        buf.extend_from_slice(payload);
    }

    fn decode_wl_string(payload: &[u8], off: usize) -> Option<(String, usize)> {
        if off + 4 > payload.len() {
            return None;
        }
        let len = u32::from_ne_bytes(payload[off..off + 4].try_into().ok()?) as usize;
        let padded = (len + 3) & !3;
        let start = off + 4;
        if len == 0 || start + padded > payload.len() {
            return None;
        }
        let s = std::str::from_utf8(&payload[start..start + len - 1]).ok()?.to_string();
        Some((s, start + padded))
    }

    fn make_test_output(name: &str, x: i32, y: i32) -> Output {
        use smithay::output::{Mode, PhysicalProperties, Subpixel};
        let out = Output::new(
            name.into(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "Ringo".into(),
                model: name.into(),
            },
        );
        let mode = Mode {
            size: (1920, 1080).into(),
            refresh: 60_000,
        };
        out.change_current_state(Some(mode), None, None, Some((x, y).into()));
        out.set_preferred(mode);
        out
    }

    #[test]
    fn output_disconnect_relocates_windows_and_cleans_pending_globals() {
        use std::time::{Duration, Instant};

        let (mut display, _el, mut state) = init_test_compositor();
        // Configure HDMI-A-1 at (0,0) and DP-2 at (1920,0) primary.
        state.remove_output_by_name("DP-2");
        state.flush_pending_global_removals(Instant::now() + Duration::from_secs(10));
        state.add_output(make_test_output("HDMI-A-1", 0, 0), (0, 0).into(), false);
        state.add_output(make_test_output("DP-2", 1920, 0), (1920, 0).into(), true);

        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        state.pointer_location = (2400.0, 400.0).into();
        let (win_id, _tl) = client.create_mapped_toplevel(&mut display, &mut state, 800, 600);

        {
            let rw = state.windows.iter().find(|w| w.id == win_id).unwrap();
            let meta = rw.meta.lock().unwrap();
            assert_eq!(meta.monitor, "DP-2");
            assert!(meta.last_rect.x >= 1920);
        }

        // Disconnect DP-2 while HDMI-A-1 stays online.
        state.remove_output_by_name("DP-2");
        assert!(!state.output_globals.contains_key("DP-2"));
        assert_eq!(state.pending_global_removals.len(), 1);
        state.reconcile_workspaces();
        state.sync_windows_to_viewport();

        let hdmi = state.output_by_name("HDMI-A-1").unwrap();
        let hdmi_wa = state.output_workarea(&hdmi);
        {
            let rw = state.windows.iter().find(|w| w.id == win_id).unwrap().clone();
            let meta = rw.meta.lock().unwrap();
            assert_eq!(meta.monitor, "HDMI-A-1");
            assert!(
                meta.last_rect.x >= hdmi_wa.x
                    && meta.last_rect.x + meta.last_rect.width <= hdmi_wa.x + hdmi_wa.width,
                "window must relocate inside HDMI-A-1 workarea {:?}, got {:?}",
                hdmi_wa,
                meta.last_rect
            );
            let elem = state.space_window_for(&rw).unwrap();
            let loc = state.space.element_location(&elem).unwrap();
            assert!(
                loc.x >= hdmi_wa.x && loc.x < hdmi_wa.x + hdmi_wa.width,
                "space location {loc:?} must sit inside {hdmi_wa:?}"
            );
        }

        // Disconnect remaining HDMI-A-1 (0 outputs) and place window far offscreen, then reconnect DP-2.
        state.remove_output_by_name("HDMI-A-1");
        assert_eq!(state.outputs.len(), 0);
        {
            let rw = state.windows.iter().find(|w| w.id == win_id).unwrap().clone();
            rw.meta.lock().unwrap().last_rect = RectI32::new(5000, 4000, 800, 600);
        }

        state.add_output(make_test_output("DP-2", 0, 0), (0, 0).into(), true);
        state.reconcile_workspaces();
        state.ensure_windows_inside_outputs();

        let dp2 = state.output_by_name("DP-2").unwrap();
        let dp2_wa = state.output_workarea(&dp2);
        {
            let rw = state.windows.iter().find(|w| w.id == win_id).unwrap();
            let meta = rw.meta.lock().unwrap();
            assert_eq!(meta.monitor, "DP-2");
            assert!(
                meta.last_rect.x >= dp2_wa.x
                    && meta.last_rect.x + meta.last_rect.width <= dp2_wa.x + dp2_wa.width,
                "0->1 recovery must clamp off-screen window inside {dp2_wa:?}, got {:?}",
                meta.last_rect
            );
        }

        // Expired globals must be cleared once the grace delay elapses.
        state.flush_pending_global_removals(Instant::now() + Duration::from_secs(10));
        assert!(state.pending_global_removals.is_empty());
    }

    #[test]
    fn output_disconnect_and_reconnect_removes_stale_wl_output_and_restores_layer_surfaces() {
        use std::io::Write;
        use std::time::{Duration, Instant};

        let (mut display, _el, mut state) = init_test_compositor();
        state.remove_output_by_name("DP-2");
        state.flush_pending_global_removals(Instant::now() + Duration::from_secs(10));
        state.add_output(make_test_output("HDMI-A-1", 0, 0), (0, 0).into(), false);
        state.add_output(make_test_output("DP-2", 1920, 0), (1920, 0).into(), true);

        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let ls_mgr = client.bind_global(&mut display, &mut state, "zwlr_layer_shell_v1", 4);

        // Drain registry globals (including events sent during connect & bind_global? connect
        // already drained into drain_raw_events, so reconnect or send wl_display.get_registry to inspect live globals!).
        let reg2 = client.next_id;
        client.next_id += 1;
        let mut reg_wire = Vec::new();
        TestWaylandClient::push_msg(&mut reg_wire, 1, 1, &[reg2]); // wl_display.get_registry
        client.sock.write_all(&reg_wire).expect("get_registry");
        display.dispatch_clients(&mut state).expect("dispatch get_registry");
        display.flush_clients().expect("flush get_registry");
        let events = client.drain_raw_events();

        let mut wl_output_globals: Vec<(u32, u32)> = Vec::new();
        for (obj, op, payload) in &events {
            if *obj == reg2 && *op == 0 && payload.len() >= 8 {
                let name = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                if let Some((iface, off)) = decode_wl_string(payload, 4) {
                    if iface == "wl_output" && off + 4 <= payload.len() {
                        let ver = u32::from_ne_bytes(payload[off..off + 4].try_into().unwrap());
                        wl_output_globals.push((name, ver.min(4)));
                    }
                }
            }
        }
        assert_eq!(wl_output_globals.len(), 2, "expected 2 wl_output globals: {wl_output_globals:?}");

        // Bind both wl_output globals on reg2 and map each global name -> output connector name.
        let mut bind_wire = Vec::new();
        let mut bound_ids = Vec::new();
        for &(gname, ver) in &wl_output_globals {
            let oid = client.next_id;
            client.next_id += 1;
            TestWaylandClient::push_bind(&mut bind_wire, reg2, gname, "wl_output", ver, oid);
            bound_ids.push((gname, oid));
        }
        client.sock.write_all(&bind_wire).expect("bind wl_outputs");
        display.dispatch_clients(&mut state).expect("dispatch bind wl_outputs");
        display.flush_clients().expect("flush bind wl_outputs");
        let out_events = client.drain_raw_events();

        let mut dp2_global_name = None;
        let mut dp2_oid = None;
        let mut hdmi_oid = None;
        for (obj, op, payload) in &out_events {
            if *op == 4 {
                // wl_output.name(name: string)
                if let Some((oname, _)) = decode_wl_string(payload, 0) {
                    if let Some(&(gname, oid)) = bound_ids.iter().find(|(_, id)| id == obj) {
                        if oname == "DP-2" {
                            dp2_global_name = Some(gname);
                            dp2_oid = Some(oid);
                        } else if oname == "HDMI-A-1" {
                            hdmi_oid = Some(oid);
                        }
                    }
                }
            }
        }
        let dp2_gname = dp2_global_name.expect("DP-2 wl_output global");
        let dp2_oid = dp2_oid.expect("DP-2 bound wl_output");
        let _hdmi_oid = hdmi_oid.expect("HDMI-A-1 bound wl_output");

        let create_panel_on = |client: &mut TestWaylandClient,
                               display: &mut smithay::reexports::wayland_server::Display<RingoState>,
                               state: &mut RingoState,
                               out_id: u32| -> (u32, Vec<(u32, u16, Vec<u8>)>) {
            let surf_id = client.next_id;
            let ls_id = client.next_id + 1;
            client.next_id += 2;
            let mut wire = Vec::new();
            TestWaylandClient::push_msg(&mut wire, client.compositor_id, 0, &[surf_id]); // create_surface
            let mut ls_payload = Vec::new();
            ls_payload.extend_from_slice(&ls_id.to_ne_bytes());
            ls_payload.extend_from_slice(&surf_id.to_ne_bytes());
            ls_payload.extend_from_slice(&out_id.to_ne_bytes());
            ls_payload.extend_from_slice(&2u32.to_ne_bytes()); // layer = Top
            encode_wl_string(&mut ls_payload, "ringo-glass-panel");
            push_wl_packet(&mut wire, ls_mgr, 0, &ls_payload); // get_layer_surface
            TestWaylandClient::push_msg(&mut wire, ls_id, 0, &[1920, 32]); // set_size
            TestWaylandClient::push_msg(&mut wire, surf_id, 6, &[]); // commit
            client.sock.write_all(&wire).expect("create layer surface");
            display.dispatch_clients(state).expect("dispatch layer surface");
            display.flush_clients().expect("flush layer surface");
            (ls_id, client.drain_raw_events())
        };

        // 1. Live DP-2 wl_output maps ringo-glass-panel cleanly and emits configure.
        let (dp2_ls_id, ev_live) = create_panel_on(&mut client, &mut display, &mut state, dp2_oid);
        assert!(
            ev_live.iter().any(|(o, op, _)| *o == dp2_ls_id && *op == 0),
            "expected configure on live DP-2 layer surface: {ev_live:?}"
        );
        assert!(
            !ev_live.iter().any(|(o, op, _)| *o == dp2_ls_id && *op == 1),
            "live DP-2 layer surface must not be closed: {ev_live:?}"
        );
        let dp2_out = state.output_by_name("DP-2").unwrap();
        {
            let map = smithay::desktop::layer_map_for_output(&dp2_out);
            assert!(
                map.layers().any(|l| l.namespace() == "ringo-glass-panel"),
                "ringo-glass-panel should be mapped on DP-2"
            );
        }

        // 2. Remove DP-2 -> client gets wl_registry.global_remove AND zwlr_layer_surface_v1.closed.
        state.remove_output_by_name("DP-2");
        display.dispatch_clients(&mut state).expect("dispatch dp2 remove");
        display.flush_clients().expect("flush dp2 remove");
        let ev_remove = client.drain_raw_events();
        assert!(
            ev_remove.iter().any(|(o, op, p)| {
                *o == reg2 && *op == 1 && p.len() >= 4 && u32::from_ne_bytes(p[0..4].try_into().unwrap()) == dp2_gname
            }),
            "expected wl_registry.global_remove for DP-2 global {dp2_gname}: {ev_remove:?}"
        );
        assert!(
            ev_remove.iter().any(|(o, op, _)| *o == dp2_ls_id && *op == 1),
            "expected zwlr_layer_surface_v1.closed for disconnected DP-2 panel: {ev_remove:?}"
        );

        // 3. Creating a new layer surface on the stale dead DP-2 wl_output is rejected & closed.
        let (stale_ls_id, ev_stale) = create_panel_on(&mut client, &mut display, &mut state, dp2_oid);
        assert!(
            ev_stale.iter().any(|(o, op, _)| *o == stale_ls_id && *op == 1),
            "stale wl_output must receive zwlr_layer_surface_v1.closed: {ev_stale:?}"
        );

        // 4. Removing last output (0 outputs) causes output=0 layer surface request to receive closed.
        state.remove_output_by_name("HDMI-A-1");
        let (zero_ls_id, ev_zero) = create_panel_on(&mut client, &mut display, &mut state, 0);
        assert!(
            ev_zero.iter().any(|(o, op, _)| *o == zero_ls_id && *op == 1),
            "0-output get_layer_surface must receive closed: {ev_zero:?}"
        );

        // 5. Reconnecting DP-2 announces a fresh wl_output global whose layer surface configures & maps cleanly.
        state.add_output(make_test_output("DP-2", 0, 0), (0, 0).into(), true);
        display.dispatch_clients(&mut state).expect("dispatch dp2 reconnect");
        display.flush_clients().expect("flush dp2 reconnect");
        let ev_reconn = client.drain_raw_events();
        let mut new_dp2_global = None;
        for (obj, op, payload) in &ev_reconn {
            if *obj == reg2 && *op == 0 && payload.len() >= 8 {
                let gname = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                if let Some((iface, off)) = decode_wl_string(payload, 4) {
                    if iface == "wl_output" && off + 4 <= payload.len() {
                        let ver = u32::from_ne_bytes(payload[off..off + 4].try_into().unwrap());
                        new_dp2_global = Some((gname, ver.min(4)));
                    }
                }
            }
        }
        let (new_gname, new_ver) = new_dp2_global.expect("reconnected DP-2 must emit new wl_output global");
        assert_ne!(new_gname, dp2_gname);

        let new_dp2_oid = client.next_id;
        client.next_id += 1;
        let mut rebind_wire = Vec::new();
        TestWaylandClient::push_bind(&mut rebind_wire, reg2, new_gname, "wl_output", new_ver, new_dp2_oid);
        client.sock.write_all(&rebind_wire).expect("bind new DP-2");
        display.dispatch_clients(&mut state).expect("dispatch bind new DP-2");
        display.flush_clients().expect("flush bind new DP-2");
        let ev_rebind = client.drain_raw_events();
        assert!(
            ev_rebind.iter().any(|(o, op, p)| {
                *o == new_dp2_oid && *op == 4 && decode_wl_string(p, 0).map(|(s, _)| s == "DP-2").unwrap_or(false)
            }),
            "new wl_output must announce name DP-2: {ev_rebind:?}"
        );

        let (reconn_ls_id, ev_new_panel) = create_panel_on(&mut client, &mut display, &mut state, new_dp2_oid);
        assert!(
            ev_new_panel.iter().any(|(o, op, _)| *o == reconn_ls_id && *op == 0),
            "reconnected DP-2 layer surface must configure cleanly: {ev_new_panel:?}"
        );
        assert!(
            !ev_new_panel.iter().any(|(o, op, _)| *o == reconn_ls_id && *op == 1),
            "reconnected DP-2 layer surface must not receive closed: {ev_new_panel:?}"
        );
        let new_dp2_out = state.output_by_name("DP-2").unwrap();
        {
            let map = smithay::desktop::layer_map_for_output(&new_dp2_out);
            assert!(
                map.layers().any(|l| l.namespace() == "ringo-glass-panel"),
                "ringo-glass-panel must map onto reconnected DP-2"
            );
        }
    }

    #[test]
    fn interactive_move_grab_sends_pointer_leave_and_suppresses_released_leak() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let ptr_id = client.get_pointer(&mut display, &mut state);

        let (win_id, _xdg_surf_id, toplevel_id) = client.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            800,
            600,
            None,
            None,
        );
        let rw = state.windows.iter().find(|w| w.id == win_id).unwrap().clone();
        let elem = state.space_window_for(&rw).unwrap();
        state.move_window_preserving_z_order(&elem, (100, 100));
        rw.meta.lock().unwrap().last_rect = RectI32::new(100, 100, 800, 600 + rw.ssd_height());
        let win_surf = rw.wl_surface().unwrap();
        let (surf_loc, _) =
            crate::input::surface_location_and_bounds(&state, &win_surf).expect("surface bounds");

        state.pointer_location = (surf_loc.x + 120.0, surf_loc.y + 24.0).into();
        crate::input::update_pointer_focus(&mut state, 10);
        display.flush_clients().expect("flush enter");
        let enter_events = client.drain_raw_events();
        assert!(
            enter_events
                .iter()
                .any(|(obj, op, _)| *obj == ptr_id && *op == 0),
            "expected wl_pointer.enter before move grab: {enter_events:?}"
        );

        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 20);
        display.flush_clients().expect("flush press");
        let press_events = client.drain_raw_events();
        let press_serial = press_events
            .iter()
            .find_map(|(obj, op, payload)| {
                if *obj == ptr_id && *op == 3 && payload.len() >= 16 {
                    let btn_state = u32::from_ne_bytes(payload[12..16].try_into().unwrap());
                    if btn_state == 1 {
                        return Some(u32::from_ne_bytes(payload[0..4].try_into().unwrap()));
                    }
                }
                None
            })
            .expect("expected wl_pointer.button press serial");

        // Trigger xdg_toplevel.move (opcode 5) and verify immediate wl_pointer.leave + grab.
        let mut move_wire = Vec::new();
        TestWaylandClient::push_msg(&mut move_wire, toplevel_id, 5, &[client.seat_id, press_serial]);
        client.send_words(&mut display, &mut state, &move_wire);
        let grab_events = client.drain_raw_events();
        assert!(
            grab_events
                .iter()
                .any(|(obj, op, _)| *obj == ptr_id && *op == 1),
            "xdg_toplevel.move must emit wl_pointer.leave immediately: {grab_events:?}"
        );
        let ptr = state.seat.get_pointer().unwrap();
        assert!(ptr.is_grabbed(), "pointer must enter InteractivePointerGrab");
        assert!(
            ptr.current_focus().is_none(),
            "pointer focus must be cleared during interactive move grab"
        );
        assert!(state.interactive_grab.is_some());

        // Move and release BTN_LEFT; client must NOT receive a leaked wl_pointer.button(Released).
        state.pointer_location = (surf_loc.x + 180.0, surf_loc.y + 84.0).into();
        crate::input::update_pointer_focus(&mut state, 30);
        display.flush_clients().expect("flush drag");
        let drag_events = client.drain_raw_events();
        assert!(
            !drag_events
                .iter()
                .any(|(obj, op, _)| *obj == ptr_id && (*op == 0 || *op == 3)),
            "interactive move drag must not deliver enter/button events: {drag_events:?}"
        );

        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 40);
        display.flush_clients().expect("flush release");
        let release_events = client.drain_raw_events();
        assert!(
            !release_events
                .iter()
                .any(|(obj, op, _)| *obj == ptr_id && *op == 3),
            "interactive move release must not leak wl_pointer.button(Released): {release_events:?}"
        );
        assert!(
            release_events
                .iter()
                .any(|(obj, op, _)| *obj == ptr_id && *op == 0),
            "dropping interactive move over surface must resync wl_pointer.enter: {release_events:?}"
        );
        assert!(!ptr.is_grabbed(), "pointer grab must clear after release");
        assert!(state.interactive_grab.is_none());

        // A subsequent normal click must deliver Pressed and Released cleanly.
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 50);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 60);
        display.flush_clients().expect("flush post-drag click");
        let click_events: Vec<u32> = client
            .drain_raw_events()
            .into_iter()
            .filter_map(|(obj, op, payload)| {
                if obj == ptr_id && op == 3 && payload.len() >= 16 {
                    Some(u32::from_ne_bytes(payload[12..16].try_into().unwrap()))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(click_events, vec![1, 0]);
    }

    #[test]
    fn interactive_resize_grab_sends_pointer_leave_and_suppresses_released_leak() {
        use smithay::backend::input::ButtonState;

        let (mut display, _el, mut state) = init_test_compositor();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);
        let ptr_id = client.get_pointer(&mut display, &mut state);

        let (win_id, _surf_id) =
            client.create_mapped_toplevel_with_surface(&mut display, &mut state, 800, 600);
        let rw = state.windows.iter().find(|w| w.id == win_id).unwrap().clone();
        let elem = state.space_window_for(&rw).unwrap();
        state.move_window_preserving_z_order(&elem, (100, 100));
        rw.meta.lock().unwrap().last_rect = RectI32::new(100, 100, 800, 600 + rw.ssd_height());
        let win_surf = rw.wl_surface().unwrap();
        let (surf_loc, _) =
            crate::input::surface_location_and_bounds(&state, &win_surf).expect("surface bounds");

        state.pointer_location = (surf_loc.x + 200.0, surf_loc.y + 150.0).into();
        crate::input::update_pointer_focus(&mut state, 10);
        display.flush_clients().expect("flush enter");
        let enter_events = client.drain_raw_events();
        assert!(
            enter_events
                .iter()
                .any(|(obj, op, _)| *obj == ptr_id && *op == 0),
            "expected wl_pointer.enter before resize grab: {enter_events:?}"
        );

        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Pressed, 20);
        display.flush_clients().expect("flush press");
        let _ = client.drain_raw_events();

        state.start_window_resize_grab(
            win_id,
            state.pointer_location,
            false,
            true,
            false,
            true,
        );
        display.flush_clients().expect("flush resize grab leave");
        let grab_events = client.drain_raw_events();
        assert!(
            grab_events
                .iter()
                .any(|(obj, op, _)| *obj == ptr_id && *op == 1),
            "start_window_resize_grab must emit wl_pointer.leave immediately: {grab_events:?}"
        );
        let ptr = state.seat.get_pointer().unwrap();
        assert!(ptr.is_grabbed());
        assert!(ptr.current_focus().is_none());

        state.pointer_location = (surf_loc.x + 160.0, surf_loc.y + 120.0).into();
        crate::input::update_pointer_focus(&mut state, 30);
        crate::input::process_pointer_button(&mut state, 0x110, ButtonState::Released, 40);
        display.flush_clients().expect("flush resize release");
        let release_events = client.drain_raw_events();
        assert!(
            !release_events
                .iter()
                .any(|(obj, op, _)| *obj == ptr_id && *op == 3),
            "interactive resize release must not leak wl_pointer.button(Released): {release_events:?}"
        );
        assert!(
            release_events
                .iter()
                .any(|(obj, op, _)| *obj == ptr_id && *op == 0),
            "dropping interactive resize over surface must resync wl_pointer.enter: {release_events:?}"
        );
        assert!(!ptr.is_grabbed());
        assert!(state.interactive_grab.is_none());
    }

    #[test]
    fn auto_tile_before_first_commit_does_not_save_placeholder_floating_rect() {
        let (mut display, _el, mut state) = init_test_compositor();
        state.settings.tiling.tiling_window_mode = true;
        state.tiling.settings.tiling_window_mode = true;
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let out = state.active_output().unwrap();
        let wa = state.output_workarea(&out);
        let expected_fallback_w = (wa.width * 3 / 4).max(400);
        let expected_fallback_h = (wa.height * 3 / 4).max(300);

        // Uncommitted Wayland toplevel gets auto-tiled before any buffer is attached;
        // synthetic (800, 600) placeholder must NOT be stored as saved_floating_rect.
        let (win1, _) = client.create_toplevel(&mut display, &mut state, None);
        {
            let rw1 = state.windows.iter().find(|w| w.id == win1).unwrap();
            let meta1 = rw1.meta.lock().unwrap();
            assert!(!meta1.first_buffer_committed);
            assert_eq!(meta1.saved_floating_rect, None);
        }
        let restored1 = state.untile_window(win1, true, None).expect("untile win1");
        assert_eq!(restored1.width, expected_fallback_w);
        assert_eq!(restored1.height, expected_fallback_h);

        // By contrast, a floating window with first_buffer_committed == true MUST preserve
        // its actual floating geometry when later tiled and untiled.
        state.settings.tiling.tiling_window_mode = false;
        state.tiling.settings.tiling_window_mode = false;
        let (win2, _) = client.create_mapped_toplevel(&mut display, &mut state, 1120, 820);
        let floating_rect = {
            let rw2 = state.windows.iter().find(|w| w.id == win2).unwrap();
            let meta2 = rw2.meta.lock().unwrap();
            assert!(meta2.first_buffer_committed);
            assert_eq!(meta2.last_rect.width, 1120);
            meta2.last_rect
        };
        state.settings.tiling.tiling_window_mode = true;
        state.tiling.settings.tiling_window_mode = true;
        state.auto_tile_on_window_open(win2, false);
        {
            let rw2 = state.windows.iter().find(|w| w.id == win2).unwrap();
            let meta2 = rw2.meta.lock().unwrap();
            assert_eq!(meta2.saved_floating_rect, Some(floating_rect));
        }
        let restored2 = state.untile_window(win2, true, None).expect("untile win2");
        assert_eq!(restored2, floating_rect);
    }

    #[test]
    fn youtube_gemini_helper_popup_stays_invisible_when_app_id_set_before_commit() {
        let (mut display, _el, mut state) = init_test_compositor();
        state.settings.tiling.tiling_window_mode = true;
        state.tiling.settings.tiling_window_mode = true;
        state.skip_hidden_helper_pid_check = true;
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (yt_main, _, _) = client.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            1200,
            800,
            Some("chrome-www.youtube.com__-Default"),
            None,
        );
        state.animations.remove_window(yt_main);
        let yt_rect = state
            .windows
            .iter()
            .find(|w| w.id == yt_main)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .last_rect;
        state.snapshot_dirty = false;
        state.needs_redraw = false;

        let (helper_win, helper_xdg_surf, helper_tl) = client.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            1558,
            957,
            Some(crate::wm::YOUTUBE_GEMINI_HELPER_APP_ID),
            None,
        );

        let helper_rect = {
            let hw = state.windows.iter().find(|w| w.id == helper_win).unwrap();
            assert!(hw.is_hidden_helper());
            assert!(hw.is_minimized());
            assert!(!hw.has_ssd());
            hw.meta.lock().unwrap().last_rect
        };
        assert_eq!(state.focused_window_id, Some(yt_main));
        assert!(is_window_pending_activated(&state, yt_main));
        assert!(!is_window_pending_activated(&state, helper_win));
        assert_eq!(
            state
                .windows
                .iter()
                .find(|w| w.id == yt_main)
                .unwrap()
                .meta
                .lock()
                .unwrap()
                .last_rect,
            yt_rect
        );
        assert!(!state.animations.is_animating());
        assert!(!state.snapshot_dirty);
        assert!(!state.needs_redraw);
        match state.build_snapshot() {
            ringo_ipc::CompositorEvent::Snapshot { windows, .. } => {
                assert_eq!(windows.iter().map(|w| w.id).collect::<Vec<_>>(), vec![yt_main]);
            }
            _ => panic!("expected Snapshot"),
        }
        assert_eq!(
            state
                .mru_ordered_windows()
                .iter()
                .map(|w| w.id)
                .collect::<Vec<_>>(),
            vec![yt_main]
        );
        let probe = (
            helper_rect.x as f64 + helper_rect.width as f64 * 0.5,
            helper_rect.y as f64 + helper_rect.height as f64 * 0.5,
        )
            .into();
        match crate::input::pointer_target_under(&state, probe) {
            Some(crate::input::PointerTarget::Surface { window_id, .. }) => {
                assert_eq!(window_id, Some(yt_main));
            }
            Some(crate::input::PointerTarget::SsdChrome { window_id, .. }) => {
                panic!("expected surface hit on YouTube main window, got SsdChrome({window_id})");
            }
            None => panic!("expected pointer hit on YouTube main window, got None"),
        }

        // Chromium sends set_minimized + title updates while hidden -> must stay silent.
        let mut update_wire = Vec::new();
        TestWaylandClient::push_msg(&mut update_wire, helper_tl, 13, &[]); // set_minimized
        TestWaylandClient::push_str_msg(&mut update_wire, helper_tl, 2, "Gemini"); // set_title
        client.send_words(&mut display, &mut state, &update_wire);
        assert_eq!(state.focused_window_id, Some(yt_main));
        assert!(!state.animations.is_animating());
        assert!(!state.snapshot_dirty);
        assert!(!state.needs_redraw);

        // Destroying helper must not spawn closing animations or dirty snapshots.
        let mut destroy_wire = Vec::new();
        TestWaylandClient::push_msg(&mut destroy_wire, helper_tl, 0, &[]); // xdg_toplevel.destroy
        TestWaylandClient::push_msg(&mut destroy_wire, helper_xdg_surf, 0, &[]); // xdg_surface.destroy
        client.send_words(&mut display, &mut state, &destroy_wire);
        assert!(state.windows.iter().all(|w| w.id != helper_win));
        assert_eq!(state.focused_window_id, Some(yt_main));
        assert!(!state.animations.is_animating());
        assert!(!state.animations.has_closing_window(helper_win));
        assert!(!state.snapshot_dirty);
        assert!(!state.needs_redraw);
    }

    #[test]
    fn youtube_gemini_helper_late_set_app_id_restores_focus_and_reclaims_tiling() {
        let (mut display, _el, mut state) = init_test_compositor();
        state.settings.tiling.tiling_window_mode = true;
        state.tiling.settings.tiling_window_mode = true;
        state.skip_hidden_helper_pid_check = true;
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (yt_main, _, _) = client.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            1200,
            800,
            Some("chrome-www.youtube.com__-Default"),
            None,
        );
        state.animations.remove_window(yt_main);
        let yt_rect = state
            .windows
            .iter()
            .find(|w| w.id == yt_main)
            .unwrap()
            .meta
            .lock()
            .unwrap()
            .last_rect;

        // Initial commit arrives before set_app_id.
        let (helper_win, helper_tl) = client.create_toplevel(&mut display, &mut state, None);
        assert_eq!(state.focused_window_id, Some(helper_win));

        let mut app_id_wire = Vec::new();
        TestWaylandClient::push_str_msg(
            &mut app_id_wire,
            helper_tl,
            3,
            crate::wm::YOUTUBE_GEMINI_HELPER_APP_ID,
        );
        client.send_words(&mut display, &mut state, &app_id_wire);

        {
            let hw = state.windows.iter().find(|w| w.id == helper_win).unwrap();
            assert!(hw.is_hidden_helper());
            assert!(hw.is_minimized());
        }
        assert_eq!(state.focused_window_id, Some(yt_main));
        assert!(is_window_pending_activated(&state, yt_main));
        assert!(!is_window_pending_activated(&state, helper_win));
        assert_eq!(
            state
                .windows
                .iter()
                .find(|w| w.id == yt_main)
                .unwrap()
                .meta
                .lock()
                .unwrap()
                .last_rect,
            yt_rect
        );
        assert!(state.animations.get_window(helper_win).is_none());
        match state.build_snapshot() {
            ringo_ipc::CompositorEvent::Snapshot { windows, .. } => {
                assert_eq!(windows.iter().map(|w| w.id).collect::<Vec<_>>(), vec![yt_main]);
            }
            _ => panic!("expected Snapshot"),
        }
        assert_eq!(
            state
                .mru_ordered_windows()
                .iter()
                .map(|w| w.id)
                .collect::<Vec<_>>(),
            vec![yt_main]
        );
    }

    #[test]
    fn youtube_gemini_helper_spoof_protection_fails_closed_without_youtube_pid() {
        let (mut display, _el, mut state) = init_test_compositor();
        assert!(!state.skip_hidden_helper_pid_check);
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (win_id, _, _) = client.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            800,
            600,
            Some(crate::wm::YOUTUBE_GEMINI_HELPER_APP_ID),
            None,
        );
        let rw = state.windows.iter().find(|w| w.id == win_id).unwrap();
        assert!(!rw.is_hidden_helper());
        match state.build_snapshot() {
            ringo_ipc::CompositorEvent::Snapshot { windows, .. } => {
                assert_eq!(windows.iter().map(|w| w.id).collect::<Vec<_>>(), vec![win_id]);
            }
            _ => panic!("expected Snapshot"),
        }
    }

    #[test]
    fn youtube_main_and_options_windows_remain_visible_with_helper_rule_active() {
        let (mut display, _el, mut state) = init_test_compositor();
        state.skip_hidden_helper_pid_check = true;
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        let (yt_main, _, _) = client.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            1200,
            800,
            Some("chrome-www.youtube.com__-Default"),
            None,
        );
        let (yt_opts, _, _) = client.create_mapped_toplevel_detailed(
            &mut display,
            &mut state,
            900,
            700,
            Some("org.nixos.YouTubeDesktop"),
            None,
        );
        for id in [yt_main, yt_opts] {
            let rw = state.windows.iter().find(|w| w.id == id).unwrap();
            assert!(!rw.is_hidden_helper());
        }
        assert_eq!(state.focused_window_id, Some(yt_opts));
        match state.build_snapshot() {
            ringo_ipc::CompositorEvent::Snapshot { windows, .. } => {
                assert_eq!(
                    windows.iter().map(|w| w.id).collect::<Vec<_>>(),
                    vec![yt_main, yt_opts]
                );
            }
            _ => panic!("expected Snapshot"),
        }
    }

    #[test]
    fn layer_surface_set_size_rearranges_and_reconfigures_dock() {
        let (mut display, _el, mut state) = init_test_compositor();
        let dp2 = state.outputs[0].clone();
        let mut client = TestWaylandClient::connect(&mut display, &mut state);

        // Layer::Overlay = 3, Anchor::Bottom = 2, initial 720x160, exclusive_zone = 77.
        let (dock_surf, dock_ls_id, dock_vp_id, _) = client
            .create_mapped_layer_surface_with_exclusive_zone(
                &mut display,
                &mut state,
                3,
                2,
                720,
                160,
                77,
                "ringo-glass-dock",
            );
        {
            let map = smithay::desktop::layer_map_for_output(&dp2);
            let dock_ls = map
                .layers_on(smithay::wayland::shell::wlr_layer::Layer::Overlay)
                .find(|ls| ls.namespace() == "ringo-glass-dock")
                .expect("dock layer surface");
            assert_eq!(
                map.layer_geometry(dock_ls),
                Some(smithay::utils::Rectangle::new((600, 920).into(), (720, 160).into()))
            );
        }

        // Grow Dock via set_size + commit WITHOUT attaching a new buffer yet (gtk4-layer-shell flow).
        let _ = client.drain_raw_events();
        let mut grow_wire = Vec::new();
        TestWaylandClient::push_msg(&mut grow_wire, dock_ls_id, 0, &[910u32, 160u32]); // set_size
        TestWaylandClient::push_msg(&mut grow_wire, dock_surf, 6, &[]); // commit
        client.send_words(&mut display, &mut state, &grow_wire);

        let grow_events = client.drain_raw_events();
        let grown_cfg = grow_events.iter().find_map(|(obj, op, payload)| {
            if *obj == dock_ls_id && *op == 0 && payload.len() >= 12 {
                let w = u32::from_ne_bytes(payload[4..8].try_into().unwrap()) as i32;
                let h = u32::from_ne_bytes(payload[8..12].try_into().unwrap()) as i32;
                Some((w, h))
            } else {
                None
            }
        });
        assert_eq!(
            grown_cfg,
            Some((910, 160)),
            "set_size on already-mapped Dock must trigger LayerMap::arrange and emit configure(910, 160); events={grow_events:?}"
        );
        {
            let map = smithay::desktop::layer_map_for_output(&dp2);
            let dock_ls = map
                .layers_on(smithay::wayland::shell::wlr_layer::Layer::Overlay)
                .find(|ls| ls.namespace() == "ringo-glass-dock")
                .expect("dock layer surface");
            let geo = map.layer_geometry(dock_ls).expect("dock geo");
            assert_eq!(geo.loc.x, (1920 - 910) / 2);
        }

        let acked = client.ack_layer_surface_reconfigure(
            &mut display,
            &mut state,
            dock_surf,
            dock_ls_id,
            dock_vp_id,
            &grow_events,
        );
        assert_eq!(acked, (910, 160));
        {
            let map = smithay::desktop::layer_map_for_output(&dp2);
            let dock_ls = map
                .layers_on(smithay::wayland::shell::wlr_layer::Layer::Overlay)
                .find(|ls| ls.namespace() == "ringo-glass-dock")
                .expect("dock layer surface");
            assert_eq!(
                map.layer_geometry(dock_ls),
                Some(smithay::utils::Rectangle::new((505, 920).into(), (910, 160).into()))
            );
        }

        // Shrink Dock back to 720x160 before attaching buffer -> must emit configure(720, 160).
        let _ = client.drain_raw_events();
        let mut shrink_wire = Vec::new();
        TestWaylandClient::push_msg(&mut shrink_wire, dock_ls_id, 0, &[720u32, 160u32]); // set_size
        TestWaylandClient::push_msg(&mut shrink_wire, dock_surf, 6, &[]); // commit
        client.send_words(&mut display, &mut state, &shrink_wire);
        let shrink_events = client.drain_raw_events();
        let shrunk_cfg = shrink_events.iter().find_map(|(obj, op, payload)| {
            if *obj == dock_ls_id && *op == 0 && payload.len() >= 12 {
                let w = u32::from_ne_bytes(payload[4..8].try_into().unwrap()) as i32;
                let h = u32::from_ne_bytes(payload[8..12].try_into().unwrap()) as i32;
                Some((w, h))
            } else {
                None
            }
        });
        assert_eq!(
            shrunk_cfg,
            Some((720, 160)),
            "shrinking Dock via set_size must emit configure(720, 160); events={shrink_events:?}"
        );
    }
}
