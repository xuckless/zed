//! An item's place in its set, from ARIA's terms (`aria_position_in_set`, `aria_size_of_set`) into AccessKit's.
//!
//! ARIA numbers an item from 1 and puts the set's size on every item (`aria-posinset`, `aria-setsize`); AccessKit
//! numbers it from 0 and reads the size from the item's container (`Node::size_of_set_from_container`, which every
//! adapter uses: UIA's PositionInSet / SizeOfSet, AT-SPI's posinset / setsize). Taken as given, "1 of 3" read as
//! "2 of nothing", and the item's children were each "of 3".

use super::A11yNodeBuilder;

impl A11yNodeBuilder {
    /// Moves an item's set size to its container (the node on top of the stack) unless the container has its own.
    /// An item is a node with a position in its set. Called on every node as it is added.
    pub(super) fn lift_set_size(&mut self, node: &mut accesskit::Node) {
        if node.position_in_set().is_none() {
            return;
        }
        let Some(size) = node.size_of_set() else {
            return;
        };
        node.clear_size_of_set();
        if let Some(container) = self.nodes_stack.last_mut()
            && container.size_of_set().is_none()
        {
            container.set_size_of_set(size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ROOT_NODE_ID;
    use super::*;
    use accesskit::{NodeId, Role};

    fn node(role: Role, position: Option<usize>, size: Option<usize>) -> accesskit::Node {
        let mut node = accesskit::Node::new(role);
        if let Some(position) = position {
            node.set_position_in_set(position);
        }
        if let Some(size) = size {
            node.set_size_of_set(size);
        }
        node
    }

    // name, the container's own size, the item's (position, size), whether the item is a leaf
    // → the container's size and the item's (position, size) in the tree. To add a case, add a row.
    #[test]
    fn set_size_moves_to_the_container() {
        type Row = (&'static str, Option<usize>, (Option<usize>, Option<usize>), bool, Option<usize>, (Option<usize>, Option<usize>));
        let rows: [Row; 5] = [
            ("item with position and size", None, (Some(0), Some(3)), false, Some(3), (Some(0), None)),
            ("leaf item with position and size", None, (Some(2), Some(3)), true, Some(3), (Some(2), None)),
            ("container's own size wins", Some(5), (Some(0), Some(3)), false, Some(5), (Some(0), None)),
            ("size without a position stays (a container)", None, (None, Some(3)), false, None, (None, Some(3))),
            ("position without a size", None, (Some(1), None), false, None, (Some(1), None)),
        ];
        for (name, container_size, (position, size), leaf, want_container, want_item) in rows {
            let mut builder = A11yNodeBuilder::new();
            builder.begin_frame(None);
            let (container, item) = (NodeId(1), NodeId(2));
            assert!(builder.push(container, node(Role::List, None, container_size)), "{name}");
            let item_node = node(Role::ListItem, position, size);
            if leaf {
                assert!(builder.push_leaf(item, item_node), "{name}");
            } else {
                assert!(builder.push(item, item_node), "{name}");
                builder.pop();
            }
            builder.pop();
            let update = builder.finalize();
            let find = |id| &update.nodes.iter().find(|(node_id, _)| *node_id == id).expect("pushed above").1;
            assert_eq!(find(container).size_of_set(), want_container, "{name}: container");
            assert_eq!((find(item).position_in_set(), find(item).size_of_set()), want_item, "{name}: item");
            assert_eq!(find(ROOT_NODE_ID).size_of_set(), None, "{name}: root");
        }
    }
}
