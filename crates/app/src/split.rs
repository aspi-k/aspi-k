// SPDX-License-Identifier: AGPL-3.0-or-later

//! Splitting a tab into panes.
//!
//! A tab is a binary tree: leaves are panes (each with its own pty and emulator),
//! internal nodes split their area either side-by-side or stacked. Kept free of GPUI
//! and of pty state so the tree operations are unit-testable.

#![forbid(unsafe_code)]
// Wired into the app in the next PR (rendering, focus, split/close keys); until
// then only the tests construct it.
#![allow(dead_code)]

/// Which way a split divides its area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Side by side (columns).
    Horizontal,
    /// Stacked (rows).
    Vertical,
}

/// A node in the pane tree.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Leaf(usize),
    Split {
        direction: Direction,
        /// Fraction of the space given to the first child, in `0.0..=1.0`.
        ratio: f32,
        first: Box<Node>,
        second: Box<Node>,
    },
}

/// The panes of one tab.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitTree {
    root: Node,
    next_id: usize,
}

impl Default for SplitTree {
    fn default() -> Self {
        Self::new()
    }
}

impl SplitTree {
    /// A tree with a single pane, id 0.
    #[must_use]
    pub fn new() -> Self {
        Self {
            root: Node::Leaf(0),
            next_id: 1,
        }
    }

    /// Build a tree from a saved root node; `next_id` continues past the
    /// largest leaf id so later splits do not collide with restored panes.
    #[must_use]
    pub fn from_root(root: Node) -> Self {
        fn max_leaf(node: &Node, max: &mut usize) {
            match node {
                Node::Leaf(id) => *max = (*max).max(*id + 1),
                Node::Split { first, second, .. } => {
                    max_leaf(first, max);
                    max_leaf(second, max);
                }
            }
        }
        let mut next_id = 0;
        max_leaf(&root, &mut next_id);
        Self { root, next_id }
    }

    /// The root node.
    #[must_use]
    pub fn root(&self) -> &Node {
        &self.root
    }

    /// Split pane `target`, giving the new pane the second half. Returns the new
    /// pane's id, or `None` if `target` is not in the tree.
    pub fn split(&mut self, target: usize, direction: Direction) -> Option<usize> {
        let new_id = self.next_id;
        let mut inserted = false;
        if split_in(&mut self.root, target, direction, new_id) {
            inserted = true;
        }
        if inserted {
            self.next_id += 1;
            Some(new_id)
        } else {
            None
        }
    }

    /// Remove a pane. Its sibling takes over the parent's space. Removing the last
    /// pane leaves the tree empty of panes (`None`).
    pub fn remove(&mut self, id: usize) -> bool {
        if !self.contains(id) {
            return false;
        }
        if !remove_in(&mut self.root, id) {
            // The root itself was the leaf: there is no sibling to promote.
            self.root = Node::Leaf(usize::MAX);
        }
        true
    }

    /// Whether the tree has no panes left.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.leaves().is_empty()
    }

    /// Every pane id, left to right / top to bottom.
    #[must_use]
    pub fn leaves(&self) -> Vec<usize> {
        let mut out = Vec::new();
        collect_leaves(&self.root, &mut out);
        out
    }

    /// Number of panes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.leaves().len()
    }

    /// Whether `id` is in the tree.
    #[must_use]
    pub fn contains(&self, id: usize) -> bool {
        self.leaves().contains(&id)
    }

    /// The pane after (or before) `id` in visual order, wrapping around.
    #[must_use]
    pub fn neighbour(&self, id: usize, forward: bool) -> Option<usize> {
        let leaves = self.leaves();
        let index = leaves.iter().position(|&pane| pane == id)?;
        if leaves.len() < 2 {
            return None;
        }
        let next = if forward {
            (index + 1) % leaves.len()
        } else {
            (index + leaves.len() - 1) % leaves.len()
        };
        Some(leaves[next])
    }
}

