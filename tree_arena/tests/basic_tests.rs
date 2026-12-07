// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Tests for the [`TreeArena`].

use tree_arena::*;

#[test]
fn arena_insertions() {
    let mut tree: TreeArena<char> = TreeArena::new();
    let mut roots = tree.roots_mut();

    // <empty>

    roots.insert(1_u64, 'a');
    roots.insert(2_u64, 'b');
    assert!(roots.item(1_u64).is_some());

    // >-- 1(a)
    //
    // >-- 2(b)

    let mut child_1 = roots.item_mut(1_u64).unwrap();
    child_1.children.insert(3_u64, 'c');
    assert!(child_1.children.item(3_u64).is_some());

    // >-- 1(a) -- 3(c)
    //
    // >-- 2(b)

    let mut child_3 = child_1.children.item_mut(3_u64).unwrap();
    child_3.children.insert(4_u64, 'd');

    // >-- 1(a) -- 3(c) -- 4(d)
    //
    // >-- 2(b)

    let child_2 = tree.find(2_u64).expect("No child 2 found");
    let child_4 = child_2.children.find(4_u64);
    assert!(
        child_4.is_none(),
        "Child 4 should not be descended from Child 2"
    );
}

#[test]
fn arena_item_removal() {
    let mut tree: TreeArena<char> = TreeArena::new();
    let mut roots = tree.roots_mut();

    // <empty>

    roots.insert(1_u64, 'a');
    roots.insert(2_u64, 'b');

    // >-- 1(a)
    //
    // >-- 2(b)

    let mut child_1 = roots.item_mut(1_u64).unwrap();
    let child_1_item = child_1.item;
    let mut child_3 = child_1.children.insert(3_u64, 'c');

    // >-- 1(a) -- 3(c)
    //
    // >-- 2(b)

    child_3.children.insert(4_u64, 'd');

    // >-- 1(a) -- 3(c) -- 4(d)
    //
    // >-- 2(b)

    let child_3_removed = child_1.children.remove(3_u64).expect("No child 3 found");
    assert_eq!(child_3_removed, 'c', "Expect removal of node 3");

    // Force a realloc to surface potential UAFs.
    child_1.children.realloc_inner_storage();

    // >-- 1(a)
    //
    // >-- 2(b)

    // Check that the borrow of child_1.item is still valid.
    *child_1_item = 'X';

    assert!(child_1.children.find(3_u64).is_none());
    assert!(child_1.children.remove(3_u64).is_none());

    assert!(tree.find(4_u64).is_none());
}

#[test]
#[should_panic(expected = "Key already present")]
fn arena_duplicate_insertion() {
    let mut tree: TreeArena<char> = TreeArena::new();
    let mut roots = tree.roots_mut();
    roots.insert(1_u64, 'a');
    roots.insert(1_u64, 'b');
}

#[test]
fn arena_mutate_parent_and_child_at_once() {
    let mut tree: TreeArena<char> = TreeArena::new();
    let mut roots = tree.roots_mut();

    let mut node_1 = roots.insert(1_u64, 'a');
    let mut node_2 = node_1.children.insert(2_u64, 'b');

    // >-- 1(a) -- 2(b)

    // Force a realloc to surface potential UAFs.
    node_2.children.realloc_inner_storage();

    let node_1_item = node_1.item;
    let node_2_item = node_2.item;
    *node_1_item = 'c';
    *node_2_item = 'd';
    *node_1_item = 'e';
    *node_2_item = 'f';
    assert_eq!(*node_1_item, 'e');
    assert_eq!(*node_2_item, 'f');
}

#[test]
fn mem_swap() {
    let mut tree_p: TreeArena<char> = TreeArena::new();
    let mut roots_p = tree_p.roots_mut();

    let mut source_root = roots_p.insert(1_u64, 'a');
    source_root.children.insert(2_u64, 'b');
    let mut source_branch = source_root.children.insert(3_u64, 'c');
    source_branch.children.insert(4_u64, 'd');

    // P: >-- 1(a) -- 2(b)
    //             |
    //             |- 3(c) -- 4(d)

    let mut tree_q: TreeArena<char> = TreeArena::new();
    let mut roots_q = tree_q.roots_mut();

    let mut destination_root = roots_q.insert(4_u64, 'e');
    destination_root.children.insert(3_u64, 'f');
    let mut destination_branch = destination_root.children.insert(2_u64, 'g');
    destination_branch.children.insert(1_u64, 'h');

    // Q: >-- 4(e) -- 3(f)
    //             |
    //             |- 2(g)

    std::mem::swap(&mut source_root.children, &mut destination_root.children);

    // The specifics that follow don't matter too much.
    // We mostly want to ensure this doesn't crash and MIRI doesn't detect
    // undefined behavior.

    // The source_root handle we've thus created still has the value 'a',
    // and keeps its own id while gaining access to the children of node Q4.
    assert_eq!(source_root.id(), 1_u64);
    assert_eq!(source_root.item, &'a');
    assert_eq!(source_root.children.item(2_u64).unwrap().item, &'g',);
}

