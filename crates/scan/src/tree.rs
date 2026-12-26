//! Directory tree produced by a scan.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

/// Index of a directory in a [`DirTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub(crate) usize);

impl NodeId {
    /// Position of the node in [`DirTree::nodes`].
    pub fn index(self) -> usize {
        self.0
    }
}

/// Space used by a set of files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Number of files (directories are not counted).
    pub files: u64,
    /// Sum of file lengths ("Size" in Explorer).
    pub logical: u64,
    /// Space the files occupy on disk ("Size on disk" in Explorer), rounded
    /// up to whole clusters and reflecting NTFS compression and sparse files.
    pub allocated: u64,
}

impl Usage {
    pub(crate) fn add(&mut self, other: &Usage) {
        self.files += other.files;
        self.logical += other.logical;
        self.allocated += other.allocated;
    }
}

/// One directory in the tree.
#[derive(Debug, Clone)]
pub struct DirNode {
    /// File name of the directory. For the root, the scanned path as given.
    pub name: OsString,
    /// Parent directory; `None` for the root.
    pub parent: Option<NodeId>,
    /// Subdirectories, in no particular order.
    pub children: Vec<NodeId>,
    /// Files directly inside this directory.
    pub own: Usage,
    /// Files in this directory and all its subdirectories.
    pub total: Usage,
}

/// Directory tree with sizes aggregated bottom-up.
///
/// Nodes are stored in depth-first pre-order: the root is node 0 and every
/// node comes after its parent.
#[derive(Debug, Clone)]
pub struct DirTree {
    nodes: Vec<DirNode>,
}

impl DirTree {
    pub(crate) fn new(root: &Path) -> Self {
        DirTree {
            nodes: vec![DirNode {
                name: root.as_os_str().to_owned(),
                parent: None,
                children: Vec::new(),
                own: Usage::default(),
                total: Usage::default(),
            }],
        }
    }

    pub(crate) fn add_dir(&mut self, parent: NodeId, name: OsString) -> NodeId {
        let id = NodeId(self.nodes.len());
        self.nodes.push(DirNode {
            name,
            parent: Some(parent),
            children: Vec::new(),
            own: Usage::default(),
            total: Usage::default(),
        });
        self.nodes[parent.0].children.push(id);
        id
    }

    pub(crate) fn add_file(&mut self, dir: NodeId, usage: &Usage) {
        self.nodes[dir.0].own.add(usage);
    }

    /// Fills in [`DirNode::total`] for every node.
    pub(crate) fn aggregate(&mut self) {
        for node in &mut self.nodes {
            node.total = node.own;
        }
        // Children always come after their parent, so walking backwards
        // finishes every subtree before it is added to its parent.
        for i in (1..self.nodes.len()).rev() {
            let total = self.nodes[i].total;
            if let Some(parent) = self.nodes[i].parent {
                self.nodes[parent.0].total.add(&total);
            }
        }
    }

    /// The scanned directory.
    pub fn root(&self) -> NodeId {
        NodeId(0)
    }

    /// Looks up a node.
    pub fn node(&self, id: NodeId) -> &DirNode {
        &self.nodes[id.0]
    }

    /// All nodes in depth-first pre-order.
    pub fn nodes(&self) -> &[DirNode] {
        &self.nodes
    }

    /// Number of directories in the tree, including the root.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Always `false`: a tree has at least its root.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Full path of a node.
    pub fn path(&self, id: NodeId) -> PathBuf {
        let mut names = Vec::new();
        let mut current = Some(id);
        while let Some(id) = current {
            let node = &self.nodes[id.0];
            names.push(node.name.as_os_str());
            current = node.parent;
        }
        names.iter().rev().collect()
    }

    /// Finds the directory at `path`, which must be the root or inside it.
    ///
    /// On Windows, names are compared ignoring ASCII case.
    pub fn find(&self, path: &Path) -> Option<NodeId> {
        let root = Path::new(&self.nodes[0].name);
        let rest = strip_prefix(path, root)?;
        let mut current = self.root();
        for component in rest.components() {
            let name = match component {
                Component::Normal(name) => name,
                Component::CurDir => continue,
                _ => return None,
            };
            current = *self.nodes[current.0]
                .children
                .iter()
                .find(|child| names_equal(&self.nodes[child.0].name, name))?;
        }
        Some(current)
    }
}

fn strip_prefix<'a>(path: &'a Path, root: &Path) -> Option<&'a Path> {
    if cfg!(windows) {
        let mut path_components = path.components();
        for root_component in root.components() {
            let path_component = path_components.next()?;
            if !names_equal(root_component.as_os_str(), path_component.as_os_str()) {
                return None;
            }
        }
        Some(path_components.as_path())
    } else {
        path.strip_prefix(root).ok()
    }
}

fn names_equal(a: &OsStr, b: &OsStr) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}
