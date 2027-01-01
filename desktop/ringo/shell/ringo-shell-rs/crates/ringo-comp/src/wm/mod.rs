pub mod rules;
pub mod tiling;
pub mod window;
pub mod workspace;

pub use rules::{
    apply_spotlight_rule, is_desktop_icons_window, is_shell_ui_window, is_spotlight_window,
    is_steam_game_class, is_steam_game_pid, is_vm_window_class, is_youtube_desktop_pid,
    is_youtube_gemini_helper_class, YOUTUBE_GEMINI_HELPER_APP_ID,
};
pub use tiling::{
    adaptive_tile_rect, classify_tiled_state, compute_snap_layout_assignments,
    compute_snap_layout_bar_geometry, compute_snap_target, compute_tiled_rect,
    compute_tiling_mode_insert, compute_tiling_mode_partition, compute_tiling_mode_reclaim,
    compute_tiling_popup_geometry, default_tile_rect, get_best_free_rect, get_free_screen,
    is_valid_full_partition, rect_add_gaps, rect_get_neighbor, rect_try_align_with,
    resolve_dynamic_tiling_state, snap_zone_to_rect, Direction, DragModifiers, DragMoveMode,
    DragPreviewState, DynamicTileDecision, EdgeSnapTarget, ResizeGroupSession, SnapLayoutModalState,
    SnapLayoutTemplate, TileAction, TileRatios, TiledWindowInfo, TilingManager,
    TilingPopupCandidate, TilingPopupState, SNAP_LAYOUTS, UNTAB_DRAG_DEADZONE_PX,
};
pub use window::{LauncherOrigin, RingoWindow, WindowMeta};
pub use workspace::{SpaceState, WorkspaceManager, WorkspaceRemap, WorkspaceRow};