#[test]
fn root_ids() {
    let mut arena = TreeArena::new();
    arena.roots_mut().insert(3_u64, '0');
    arena.roots_mut().insert(4_u64, '0');
    arena.roots_mut().insert(5_u64, '0');
    assert_eq!(sorted(arena.root_ids()), vec![3, 4, 5]);
}

#[test]
fn child_ids() {
    let mut arena = TreeArena::new();
    #[rustfmt::skip]
    add_tree(
        &mut arena,
        Node(0, '0', vec![
            Node(1, '1', vec![
                Node(3, '3', vec![]),
            ]),
            Node(2, '2', vec![]),
        ]),
    );
    assert_eq!(sorted(arena.find(0_u64).unwrap().child_ids()), vec![1, 2]);
    assert_eq!(sorted(arena.find(2_u64).unwrap().child_ids()), vec![]);
    assert_eq!(sorted(arena.find(3_u64).unwrap().child_ids()), vec![]);
}

#[test]
fn reparent_node_simple() {
    let mut arena = TreeArena::new();
    #[rustfmt::skip]
    add_tree(
        &mut arena,
        Node(0, '0', vec![
            Node(1, '1', vec![
                Node(3, '3' ,vec![]),
            ]),
            Node(2, '2', vec![]),
        ]),
    );
    // A simple scenario where the to-be-reparented node has
    // no children and the new parent also has no children.
    arena.reparent(3_u64, 2_u64).expect("valid reparenting");

    #[rustfmt::skip]
    assert_eq!(to_nodes(&arena).expect("all indexed nodes must exist"), vec![
        Node(0, '0', vec![
            Node(1, '1', vec![]),
            Node(2, '2', vec![
                Node(3, '3' ,vec![]),
            ]),
        ]),
    ]);
}

#[test]
fn reparent_node_with_children() {
    let mut arena = TreeArena::new();
    #[rustfmt::skip]
    add_tree(
        &mut arena,
        Node(0, '0', vec![
            Node(1, '1', vec![ // <-- to be reparented
                Node(3, '3' ,vec![]),
                Node(4, '4' ,vec![
                    Node(7, '7' ,vec![]),
                ]),
                Node(5, '5' ,vec![]),
            ]),
            Node(2, '2', vec![
                Node(6, '6' ,vec![]),
            ]),
        ]),
    );
    arena.reparent(1_u64, 2_u64).expect("valid reparenting");

    #[rustfmt::skip]
    assert_eq!(to_nodes(&arena).expect("all indexed nodes must exist"), vec![
        Node(0, '0', vec![
            Node(2, '2', vec![
                Node(1, '1', vec![
                    Node(3, '3' ,vec![]),
                    Node(4, '4' ,vec![
                        Node(7, '7' ,vec![]),
                    ]),
                    Node(5, '5' ,vec![]),
                ]),
                Node(6, '6' ,vec![]),
            ]),
        ]),
    ]);
}

#[test]
fn reparent_node_to_great_grandparent() {
    let mut arena = TreeArena::new();
    #[rustfmt::skip]
    add_tree(
        &mut arena,
        Node(0, '0', vec![
            Node(1, '1', vec![
                Node(2, '2' ,vec![
                    Node(3, '3' ,vec![]), // <-- to be reparented
                ]),
            ]),
        ]),
    );
    arena.reparent(3_u64, 0_u64).expect("valid reparenting");

    #[rustfmt::skip]
    assert_eq!(to_nodes(&arena).expect("all indexed nodes must exist"), vec![
        Node(0, '0', vec![
            Node(1, '1', vec![
                Node(2, '2' ,vec![]),
            ]),
            Node(3, '3' ,vec![]),
        ]),
    ]);
}

#[test]
fn reparent_node_to_parent() {
    let mut arena = TreeArena::new();
    #[rustfmt::skip]
    add_tree(
        &mut arena,
        Node(0, '0', vec![
            Node(1, '1', vec![]),
        ]),
    );
    arena.reparent(1_u64, 0_u64).expect("valid reparenting");

    #[rustfmt::skip]
    assert_eq!(to_nodes(&arena).expect("all indexed nodes must exist"), vec![
        // Nothing changed.
        Node(0, '0', vec![
            Node(1, '1', vec![]),
        ]),
    ]);
}

