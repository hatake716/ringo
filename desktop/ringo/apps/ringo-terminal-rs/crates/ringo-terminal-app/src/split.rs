//! Recursive binary split tree built with `gtk::Paned` for Ghostty-style splits.

use std::rc::Rc;

use gtk::prelude::*;
use ringo_term_config::{SplitDir, SplitFocus};

use crate::surface::TerminalSession;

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
                let paned = gtk::Paned::new(if horizontal {
                    gtk::Orientation::Horizontal
                } else {
                    gtk::Orientation::Vertical
                });
                paned.set_hexpand(true);
                paned.set_vexpand(true);
                paned.set_wide_handle(false);

                let (first_node, second_node) = if new_first {
                    (SplitNode::Leaf(new_session), SplitNode::Leaf(old))
                } else {
                    (SplitNode::Leaf(old), SplitNode::Leaf(new_session))
                };
                paned.set_start_child(Some(&first_node.widget()));
                paned.set_end_child(Some(&second_node.widget()));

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
                    paned.set_start_child(Some(&first.widget()));
                    true
                } else if second.split_leaf(target, dir, new_session) {
                    paned.set_end_child(Some(&second.widget()));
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
                let mut f_list = Vec::new();
                first.collect_sessions(&mut f_list);
                let mut s_list = Vec::new();
                second.collect_sessions(&mut s_list);
                let in_first = f_list.iter().any(|s| Rc::ptr_eq(s, target));
                let in_second = s_list.iter().any(|s| Rc::ptr_eq(s, target));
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
