//! Recursive binary split tree built with `gtk::Paned` for Ghostty-style splits.

use std::rc::Rc;

use gtk::prelude::*;
use ringo_term_config::{SplitDir, SplitFocus};

use crate::surface::TerminalSession;

fn detach_from_parent(widget: &gtk::Widget) {
    let Some(parent) = widget.parent() else {
        return;
    };
    if let Ok(paned) = parent.clone().downcast::<gtk::Paned>() {
        if paned.start_child().as_ref() == Some(widget) {
            paned.set_start_child(gtk::Widget::NONE);
        }
        if paned.end_child().as_ref() == Some(widget) {
            paned.set_end_child(gtk::Widget::NONE);
        }
    } else if let Ok(bx) = parent.downcast::<gtk::Box>() {
        bx.remove(widget);
    } else {
        widget.unparent();
    }
}

pub fn sync_container(container: &gtk::Box, root_widget: &gtk::Widget) {
    if container.first_child().as_ref() == Some(root_widget)
        && root_widget.next_sibling().is_none()
    {
        return;
    }
    while let Some(c) = container.first_child() {
        container.remove(&c);
    }
    detach_from_parent(root_widget);
    container.append(root_widget);
}

pub enum SplitNode {
    Leaf(Rc<TerminalSession>),
    Branch {
        paned: gtk::Paned,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
        horizontal: bool,
    },
}

impl SplitNode {
    pub fn widget(&self) -> gtk::Widget {
        match self {
            SplitNode::Leaf(s) => s.widget.clone().upcast(),
            SplitNode::Branch { paned, .. } => paned.clone().upcast(),
        }
    }

    pub fn is_split(&self) -> bool {
        matches!(self, SplitNode::Branch { .. })
    }

    pub fn contains(&self, target: &Rc<TerminalSession>) -> bool {
        match self {
            SplitNode::Leaf(s) => Rc::ptr_eq(s, target),
            SplitNode::Branch { first, second, .. } => {
                first.contains(target) || second.contains(target)
            }
        }
    }

    pub fn set_zoom(&self, target: Option<&Rc<TerminalSession>>) {
        match target {
            None => match self {
                SplitNode::Leaf(s) => s.widget.set_visible(true),
                SplitNode::Branch { paned, first, second, .. } => {
                    paned.set_visible(true);
                    first.set_zoom(None);
                    second.set_zoom(None);
                }
            },
            Some(t) => match self {
                SplitNode::Leaf(s) => s.widget.set_visible(Rc::ptr_eq(s, t)),
                SplitNode::Branch { paned, first, second, .. } => {
                    let in_first = first.contains(t);
                    let in_second = second.contains(t);
                    paned.set_visible(in_first || in_second);
                    first.widget().set_visible(in_first);
                    second.widget().set_visible(in_second);
                    if in_first {
                        first.set_zoom(Some(t));
                    } else if in_second {
                        second.set_zoom(Some(t));
                    }
                }
            },
        }
    }

    pub fn collect_sessions(&self, out: &mut Vec<Rc<TerminalSession>>) {
        match self {
            SplitNode::Leaf(s) => out.push(Rc::clone(s)),
            SplitNode::Branch { first, second, .. } => {
                first.collect_sessions(out);
                second.collect_sessions(out);
            }
        }
    }