fn split_in(node: &mut Node, target: usize, direction: Direction, new_id: usize) -> bool {
    match node {
        Node::Leaf(id) if *id == target => {
            let old = *id;
            *node = Node::Split {
                direction,
                ratio: 0.5,
                first: Box::new(Node::Leaf(old)),
                second: Box::new(Node::Leaf(new_id)),
            };
            true
        }
        Node::Leaf(_) => false,
        Node::Split { first, second, .. } => {
            split_in(first, target, direction, new_id)
                || split_in(second, target, direction, new_id)
        }
    }
}

fn remove_in(node: &mut Node, target: usize) -> bool {
    match node {
        Node::Leaf(_) => false,
        Node::Split {
            direction: _,
            ratio: _,
            first,
            second,
        } => {
            if matches!(**first, Node::Leaf(id) if id == target) {
                *node = (**second).clone();
                return true;
            }
            if matches!(**second, Node::Leaf(id) if id == target) {
                *node = (**first).clone();
                return true;
            }
            remove_in(first, target) || remove_in(second, target)
        }
    }
}

fn collect_leaves(node: &Node, out: &mut Vec<usize>) {
    match node {
        Node::Leaf(id) => {
            if *id != usize::MAX {
                out.push(*id);
            }
        }
        Node::Split { first, second, .. } => {
            collect_leaves(first, out);
            collect_leaves(second, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_tree_has_one_pane() {
        let tree = SplitTree::new();
        assert_eq!(tree.leaves(), vec![0]);
        assert_eq!(tree.len(), 1);
        assert!(!tree.is_empty());
    }

    #[test]
    fn split_adds_a_pane_and_keeps_order() {
        let mut tree = SplitTree::new();
        let new = tree.split(0, Direction::Horizontal).expect("pane 0 exists");
        assert_eq!(new, 1);
        assert_eq!(tree.leaves(), vec![0, 1]);
        match tree.root() {
            Node::Split {
                direction,
                first,
                second,
                ..
            } => {
                assert_eq!(*direction, Direction::Horizontal);
                assert_eq!(**first, Node::Leaf(0));
                assert_eq!(**second, Node::Leaf(1));
            }
            _ => panic!("root should be a split"),
        }
    }

    #[test]
    fn splitting_twice_builds_a_tree() {
        let mut tree = SplitTree::new();
        let a = tree.split(0, Direction::Horizontal).unwrap();
        let b = tree.split(a, Direction::Vertical).unwrap();
        assert_eq!(tree.leaves(), vec![0, a, b]);
    }

    #[test]
    fn splitting_an_unknown_pane_does_nothing() {
        let mut tree = SplitTree::new();
        assert!(tree.split(99, Direction::Vertical).is_none());
        assert_eq!(tree.len(), 1);
    }

    #[test]
    fn removing_a_pane_promotes_its_sibling() {
        let mut tree = SplitTree::new();
        let new = tree.split(0, Direction::Horizontal).unwrap();
        assert!(tree.remove(new));
        assert_eq!(tree.leaves(), vec![0]);
        assert!(matches!(tree.root(), Node::Leaf(0)));
    }

    #[test]
    fn removing_the_last_pane_leaves_an_empty_tree() {
        let mut tree = SplitTree::new();
        assert!(tree.remove(0));
        assert!(tree.is_empty());
        assert_eq!(tree.len(), 0);
    }

    #[test]
    fn removing_an_unknown_pane_reports_false() {
        let mut tree = SplitTree::new();
        assert!(!tree.remove(42));
    }

    #[test]
    fn neighbour_cycles_in_visual_order() {
        let mut tree = SplitTree::new();
        let a = tree.split(0, Direction::Horizontal).unwrap();
        let b = tree.split(a, Direction::Vertical).unwrap();
        assert_eq!(tree.neighbour(0, true), Some(a));
        assert_eq!(tree.neighbour(a, true), Some(b));
        assert_eq!(tree.neighbour(b, true), Some(0));
        assert_eq!(tree.neighbour(0, false), Some(b));
    }

    #[test]
    fn a_single_pane_has_no_neighbour() {
        let tree = SplitTree::new();
        assert_eq!(tree.neighbour(0, true), None);
    }
}