#[test]
fn reparent_between_roots() {
    let mut arena = TreeArena::new();
    #[rustfmt::skip]
    add_tree(
        &mut arena,
        Node(0, '0', vec![
            Node(2, '2', vec![]),
        ]),
    );
    add_tree(&mut arena, Node(1, '1', vec![]));

    arena.reparent(2_u64, 1_u64).expect("valid reparenting");

    #[rustfmt::skip]
    assert_eq!(to_nodes(&arena).expect("all indexed nodes must exist"), vec![
        Node(0, '0', vec![]),
        Node(1, '1', vec![
            Node(2, '2', vec![]),
        ]),
    ]);
}

#[test]
fn reparent_child_not_found() {
    let mut arena = TreeArena::new();
    add_tree(&mut arena, Node(0, '0', vec![]));
    assert_eq!(
        arena.reparent(1_u64, 0_u64),
        Err(ReparentError::MissingChild(1))
    );
    assert_eq!(
        to_nodes(&arena).expect("all indexed nodes must exist"),
        vec![Node(0, '0', vec![])]
    );
}

#[test]
fn reparent_new_parent_not_found() {
    let mut arena = TreeArena::new();
    add_tree(&mut arena, Node(0, '0', vec![Node(1, '1', vec![])]));
    assert_eq!(
        arena.reparent(1_u64, 2_u64),
        Err(ReparentError::MissingParent(2))
    );
    assert_eq!(
        to_nodes(&arena).expect("all indexed nodes must exist"),
        vec![Node(0, '0', vec![Node(1, '1', vec![])])]
    );
}

#[test]
fn reparent_child_equals_new_parent() {
    let mut arena = TreeArena::<()>::new();
    assert_eq!(
        arena.reparent(0_u64, 0_u64),
        Err(ReparentError::Cycle {
            child: 0,
            new_parent: 0
        })
    );
}

#[test]
fn reparent_cycle() {
    let mut arena = TreeArena::new();
    #[rustfmt::skip]
    add_tree(
        &mut arena,
        Node(0, '0', vec![
            Node(1, '1', vec![
                Node(2, '2', vec![]),
            ]),
        ]),
    );
    let before = to_nodes(&arena).expect("all indexed nodes must exist");
    assert_eq!(
        arena.reparent(0_u64, 2_u64),
        Err(ReparentError::Cycle {
            child: 0,
            new_parent: 2
        })
    );
    assert_eq!(
        to_nodes(&arena).expect("all indexed nodes must exist"),
        before
    );
}

#[test]
fn reparent_root_into_other_root() {
    let mut arena = TreeArena::new();
    add_tree(&mut arena, Node(0, '0', vec![]));
    add_tree(&mut arena, Node(1, '1', vec![]));
    // Move root 0 under root 1.
    arena.reparent(0_u64, 1_u64).expect("valid reparenting");
    #[rustfmt::skip]
    assert_eq!(to_nodes(&arena).expect("all indexed nodes must exist"), vec![
        Node(1, '1', vec![
            Node(0, '0', vec![]),
        ]),
    ]);
}

#[test]
fn reparent_root_into_non_root() {
    let mut arena = TreeArena::new();
    #[rustfmt::skip]
    add_tree(
        &mut arena,
        Node(10, 'A', vec![
            Node(11, 'B', vec![]),
        ]),
    );
    add_tree(&mut arena, Node(20, 'C', vec![])); // another root
    // Move root 20 under node 11 (non-root).
    arena.reparent(20_u64, 11_u64).expect("valid reparenting");
    #[rustfmt::skip]
    assert_eq!(to_nodes(&arena).expect("all indexed nodes must exist"), vec![
        Node(10, 'A', vec![
            Node(11, 'B', vec![
                Node(20, 'C', vec![]),
            ]),
        ]),
    ]);
}

#[derive(PartialEq, Debug)]
struct Node<T>(u64, T, Vec<Self>);

fn add_tree<T>(arena: &mut TreeArena<T>, root: Node<T>) {
    let mut roots = arena.roots_mut();
    let root_mut = roots.insert(root.0, root.1);
    add_children(root.2, root_mut);
}

fn add_children<T>(children: Vec<Node<T>>, mut parent_mut: ArenaMut<'_, T>) {
    for child in children {
        let child_mut = parent_mut.children.insert(child.0, child.1);
        add_children(child.2, child_mut);
    }
}

fn to_nodes<T: Copy>(arena: &TreeArena<T>) -> Result<Vec<Node<T>>, u64> {
    sorted(arena.root_ids())
        .into_iter()
        .map(|root_id| to_node(arena.find(root_id).ok_or(root_id)?))
        .collect()
}

