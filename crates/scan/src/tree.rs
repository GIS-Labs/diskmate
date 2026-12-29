//! Directory tree produced by a scan.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use crate::kinds::{FileKind, KindSizes};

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
    /// Number of files (directories are not counted). A file with several
    /// hard links counts once.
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

/// A node list that is not in depth-first pre-order: node `node` names
/// parent `parent`, which does not come before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidTree {
    pub node: usize,
    pub parent: usize,
}

impl std::fmt::Display for InvalidTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "node {} names parent {}, which does not come before it",
            self.node, self.parent
        )
    }
}

impl std::error::Error for InvalidTree {}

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
    /// Space of each node's own files by kind, parallel to `nodes`; empty
    /// when the kinds are not known (for example, a tree from a growth
    /// snapshot), so that such trees cost nothing extra.
    kinds: Vec<KindSizes>,
    /// While the tree is built: whether each node is or lies in a cache or
    /// temporary folder, where files of no known kind count as cache.
    in_cache: Vec<bool>,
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
            kinds: Vec::new(),
            in_cache: vec![is_cache_folder(root.as_os_str())],
        }
    }

    pub(crate) fn add_dir(&mut self, parent: NodeId, name: OsString) -> NodeId {
        let id = NodeId(self.nodes.len());
        let in_cache = self.in_cache.get(parent.0).copied().unwrap_or(false);
        self.in_cache.push(in_cache || is_cache_folder(&name));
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

    /// Counts a file of `kind` taking `bytes` on disk among the own files
    /// of `dir`.
    /// Files of no known kind in a cache or temporary folder (browser
    /// caches name their files `f_000123`) count as cache.
    pub(crate) fn add_kind(&mut self, dir: NodeId, kind: FileKind, bytes: u64) {
        if self.kinds.len() < self.nodes.len() {
            self.kinds.resize(self.nodes.len(), KindSizes::default());
        }
        let kind = match kind {
            FileKind::Other if self.in_cache.get(dir.0).copied().unwrap_or(false) => {
                FileKind::Cache
            }
            kind => kind,
        };
        self.kinds[dir.0].add(kind, bytes);
    }

    /// Sets the space of the own files of `id` by kind, for example as
    /// received from the elevated helper.
    pub fn set_kinds(&mut self, id: NodeId, kinds: KindSizes) {
        if kinds.is_empty() && self.kinds.is_empty() {
            return;
        }
        if self.kinds.len() < self.nodes.len() {
            self.kinds.resize(self.nodes.len(), KindSizes::default());
        }
        self.kinds[id.0] = kinds;
    }

    /// Space of the files directly in `id` by kind; all zero when the
    /// scan did not record kinds.
    pub fn kinds(&self, id: NodeId) -> KindSizes {
        self.kinds.get(id.0).copied().unwrap_or_default()
    }

    /// Whether the scan recorded the kinds of files.
    pub fn has_kinds(&self) -> bool {
        !self.kinds.is_empty()
    }

    /// Builds a tree from its nodes in depth-first pre-order, for example
    /// one received from the elevated helper. `nodes` excludes the root,
    /// which is node 0; each entry is `(parent index, name, own usage)` and
    /// every parent must come before its children. Totals are aggregated.
    pub fn from_nodes(
        root: &Path,
        root_own: Usage,
        nodes: impl IntoIterator<Item = (usize, OsString, Usage)>,
    ) -> Result<DirTree, InvalidTree> {
        let mut tree = DirTree::new(root);
        tree.nodes[0].own = root_own;
        for (parent, name, own) in nodes {
            if parent >= tree.nodes.len() {
                return Err(InvalidTree {
                    node: tree.nodes.len(),
                    parent,
                });
            }
            let id = tree.add_dir(NodeId(parent), name);
            tree.nodes[id.0].own = own;
        }
        tree.aggregate();
        Ok(tree)
    }

    /// Number of ancestors of `id` (0 for the root).
    fn depth(&self, mut id: NodeId) -> usize {
        let mut depth = 0;
        while let Some(parent) = self.nodes[id.0].parent {
            id = parent;
            depth += 1;
        }
        depth
    }

    /// The deepest directory that contains both `a` and `b`.
    pub(crate) fn common_ancestor(&self, mut a: NodeId, mut b: NodeId) -> NodeId {
        let (mut da, mut db) = (self.depth(a), self.depth(b));
        while da > db {
            a = self.nodes[a.0].parent.unwrap_or(a);
            da -= 1;
        }
        while db > da {
            b = self.nodes[b.0].parent.unwrap_or(b);
            db -= 1;
        }
        while a != b {
            match (self.nodes[a.0].parent, self.nodes[b.0].parent) {
                (Some(pa), Some(pb)) => (a, b) = (pa, pb),
                _ => return self.root(),
            }
        }
        a
    }

    /// Fills in [`DirNode::total`] for every node. The tree is complete:
    /// what was only needed while building it is dropped.
    pub(crate) fn aggregate(&mut self) {
        self.in_cache = Vec::new();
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

    /// The ids of all nodes, in the order of [`DirTree::nodes`].
    pub fn ids(&self) -> impl Iterator<Item = NodeId> {
        (0..self.nodes.len()).map(NodeId)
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

/// Folders whose files are caches or temporary: `Cache`, `GPUCache`,
/// `npm-cache`, `_cacache`, `Temp`, `tmp`.
fn is_cache_folder(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_lowercase();
    name.contains("cache") || name == "temp" || name == "tmp"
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

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(logical: u64) -> Usage {
        Usage {
            files: 1,
            logical,
            allocated: logical,
        }
    }

    #[test]
    fn builds_from_nodes_and_aggregates() {
        let nodes = vec![
            (0, OsString::from("a"), usage(10)),
            (1, OsString::from("b"), usage(5)),
            (0, OsString::from("c"), usage(1)),
        ];
        let tree = DirTree::from_nodes(Path::new("R"), usage(100), nodes).unwrap();
        assert_eq!(tree.len(), 4);
        assert_eq!(tree.node(tree.root()).total.logical, 116);
        let a = tree.find(&Path::new("R").join("a")).unwrap();
        assert_eq!(tree.node(a).total.logical, 15);
        assert_eq!(tree.node(a).total.files, 2);
    }

    #[test]
    fn refuses_nodes_out_of_order() {
        let nodes = vec![(2, OsString::from("a"), Usage::default())];
        let err = DirTree::from_nodes(Path::new("R"), Usage::default(), nodes).unwrap_err();
        assert_eq!(err, InvalidTree { node: 1, parent: 2 });
    }

    #[test]
    fn finds_the_common_ancestor() {
        let mut tree = DirTree::new(Path::new("R"));
        let a = tree.add_dir(tree.root(), "a".into());
        let ab = tree.add_dir(a, "b".into());
        let abc = tree.add_dir(ab, "c".into());
        let ad = tree.add_dir(a, "d".into());
        let e = tree.add_dir(tree.root(), "e".into());
        assert_eq!(tree.common_ancestor(abc, ad), a);
        assert_eq!(tree.common_ancestor(abc, ab), ab);
        assert_eq!(tree.common_ancestor(abc, abc), abc);
        assert_eq!(tree.common_ancestor(ad, e), tree.root());
    }
}