    pub fn split_leaf(
        &mut self,
        target: &Rc<TerminalSession>,
        dir: SplitDir,
        new_session: Rc<TerminalSession>,
    ) -> bool {
        match self {
            SplitNode::Leaf(cur) => {
                if !Rc::ptr_eq(cur, target) {
                    return false;
                }
                let old = Rc::clone(cur);
                let horizontal = matches!(dir, SplitDir::Left | SplitDir::Right);
                let new_first = matches!(dir, SplitDir::Left | SplitDir::Up);

                // Measure before detaching — detached widgets report 0.
                let raw_size = if horizontal {
                    old.widget.width()
                } else {
                    old.widget.height()
                };
                let old_size = if raw_size > 0 {
                    raw_size
                } else {
                    old.widget
                        .parent()
                        .map(|p| if horizontal { p.width() } else { p.height() })
                        .unwrap_or(0)
                };

                detach_from_parent(old.widget.upcast_ref());
                detach_from_parent(new_session.widget.upcast_ref());

                let paned = gtk::Paned::new(if horizontal {
                    gtk::Orientation::Horizontal
                } else {
                    gtk::Orientation::Vertical
                });
                paned.set_hexpand(true);
                paned.set_vexpand(true);
                paned.set_wide_handle(false);
                paned.set_resize_start_child(true);
                paned.set_resize_end_child(true);
                paned.set_shrink_start_child(false);
                paned.set_shrink_end_child(false);

                let (first_node, second_node) = if new_first {
                    (SplitNode::Leaf(new_session), SplitNode::Leaf(old))
                } else {
                    (SplitNode::Leaf(old), SplitNode::Leaf(new_session))
                };
                paned.set_start_child(Some(&first_node.widget()));
                paned.set_end_child(Some(&second_node.widget()));

                if old_size > 0 {
                    paned.set_position((old_size / 2).max(48));
                } else {
                    let paned_weak = paned.downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(p) = paned_weak.upgrade() {
                            let size = if horizontal { p.width() } else { p.height() };
                            if size > 0 {
                                p.set_position((size / 2).max(48));
                            }
                        }
                    });
                }

                *self = SplitNode::Branch {
                    paned,
                    first: Box::new(first_node),
                    second: Box::new(second_node),
                    horizontal,
                };
                true
            }
            SplitNode::Branch { paned, first, second, .. } => {
                if first.split_leaf(target, dir, Rc::clone(&new_session)) {
                    let w = first.widget();
                    if paned.start_child().as_ref() != Some(&w) {
                        detach_from_parent(&w);
                        paned.set_start_child(Some(&w));
                    }
                    true
                } else if second.split_leaf(target, dir, new_session) {
                    let w = second.widget();
                    if paned.end_child().as_ref() != Some(&w) {
                        detach_from_parent(&w);
                        paned.set_end_child(Some(&w));
                    }
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Removes `target` leaf. Returns `Some(true)` if removed (and caller should keep `self`),
    /// `Some(false)` if this entire node became empty and should be dropped.
    pub fn remove_leaf(&mut self, target: &Rc<TerminalSession>) -> Option<bool> {
        match self {
            SplitNode::Leaf(cur) => {
                if Rc::ptr_eq(cur, target) {
                    Some(false)
                } else {
                    None
                }
            }
            SplitNode::Branch { paned, first, second, .. } => {
                if let Some(keep_first) = first.remove_leaf(target) {
                    if !keep_first {
                        paned.set_start_child(gtk::Widget::NONE);
                        paned.set_end_child(gtk::Widget::NONE);
                        let dummy = SplitNode::Leaf(Rc::clone(target));
                        let survivor = std::mem::replace(second.as_mut(), dummy);
                        *self = survivor;
                    } else {
                        let w = first.widget();
                        if paned.start_child().as_ref() != Some(&w) {
                            paned.set_start_child(gtk::Widget::NONE);
                            detach_from_parent(&w);
                            paned.set_start_child(Some(&w));
                        }
                    }
                    return Some(true);
                }
                if let Some(keep_second) = second.remove_leaf(target) {
                    if !keep_second {
                        paned.set_start_child(gtk::Widget::NONE);
                        paned.set_end_child(gtk::Widget::NONE);
                        let dummy = SplitNode::Leaf(Rc::clone(target));
                        let survivor = std::mem::replace(first.as_mut(), dummy);
                        *self = survivor;
                    } else {
                        let w = second.widget();
                        if paned.end_child().as_ref() != Some(&w) {
                            paned.set_end_child(gtk::Widget::NONE);
                            detach_from_parent(&w);
                            paned.set_end_child(Some(&w));
                        }
                    }
                    return Some(true);
                }
                None
            }
        }
    }

    pub fn equalize(&self) {
        if let SplitNode::Branch { paned, first, second, horizontal } = self {
            let size = if *horizontal { paned.width() } else { paned.height() };
            if size > 0 {
                paned.set_position(size / 2);
            }
            first.equalize();
            second.equalize();
        }
    }

    pub fn resize_active(&self, target: &Rc<TerminalSession>, dir: SplitDir, amount: i32) {
        if let SplitNode::Branch { paned, first, second, horizontal } = self {
            let matches_axis = (*horizontal && matches!(dir, SplitDir::Left | SplitDir::Right))
                || (!*horizontal && matches!(dir, SplitDir::Up | SplitDir::Down));
            if matches_axis {
                let in_first = first.contains(target);
                let in_second = second.contains(target);
                if in_first || in_second {
                    let delta = match dir {
                        SplitDir::Right | SplitDir::Down => amount,
                        SplitDir::Left | SplitDir::Up => -amount,
                    };
                    paned.set_position((paned.position() + delta).max(60));
                    return;
                }
            }
            first.resize_active(target, dir, amount);
            second.resize_active(target, dir, amount);
        }
    }

    pub fn navigate(&self, active: &Rc<TerminalSession>, focus: SplitFocus) -> Option<Rc<TerminalSession>> {
        let mut sessions = Vec::new();
        self.collect_sessions(&mut sessions);
        if sessions.len() <= 1 {
            return None;
        }
        let idx = sessions.iter().position(|s| Rc::ptr_eq(s, active))?;
        match focus {
            SplitFocus::Previous => {
                let prev = (idx + sessions.len() - 1) % sessions.len();
                Some(Rc::clone(&sessions[prev]))
            }
            SplitFocus::Next => {
                let next = (idx + 1) % sessions.len();
                Some(Rc::clone(&sessions[next]))
            }
            SplitFocus::Left | SplitFocus::Right | SplitFocus::Up | SplitFocus::Down => {
                let root = self.widget();
                let active_bounds = active.widget.compute_bounds(&root)?;
                let ax = active_bounds.x() + active_bounds.width() * 0.5;
                let ay = active_bounds.y() + active_bounds.height() * 0.5;
                let mut best: Option<(f32, Rc<TerminalSession>)> = None;
                for s in &sessions {
                    if Rc::ptr_eq(s, active) {
                        continue;
                    }
                    let Some(b) = s.widget.compute_bounds(&root) else {
                        continue;
                    };
                    let cx = b.x() + b.width() * 0.5;
                    let cy = b.y() + b.height() * 0.5;
                    let dx = cx - ax;
                    let dy = cy - ay;
                    let valid = match focus {
                        SplitFocus::Left => dx < -4.0,
                        SplitFocus::Right => dx > 4.0,
                        SplitFocus::Up => dy < -4.0,
                        SplitFocus::Down => dy > 4.0,
                        _ => false,
                    };
                    if valid {
                        let dist = dx * dx + dy * dy;
                        if best.as_ref().is_none_or(|(bd, _)| dist < *bd) {
                            best = Some((dist, Rc::clone(s)));
                        }
                    }
                }
                best.map(|(_, s)| s).or_else(|| {
                    // Fallback wrap to adjacent session for smooth Ctrl+H/Ctrl+L switching
                    match focus {
                        SplitFocus::Left | SplitFocus::Up => {
                            let prev = (idx + sessions.len() - 1) % sessions.len();
                            Some(Rc::clone(&sessions[prev]))
                        }
                        SplitFocus::Right | SplitFocus::Down => {
                            let next = (idx + 1) % sessions.len();
                            Some(Rc::clone(&sessions[next]))
                        }
                        _ => None,
                    }
                })
            }
        }
    }
}

fn is_effectively_visible(widget: &gtk::Widget, stop_at: &gtk::Widget) -> bool {
    let mut cur = Some(widget.clone());
    while let Some(w) = cur {
        if !w.is_visible() {
            return false;
        }
        if &w == stop_at {
            return true;
        }
        cur = w.parent();
    }
    false
}

pub fn self_check_splits() -> Result<(), String> {
    use ringo_term_config::config::default_state_home;
    use ringo_term_config::{load_active_accent_bundle, Config};

    let mk = || {
        let cfg = Config::default();
        let pal = load_active_accent_bundle(&default_state_home(), Some("blue")).dark;
        TerminalSession::new(
            cfg,
            pal,
            0.5,
            None,
            Some(vec!["/bin/sh".into(), "-c".into(), "sleep 2".into()]),
            Rc::new(|_| {}),
            Rc::new(|| {}),
            Box::new(|_| {}),
            Box::new(|_| {}),
            Box::new(|_| {}),
        )
    };

    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let s1 = mk();
    let s2 = mk();
    let s3 = mk();

    let result = (|| -> Result<(), String> {
        let mut root = SplitNode::Leaf(Rc::clone(&s1));
        sync_container(&container, &root.widget());
        if s1.widget.parent().as_ref() != Some(container.upcast_ref::<gtk::Widget>()) {
            return Err("initial leaf not parented to container".into());
        }

        // 1. Root horizontal split (Right)
        if !root.split_leaf(&s1, SplitDir::Right, Rc::clone(&s2)) {
            return Err("root horizontal split failed".into());
        }
        sync_container(&container, &root.widget());
        let p1 = s1.widget.parent().ok_or("s1 lost parent after right split")?;
        let p2 = s2.widget.parent().ok_or("s2 lost parent after right split")?;
        if p1 != p2 {
            return Err("s1 and s2 do not share same horizontal Paned".into());
        }
        let outer_paned = p1
            .downcast::<gtk::Paned>()
            .map_err(|_| "parent of s1/s2 is not gtk::Paned")?;
        if outer_paned.orientation() != gtk::Orientation::Horizontal {
            return Err("outer split paned is not horizontal".into());
        }
        if outer_paned.start_child().as_ref() != Some(s1.widget.upcast_ref())
            || outer_paned.end_child().as_ref() != Some(s2.widget.upcast_ref())
        {
            return Err("outer paned children mismatch after right split".into());
        }

        // 2. Nested vertical split (Down on s2)
        if !root.split_leaf(&s2, SplitDir::Down, Rc::clone(&s3)) {
            return Err("nested vertical split failed".into());
        }
        sync_container(&container, &root.widget());
        let p2_v = s2.widget.parent().ok_or("s2 lost parent after down split")?;
        let p3_v = s3.widget.parent().ok_or("s3 lost parent after down split")?;
        if p2_v != p3_v {
            return Err("s2 and s3 do not share same vertical Paned".into());
        }
        let inner_paned = p2_v
            .downcast::<gtk::Paned>()
            .map_err(|_| "parent of s2/s3 is not gtk::Paned")?;
        if inner_paned.orientation() != gtk::Orientation::Vertical {
            return Err("inner split paned is not vertical".into());
        }
        if outer_paned.end_child().as_ref() != Some(inner_paned.upcast_ref()) {
            return Err("inner vertical paned not attached as outer paned end_child".into());
        }
        if s1.widget.parent().is_none() {
            return Err("s1 lost parent after nested split".into());
        }

        // 3. Zoom / unzoom without reparenting
        let c_widget: gtk::Widget = container.clone().upcast();
        root.set_zoom(Some(&s3));
        if !is_effectively_visible(s3.widget.upcast_ref(), &c_widget) {
            return Err("s3 not effectively visible when zoomed".into());
        }
        if is_effectively_visible(s1.widget.upcast_ref(), &c_widget)
            || is_effectively_visible(s2.widget.upcast_ref(), &c_widget)
        {
            return Err("non-zoomed panes still visible when s3 zoomed".into());
        }
        root.set_zoom(None);
        if !is_effectively_visible(s1.widget.upcast_ref(), &c_widget)
            || !is_effectively_visible(s2.widget.upcast_ref(), &c_widget)
            || !is_effectively_visible(s3.widget.upcast_ref(), &c_widget)
        {
            return Err("not all panes visible after unzoom".into());
        }

        // 4. Close nested leaf s3 -> s2 re-attached to outer paned end_child
        if root.remove_leaf(&s3) != Some(true) {
            return Err("remove_leaf(s3) returned unexpected result".into());
        }
        sync_container(&container, &root.widget());
        if outer_paned.end_child().as_ref() != Some(s2.widget.upcast_ref()) {
            return Err("s2 not re-attached as outer paned end_child after closing s3".into());
        }
        if s1.widget.parent().is_none() || s2.widget.parent().is_none() {
            return Err("s1 or s2 lost parent after closing s3".into());
        }

        // 5. Close s2 -> s1 re-attached directly to container
        if root.remove_leaf(&s2) != Some(true) {
            return Err("remove_leaf(s2) returned unexpected result".into());
        }
        sync_container(&container, &root.widget());
        if s1.widget.parent().as_ref() != Some(&c_widget) {
            return Err("s1 not re-attached to container after closing s2".into());
        }

        Ok(())
    })();

    s1.terminate();
    s2.terminate();
    s3.terminate();
    result
}