fn to_node<T: Copy>(node: ArenaRef<'_, T>) -> Result<Node<T>, u64> {
    let children = sorted(node.child_ids())
        .into_iter()
        .map(|id| to_node(node.children.find(id).ok_or(id)?))
        .collect::<Result<_, _>>()?;
    Ok(Node(node.id(), *node.item, children))
}

fn sorted(iter: impl IntoIterator<Item = u64>) -> Vec<u64> {
    let mut ids = Vec::from_iter(iter);
    ids.sort_unstable();
    ids
}

#[test]
fn reparent_all_pairs_preserves_forest() {
    // Includes separate roots, siblings, ancestors, and deep descendants.
    let initial = [None, Some(0), Some(0), Some(1), Some(3), None, Some(5)];
    for child in 0..initial.len() {
        for new_parent in 0..initial.len() {
            let mut arena = TreeArena::new();
            for (id, parent) in initial.iter().copied().enumerate() {
                if let Some(parent) = parent {
                    arena
                        .find_mut(parent as u64)
                        .unwrap()
                        .children
                        .insert(id as u64, id);
                } else {
                    arena.roots_mut().insert(id as u64, id);
                }
            }
            let mut expected = initial;
            let mut current = Some(new_parent);
            let mut cycle = false;
            while let Some(id) = current {
                if id == child {
                    cycle = true;
                    break;
                }
                current = initial[id];
            }
            let result = arena.reparent(child as u64, new_parent as u64);
            if cycle {
                assert_eq!(
                    result,
                    Err(ReparentError::Cycle {
                        child: child as u64,
                        new_parent: new_parent as u64
                    })
                );
            } else {
                assert_eq!(result, Ok(()));
                expected[child] = Some(new_parent);
            }
            assert_eq!(arena.len(), expected.len());
            let roots = sorted(arena.root_ids());
            assert_eq!(
                roots,
                expected
                    .iter()
                    .enumerate()
                    .filter_map(|(id, parent)| parent.is_none().then_some(id as u64))
                    .collect::<Vec<_>>()
            );
            for (id, parent) in expected.iter().copied().enumerate() {
                let node = arena.find(id as u64).unwrap();
                assert_eq!(node.id(), id as u64);
                assert_eq!(*node.item, id);
                assert_eq!(node.parent_id, parent.map(|parent| parent as u64));
                let children = sorted(node.child_ids());
                assert_eq!(
                    children,
                    expected
                        .iter()
                        .enumerate()
                        .filter_map(
                            |(candidate, parent)| (*parent == Some(id)).then_some(candidate as u64)
                        )
                        .collect::<Vec<_>>()
                );
                let mut path = vec![id as u64];
                let mut ancestor = parent;
                while let Some(parent) = ancestor {
                    path.push(parent as u64);
                    ancestor = expected[parent];
                }
                assert_eq!(arena.get_id_path(id as u64), path);
                for candidate in 0..expected.len() {
                    let mut current = expected[candidate];
                    let mut descendant = false;
                    while let Some(parent) = current {
                        if parent == id {
                            descendant = true;
                            break;
                        }
                        current = expected[parent];
                    }
                    assert_eq!(node.children.find(candidate as u64).is_some(), descendant);
                }
            }
        }
    }
}

#[test]
fn removal_preserves_topology_if_a_descendant_destructor_panics() {
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    struct Payload {
        panic_on_drop: bool,
        drops: Rc<Cell<usize>>,
    }

    impl Drop for Payload {
        fn drop(&mut self) {
            self.drops.update(|count| count + 1);
            assert!(!self.panic_on_drop, "injected destructor panic");
        }
    }

    let drops = Rc::new(Cell::new(0));
    let payload = |panic_on_drop| Payload {
        panic_on_drop,
        drops: Rc::clone(&drops),
    };
    let mut arena = TreeArena::new();
    {
        let mut roots = arena.roots_mut();
        roots.insert(1_u64, payload(false));
        let mut subtree = roots.insert(2_u64, payload(false));
        subtree.children.insert(3_u64, payload(true));
        subtree.children.insert(4_u64, payload(false));
    }

    let result = catch_unwind(AssertUnwindSafe(|| {
        drop(arena.roots_mut().remove(2_u64));
    }));
    assert!(result.is_err(), "the injected destructor must unwind");
    assert_eq!(arena.len(), 1);
    assert_eq!(drops.get(), 3);
    for id in 2_u64..=4 {
        assert!(arena.find(id).is_none());
        assert_eq!(
            arena.get_id_path(id),
            [] as [u64; 0],
            "removed node {id} must have no path"
        );
        arena.roots_mut().insert(id, payload(false));
    }
    arena.reparent(4_u64, 2_u64).unwrap();
    assert_eq!(arena.get_id_path(4_u64), vec![4, 2]);
    drop(arena);
    assert_eq!(drops.get(), 7);
}
