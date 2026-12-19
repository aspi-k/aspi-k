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

/// Built-in tiling arrangements for the panes of a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutPreset {
    /// All panes side by side in equal columns.
    Columns,
    /// All panes stacked in equal rows.
    Rows,
    /// Grid with two columns (last row may hold one pane).
    GridTwoColumns,
    /// First pane takes 60% on the left; remaining panes stack on the right.
    MainStack,
}

impl LayoutPreset {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Columns => "Columns",
            Self::Rows => "Rows",
            Self::GridTwoColumns => "2-column grid",
            Self::MainStack => "Main + stack",
        }
    }

    #[must_use]
    pub fn all() -> [Self; 4] {
        [
            Self::Columns,
            Self::Rows,
            Self::GridTwoColumns,
            Self::MainStack,
        ]
    }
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
            // Keep panes split the same way equal in size: splitting down twice
            // gives thirds rather than 50/25/25.
            rebalance(&mut self.root, direction);
            Some(new_id)
        } else {
            None
        }
    }

    /// Set the ratio of the split reached by `path` (false = first child, true =
    /// second). Clamped to 8%..92% so a pane can never vanish. Returns false if
    /// the path does not lead to a split.
    pub fn set_ratio(&mut self, path: &[bool], ratio: f32) -> bool {
        let mut node = &mut self.root;
        for &go_second in path {
            match node {
                Node::Split { first, second, .. } => {
                    node = if go_second { second } else { first };
                }
                Node::Leaf(_) => return false,
            }
        }
        match node {
            Node::Split { ratio: slot, .. } => {
                *slot = ratio.clamp(0.08, 0.92);
                true
            }
            Node::Leaf(_) => false,
        }
    }

    /// Every leaf below the split reached by `path`, in visual order. Returns
    /// `None` if the path does not lead to a split.
    #[must_use]
    pub fn leaves_under(&self, path: &[bool]) -> Option<Vec<usize>> {
        let mut node = &self.root;
        for &go_second in path {
            match node {
                Node::Split { first, second, .. } => {
                    node = if go_second { second } else { first };
                }
                Node::Leaf(_) => return None,
            }
        }
        if matches!(node, Node::Leaf(_)) {
            return None;
        }
        let mut out = Vec::new();
        collect_leaves(node, &mut out);
        Some(out)
    }

    /// The first leaf below the node reached by `path`, for geometry lookups.
    #[must_use]
    pub fn leaf_under(&self, path: &[bool]) -> Option<usize> {
        let mut node = &self.root;
        for &go_second in path {
            match node {
                Node::Split { first, second, .. } => {
                    node = if go_second { second } else { first };
                }
                Node::Leaf(_) => return None,
            }
        }
        fn first_leaf(node: &Node) -> usize {
            match node {
                Node::Leaf(id) => *id,
                Node::Split { first, .. } => first_leaf(first),
            }
        }
        Some(first_leaf(node))
    }

    /// Remove a pane. Its sibling takes over the parent's space. Removing the last
    /// pane leaves the tree empty of panes (`None`).
    pub fn remove(&mut self, id: usize) -> bool {
        if !self.contains(id) {
            return false;
        }
        let direction = direction_to(&self.root, id);
        if !remove_in(&mut self.root, id) {
            // The root itself was the leaf: there is no sibling to promote.
            self.root = Node::Leaf(usize::MAX);
        } else if let Some(direction) = direction {
            // Closing one of three equal panes should leave two equal panes,
            // not one old third and one old two-thirds.
            rebalance(&mut self.root, direction);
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

    /// Re-arrange all existing panes according to a built-in preset, keeping
    /// their ids/content and visual order. Returns false when there are no
    /// panes (or `MainStack` with a single pane, which needs two).
    pub fn arrange(&mut self, preset: LayoutPreset) -> bool {
        let leaves = self.leaves();
        if leaves.is_empty() || (preset == LayoutPreset::MainStack && leaves.len() < 2) {
            return false;
        }
        self.root = build_preset(preset, &leaves);
        true
    }

    /// Whether `id` is in the tree.
    #[must_use]
    pub fn contains(&self, id: usize) -> bool {
        self.leaves().contains(&id)
    }

    /// Toggle Horizontal<->Vertical on the innermost split that parents `target`.
    pub fn rotate_parent(&mut self, target: usize) -> bool {
        fn rotate_in(node: &mut Node, target: usize) -> bool {
            match node {
                Node::Leaf(_) => false,
                Node::Split {
                    direction,
                    first,
                    second,
                    ..
                } => {
                    if rotate_in(first, target) {
                        return true;
                    }
                    if rotate_in(second, target) {
                        return true;
                    }
                    if contains_in(first, target) || contains_in(second, target) {
                        *direction = match direction {
                            Direction::Horizontal => Direction::Vertical,
                            Direction::Vertical => Direction::Horizontal,
                        };
                        return true;
                    }
                    false
                }
            }
        }
        rotate_in(&mut self.root, target)
    }

    /// Grow (`delta > 0`) or shrink (`delta < 0`) the focused pane by adjusting
    /// its innermost parent split's ratio, clamped to 8%..92%.
    pub fn resize_pane(&mut self, target: usize, delta: f32) -> bool {
        fn resize_in(node: &mut Node, target: usize, delta: f32) -> bool {
            match node {
                Node::Leaf(_) => false,
                Node::Split {
                    ratio,
                    first,
                    second,
                    ..
                } => {
                    if resize_in(first, target, delta) {
                        return true;
                    }
                    if resize_in(second, target, delta) {
                        return true;
                    }
                    if contains_in(first, target) {
                        *ratio = (*ratio + delta).clamp(0.08, 0.92);
                        return true;
                    }
                    if contains_in(second, target) {
                        *ratio = (*ratio - delta).clamp(0.08, 0.92);
                        return true;
                    }
                    false
                }
            }
        }
        resize_in(&mut self.root, target, delta)
    }

    /// Swap the visual positions of panes `a` and `b`, keeping their ids and
    /// contents intact. Returns false if either id is missing or they are equal.
    pub fn swap_leaves(&mut self, a: usize, b: usize) -> bool {
        if a == b || !self.contains(a) || !self.contains(b) {
            return false;
        }
        swap_in(&mut self.root, a, b);
        true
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

fn swap_in(node: &mut Node, a: usize, b: usize) {
    match node {
        Node::Leaf(id) => {
            if *id == a {
                *id = b;
            } else if *id == b {
                *id = a;
            }
        }
        Node::Split { first, second, .. } => {
            swap_in(first, a, b);
            swap_in(second, a, b);
        }
    }
}

/// Direction of the split that directly parents `target` (innermost one).
fn direction_to(node: &Node, target: usize) -> Option<Direction> {
    match node {
        Node::Leaf(_) => None,
        Node::Split {
            direction,
            first,
            second,
            ..
        } => {
            if let Some(inner) = direction_to(first, target) {
                return Some(inner);
            }
            if let Some(inner) = direction_to(second, target) {
                return Some(inner);
            }
            if contains_in(first, target) || contains_in(second, target) {
                return Some(*direction);
            }
            None
        }
    }
}

fn contains_in(node: &Node, target: usize) -> bool {
    match node {
        Node::Leaf(id) => *id == target,
        Node::Split { first, second, .. } => {
            contains_in(first, target) || contains_in(second, target)
        }
    }
}

/// Equalise the ratios of every split matching `direction` in the subtree: a
/// same-direction child counts by its units, another-direction subtree counts
/// as one band. Returns this subtree's units for the parent.
fn rebalance(node: &mut Node, direction: Direction) -> usize {
    match node {
        Node::Leaf(_) => 1,
        Node::Split {
            direction: here,
            ratio,
            first,
            second,
        } => {
            let a = rebalance(first, direction);
            let b = rebalance(second, direction);
            if *here == direction {
                *ratio = a as f32 / (a + b) as f32;
                a + b
            } else {
                1
            }
        }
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

fn equal_split_node(leaves: &[usize], direction: Direction) -> Node {
    if leaves.len() == 1 {
        return Node::Leaf(leaves[0]);
    }
    let mid = leaves.len() / 2;
    let left = &leaves[..mid];
    let right = &leaves[mid..];
    Node::Split {
        direction,
        ratio: left.len() as f32 / leaves.len() as f32,
        first: Box::new(equal_split_node(left, direction)),
        second: Box::new(equal_split_node(right, direction)),
    }
}

fn grid_rows(leaves: &[usize]) -> Vec<Node> {
    leaves
        .chunks(2)
        .map(|chunk| {
            if chunk.len() == 1 {
                Node::Leaf(chunk[0])
            } else {
                Node::Split {
                    direction: Direction::Horizontal,
                    ratio: 0.5,
                    first: Box::new(Node::Leaf(chunk[0])),
                    second: Box::new(Node::Leaf(chunk[1])),
                }
            }
        })
        .collect()
}

fn stack_rows(rows: &[Node]) -> Node {
    if rows.len() == 1 {
        return rows[0].clone();
    }
    let mid = rows.len() / 2;
    Node::Split {
        direction: Direction::Vertical,
        ratio: mid as f32 / rows.len() as f32,
        first: Box::new(stack_rows(&rows[..mid])),
        second: Box::new(stack_rows(&rows[mid..])),
    }
}

fn build_preset(preset: LayoutPreset, leaves: &[usize]) -> Node {
    match preset {
        LayoutPreset::Columns => equal_split_node(leaves, Direction::Horizontal),
        LayoutPreset::Rows => equal_split_node(leaves, Direction::Vertical),
        LayoutPreset::GridTwoColumns => {
            let rows = grid_rows(leaves);
            stack_rows(&rows)
        }
        LayoutPreset::MainStack => {
            let (main, rest) = leaves.split_first().expect("non-empty leaves");
            if rest.len() == 1 {
                Node::Split {
                    direction: Direction::Horizontal,
                    ratio: 0.6,
                    first: Box::new(Node::Leaf(*main)),
                    second: Box::new(Node::Leaf(rest[0])),
                }
            } else {
                Node::Split {
                    direction: Direction::Horizontal,
                    ratio: 0.6,
                    first: Box::new(Node::Leaf(*main)),
                    second: Box::new(equal_split_node(rest, Direction::Vertical)),
                }
            }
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

#[cfg(test)]
mod equal_split_tests {
    use super::*;

    fn shares(node: &Node, size: f32, out: &mut Vec<(usize, f32)>) {
        match node {
            Node::Leaf(id) => out.push((*id, size)),
            Node::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                let _ = direction;
                shares(first, size * ratio, out);
                shares(second, size * (1.0 - ratio), out);
            }
        }
    }

    #[test]
    fn repeated_splits_in_one_direction_give_equal_panes() {
        let mut tree = SplitTree::new();
        assert_eq!(tree.split(0, Direction::Vertical), Some(1));
        assert_eq!(tree.split(1, Direction::Vertical), Some(2));
        let mut got = Vec::new();
        shares(tree.root(), 1.0, &mut got);
        got.sort_by_key(|(id, _)| *id);
        assert_eq!(got.len(), 3);
        for (_, size) in &got {
            assert!((*size - 1.0 / 3.0).abs() < 1e-5, "unequal: {got:?}");
        }
    }

    #[test]
    fn horizontal_split_does_not_disturb_vertical_bands() {
        let mut tree = SplitTree::new();
        tree.split(0, Direction::Vertical);
        tree.split(1, Direction::Vertical);
        tree.split(0, Direction::Horizontal);
        // Vertical bands: pane 0 (now split horizontally) still gets 1/3.
        let mut got = Vec::new();
        shares(tree.root(), 1.0, &mut got);
        let row: Vec<_> = got.iter().filter(|(id, _)| *id == 0 || *id == 3).collect();
        let sum: f32 = row.iter().map(|(_, s)| *s).sum();
        assert!((sum - 1.0 / 3.0).abs() < 1e-5, "band is {sum}");
    }

    #[test]
    fn leaves_under_collects_subtree_in_order() {
        let mut tree = SplitTree::new();
        let one = tree.split(0, Direction::Horizontal).unwrap();
        let two = tree.split(one, Direction::Horizontal).unwrap();
        assert_eq!(tree.leaves_under(&[]), Some(vec![0, one, two]));
        assert_eq!(tree.leaves_under(&[true]), Some(vec![one, two]));
        assert_eq!(tree.leaves_under(&[false]), None);
        assert_eq!(tree.leaves_under(&[true, true]), None);
    }

    #[test]
    fn set_ratio_walks_paths_and_clamps() {
        let mut tree = SplitTree::new();
        tree.split(0, Direction::Vertical);
        tree.split(1, Direction::Vertical);
        assert!(tree.set_ratio(&[], 0.4));
        assert!(tree.set_ratio(&[true], 0.99));
        if let Node::Split { ratio, second, .. } = tree.root() {
            assert!((ratio - 0.4).abs() < 1e-6);
            if let Node::Split { ratio, .. } = second.as_ref() {
                assert!((ratio - 0.92).abs() < 1e-6);
            } else {
                panic!("expected nested split");
            }
        }
        assert!(!tree.set_ratio(&[true, false], 0.5)); // leaf path, not a split
        assert!(tree.leaf_under(&[true]).is_some());
    }
}

#[cfg(test)]
mod rebalance_on_close_tests {
    use super::*;

    fn shares(node: &Node, size: f32, out: &mut Vec<(usize, f32)>) {
        match node {
            Node::Leaf(id) => out.push((*id, size)),
            Node::Split {
                ratio,
                first,
                second,
                ..
            } => {
                shares(first, size * ratio, out);
                shares(second, size * (1.0 - ratio), out);
            }
        }
    }

    #[test]
    fn closing_from_three_vertical_leaves_two_equal_heights() {
        let mut tree = SplitTree::new();
        tree.split(0, Direction::Vertical);
        tree.split(1, Direction::Vertical);
        assert!(tree.remove(1));
        let mut got = Vec::new();
        shares(tree.root(), 1.0, &mut got);
        got.sort_by_key(|(id, _)| *id);
        assert_eq!(got.len(), 2);
        for (_, size) in &got {
            assert!((*size - 0.5).abs() < 1e-5, "unequal after close: {got:?}");
        }
    }

    #[test]
    fn closing_from_three_horizontal_leaves_two_equal_widths() {
        let mut tree = SplitTree::new();
        tree.split(0, Direction::Horizontal);
        tree.split(1, Direction::Horizontal);
        assert!(tree.remove(0));
        let mut got = Vec::new();
        shares(tree.root(), 1.0, &mut got);
        got.sort_by_key(|(id, _)| *id);
        assert_eq!(got.len(), 2);
        for (_, size) in &got {
            assert!((*size - 0.5).abs() < 1e-5, "unequal after close: {got:?}");
        }
    }

    #[test]
    fn closing_middle_of_four_vertical_leaves_stays_equal() {
        let mut tree = SplitTree::new();
        tree.split(0, Direction::Vertical);
        tree.split(1, Direction::Vertical);
        tree.split(2, Direction::Vertical);
        assert!(tree.remove(2));
        let mut got = Vec::new();
        shares(tree.root(), 1.0, &mut got);
        got.sort_by_key(|(id, _)| *id);
        assert_eq!(got.len(), 3);
        for (_, size) in &got {
            assert!(
                (*size - 1.0 / 3.0).abs() < 1e-5,
                "unequal after close: {got:?}"
            );
        }
    }
}

#[cfg(test)]
mod swap_tests {
    use super::*;

    #[test]
    fn swap_leaves_swaps_visual_order_and_rejects_unknown() {
        let mut tree = SplitTree::new();
        let one = tree.split(0, Direction::Horizontal).unwrap();
        let two = tree.split(one, Direction::Horizontal).unwrap();
        assert_eq!(tree.leaves(), vec![0, one, two]);
        assert!(tree.swap_leaves(0, two));
        assert_eq!(tree.leaves(), vec![two, one, 0]);
        assert!(!tree.swap_leaves(0, 99));
        assert!(!tree.swap_leaves(one, one));
    }
}

#[cfg(test)]
mod layout_action_tests {
    use super::*;

    #[test]
    fn rotate_parent_toggles_innermost_split_only() {
        let mut tree = SplitTree::new();
        let one = tree.split(0, Direction::Horizontal).unwrap();
        let two = tree.split(one, Direction::Vertical).unwrap();
        assert!(tree.rotate_parent(two));
        // Parent of `two` was the vertical split under `one`; now horizontal.
        assert!(tree.rotate_parent(two));
        assert!(tree.rotate_parent(0));
        let one_pane = SplitTree::new();
        assert!(!one_pane.clone().rotate_parent(0));
    }

    #[test]
    fn resize_pane_grows_and_clamps() {
        let mut tree = SplitTree::new();
        let one = tree.split(0, Direction::Horizontal).unwrap();
        assert!(tree.resize_pane(0, 0.1));
        let Node::Split { ratio, .. } = tree.root() else {
            panic!("expected split")
        };
        assert!((ratio - 0.6).abs() < 1e-6);
        assert!(tree.resize_pane(one, 0.1));
        let Node::Split { ratio, .. } = tree.root() else {
            panic!("expected split")
        };
        assert!((ratio - 0.5).abs() < 1e-6);
        for _ in 0..20 {
            tree.resize_pane(0, 0.5);
        }
        let Node::Split { ratio, .. } = tree.root() else {
            panic!("expected split")
        };
        assert!((ratio - 0.92).abs() < 1e-6);
    }
}

#[cfg(test)]
mod layout_preset_tests {
    use super::*;

    fn shares(node: &Node, size: f32, out: &mut Vec<(usize, f32)>) {
        match node {
            Node::Leaf(id) => out.push((*id, size)),
            Node::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                let horizontal = *direction == Direction::Horizontal;
                let _ = horizontal;
                shares(first, size * ratio, out);
                shares(second, size * (1.0 - ratio), out);
            }
        }
    }

    fn tree_with(n: usize) -> SplitTree {
        let leaves: Vec<usize> = (0..n).collect();
        let root = equal_split_node(&leaves, Direction::Horizontal);
        SplitTree::from_root(root)
    }

    #[test]
    fn columns_and_rows_arrange_equal_panes() {
        let mut tree = tree_with(3);
        assert!(tree.arrange(LayoutPreset::Columns));
        assert_eq!(tree.leaves(), vec![0, 1, 2]);
        let mut out = Vec::new();
        shares(tree.root(), 1.0, &mut out);
        assert_eq!(out.len(), 3);
        for (_, share) in out {
            assert!((share - 1.0 / 3.0).abs() < 0.01);
        }
        assert!(tree.arrange(LayoutPreset::Rows));
        match tree.root() {
            Node::Split { direction, .. } => assert_eq!(*direction, Direction::Vertical),
            _ => panic!("rows should be a vertical split"),
        }
    }

    #[test]
    fn grid_two_columns_and_main_stack_keep_order() {
        let mut tree = tree_with(5);
        assert!(tree.arrange(LayoutPreset::GridTwoColumns));
        assert_eq!(tree.leaves(), vec![0, 1, 2, 3, 4]);
        let mut widths = Vec::new();
        fn collect_widths(node: &Node, width: f32, out: &mut Vec<(usize, f32)>) {
            match node {
                Node::Leaf(id) => out.push((*id, width)),
                Node::Split {
                    direction: Direction::Horizontal,
                    ratio,
                    first,
                    second,
                } => {
                    collect_widths(first, width * ratio, out);
                    collect_widths(second, width * (1.0 - ratio), out);
                }
                Node::Split {
                    direction: Direction::Vertical,
                    first,
                    second,
                    ..
                } => {
                    collect_widths(first, width, out);
                    collect_widths(second, width, out);
                }
            }
        }
        collect_widths(tree.root(), 1.0, &mut widths);
        // Full rows have two half-width panes; a single-pane last row spans full width.
        for (id, width) in &widths {
            let expected = if *id == 4 { 1.0 } else { 0.5 };
            assert!((width - expected).abs() < 0.01, "id {id} width {width}");
        }

        let mut stack = tree_with(3);
        assert!(stack.arrange(LayoutPreset::MainStack));
        let mut plain = Vec::new();
        shares(stack.root(), 1.0, &mut plain);
        // Leaf widths: main 0.6, two stack panes 0.2 each (total share includes
        // vertical shares, so only check returned count/order here).
        assert_eq!(stack.leaves(), vec![0, 1, 2]);
        assert_eq!(plain.len(), 3);
        assert!(matches!(
            stack.root(),
            Node::Split {
                direction: Direction::Horizontal,
                ratio,
                ..
            } if (ratio - 0.6).abs() < 0.001
        ));

        let mut single = tree_with(1);
        assert!(!single.arrange(LayoutPreset::MainStack));
        assert_eq!(LayoutPreset::all().len(), 4);
    }
}
