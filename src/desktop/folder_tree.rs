use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};

use shadowroom::model::FOLDER_TREE_SCOPE;
use shadowroom::{network::HostSnapshot, remote::protocol::RemoteRoot};

pub(super) enum SourceRow<'a> {
    Network,
    Host {
        id: &'a str,
        host: &'a HostSnapshot,
        key: String,
        open: bool,
    },
    Drive {
        host_id: &'a str,
        host: &'a HostSnapshot,
        root: &'a RemoteRoot,
        scope: String,
        node: Option<&'a FolderNode>,
        open: bool,
    },
    Folders,
    OpenFolder,
    Folder(&'a FolderNode, usize),
}

#[derive(Default)]
pub(super) struct FolderTree {
    local: FolderNode,
    remote: BTreeMap<String, FolderNode>,
    // Stable indices for the lifetime of this catalog snapshot. Replacing
    // the tree also discards every projection that uses its indices.
    nodes: Vec<FolderNode>,
    projection: RefCell<Option<Rc<SourceProjection>>>,
}

type Hosts = BTreeMap<String, HostSnapshot>;

/// The projection holds only a weak reference. A real edit via `make_mut`
/// detaches that reference without copying all the paths. Unchanged frames
/// check identity instead of hashing every open folder again.
#[derive(Default)]
pub(super) struct FolderToggles {
    keys: Rc<HashSet<String>>,
}

impl FolderToggles {
    pub(super) fn contains(&self, key: &str) -> bool {
        self.keys.contains(key)
    }

    pub(super) fn insert(&mut self, key: String) {
        if !self.contains(&key) {
            Rc::make_mut(&mut self.keys).insert(key);
        }
    }

    pub(super) fn remove(&mut self, key: &str) -> bool {
        self.contains(key) && Rc::make_mut(&mut self.keys).remove(key)
    }
}

// A directory rename rebases the whole set of paths in folder_actions.
impl IntoIterator for FolderToggles {
    type Item = String;
    type IntoIter = std::collections::hash_set::IntoIter<String>;

    fn into_iter(self) -> Self::IntoIter {
        Rc::unwrap_or_clone(self.keys).into_iter()
    }
}

impl FromIterator<String> for FolderToggles {
    fn from_iter<T: IntoIterator<Item = String>>(keys: T) -> Self {
        Self {
            keys: Rc::new(keys.into_iter().collect()),
        }
    }
}

/// Only row positions are cached. GPUI still builds elements from the live
/// folder selection, host status, errors and keyboard cursor for each range.
pub(super) struct SourceProjection {
    rows: Vec<Row>,
    folders_heading: usize,
    toggled: Weak<HashSet<String>>,
    local_parent: String,
    revision: u64,
}

enum Row {
    Network,
    Host(String),
    // Keep drive metadata out of the common folder row's storage.
    Drive(Box<DriveRow>),
    Folders,
    OpenFolder,
    Folder(usize, usize),
}

struct DriveRow {
    host_id: String,
    root_index: usize,
    scope: String,
}

impl super::Workspace {
    pub(super) fn reveal_folder_ancestors(&mut self, scope: &str) {
        let scope = scope.strip_prefix(FOLDER_TREE_SCOPE).unwrap_or(scope);
        let network_root = scope
            .starts_with("remote-root:")
            .then(|| scope.split('/').next().unwrap_or(scope));
        if let Some(root_scope) = network_root {
            self.folder_toggles.remove(root_scope);
            for (id, host) in &self.remote_hosts {
                if host.hello.as_ref().is_some_and(|hello| {
                    host.roots.iter().any(|root| {
                        shadowroom::model::remote_root_scope(&hello.device_id, &root.id)
                            == root_scope
                    })
                }) {
                    self.folder_toggles.remove(&format!("network-host:{id}"));
                    break;
                }
            }
        }
        for ancestor in Path::new(scope).ancestors().skip(1) {
            if let Some(ancestor) = ancestor.to_str().filter(|ancestor| {
                !ancestor.is_empty() && *ancestor != "/" && Some(*ancestor) != network_root
            }) {
                self.folder_toggles.insert(ancestor.to_owned());
            }
        }
    }

    pub(super) fn source_projection(&self) -> Rc<SourceProjection> {
        self.folder_tree.projection(
            &self.remote_hosts,
            &self.folder_toggles,
            self.scope
                .as_deref()
                .and_then(|s| s.strip_prefix(FOLDER_TREE_SCOPE)),
            self.palette_revision,
        )
    }

    // Folder rename locates a path in the same order as the list.
    pub(super) fn source_rows(&self) -> Vec<SourceRow<'_>> {
        let rows = self.source_projection();
        rows.range(&self.folder_tree, &self.remote_hosts, 0..rows.len())
            .collect()
    }
}

impl SourceProjection {
    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    /// Only the Network and Folders headings are skipped by the keyboard.
    /// All other rows, including Open Folder in an empty library, are targets.
    pub(super) fn target_count(&self) -> usize {
        self.rows.len() - 2
    }

    pub(super) fn target_row(&self, cursor: usize) -> Option<usize> {
        if cursor >= self.target_count() {
            return None;
        }
        let row = cursor + 1;
        Some(row + usize::from(row >= self.folders_heading))
    }

    /// On focus entry, compare the live scopes without constructing an
    /// element ID, browse command and disclosure for every expanded folder.
    pub(super) fn active_target(
        &self,
        tree: &FolderTree,
        hosts: &Hosts,
        active: impl Fn(&str) -> bool,
    ) -> Option<usize> {
        self.range(tree, hosts, 0..self.len())
            .filter(|row| !matches!(row, SourceRow::Network | SourceRow::Folders))
            .position(|row| match row {
                SourceRow::Drive { scope, .. } => active(&scope),
                SourceRow::Folder(node, _) => active(&node.scope),
                _ => false,
            })
    }

    pub(super) fn range<'a>(
        &self,
        tree: &'a FolderTree,
        hosts: &'a Hosts,
        range: Range<usize>,
    ) -> impl Iterator<Item = SourceRow<'a>> {
        // A retained callback must never interpret indices against a
        // replacement catalog. The next render will have its own count.
        let current = tree
            .projection
            .borrow()
            .as_deref()
            .is_some_and(|p| std::ptr::eq(p, self));
        let rows = if current { &self.rows[range] } else { &[] };
        let toggled = self.toggled.upgrade();
        rows.iter().filter_map(move |row| {
            let toggled = toggled.as_ref()?;
            Some(match row {
                Row::Network => SourceRow::Network,
                Row::Folders => SourceRow::Folders,
                Row::OpenFolder => SourceRow::OpenFolder,
                Row::Folder(i, depth) => SourceRow::Folder(&tree.nodes[*i], *depth),
                Row::Host(id) => {
                    let (id, host) = hosts.get_key_value(id)?;
                    let key = format!("network-host:{id}");
                    SourceRow::Host {
                        id,
                        host,
                        open: !toggled.contains(&key),
                        key,
                    }
                }
                Row::Drive(drive) => {
                    let (host_id, host) = hosts.get_key_value(&drive.host_id)?;
                    SourceRow::Drive {
                        host_id,
                        host,
                        root: host.roots.get(drive.root_index)?,
                        node: tree.remote_root(&drive.scope),
                        open: !toggled.contains(&drive.scope),
                        scope: drive.scope.clone(),
                    }
                }
            })
        })
    }
}

impl FolderTree {
    fn projection(
        &self,
        hosts: &Hosts,
        toggles: &FolderToggles,
        active: Option<&str>,
        revision: u64,
    ) -> Rc<SourceProjection> {
        // Only selecting a hidden common ancestor changes which local
        // folders start at depth zero. Other selection changes just repaint.
        let local = self.local_parent(active);
        let toggled = &toggles.keys;
        let version = Rc::downgrade(toggled);
        let mut cache = self.projection.borrow_mut();
        // Remote snapshots and host removal bump the palette revision.
        if let Some(cached) = cache.as_ref()
            && cached.revision == revision
            && cached.local_parent == local.scope
            && cached.toggled.ptr_eq(&version)
        {
            return Rc::clone(cached);
        }

        let mut rows = vec![Row::Network];
        for (id, host) in hosts {
            let key = format!("network-host:{id}");
            rows.push(Row::Host(id.clone()));
            if !toggled.contains(&key)
                && let Some(hello) = &host.hello
            {
                for (index, root) in host.roots.iter().enumerate() {
                    let scope = shadowroom::model::remote_root_scope(&hello.device_id, &root.id);
                    let node = self
                        .remote_root(&scope)
                        .filter(|_| !toggled.contains(&scope));
                    rows.push(Row::Drive(Box::new(DriveRow {
                        host_id: id.clone(),
                        root_index: index,
                        scope,
                    })));
                    if let Some(node) = node {
                        self.append_children(node, toggled, 2, &mut rows);
                    }
                }
            }
        }
        let folders_heading = rows.len();
        rows.push(Row::Folders);
        if local.has_children() {
            self.append_children(local, toggled, 0, &mut rows);
        } else {
            rows.push(Row::OpenFolder);
        }
        let projection = Rc::new(SourceProjection {
            rows,
            folders_heading,
            toggled: version,
            local_parent: local.scope.clone(),
            revision,
        });
        *cache = Some(Rc::clone(&projection));
        projection
    }
}

#[derive(Default)]
pub(super) struct FolderNode {
    pub scope: String,
    pub name: String,
    pub total: usize,
    direct: usize,
    children: BTreeMap<String, usize>,
}

impl FolderTree {
    pub fn from_counts(folders: &[(String, usize)]) -> Self {
        let mut tree = Self::default();
        for (folder, count) in folders {
            if folder.starts_with("remote-root:") {
                if let Some((root, relative)) = folder.split_once('/') {
                    tree.remote.entry(root.to_owned()).or_default().insert(
                        &mut tree.nodes,
                        PathBuf::from(root),
                        Path::new(relative),
                        *count,
                    );
                }
            } else if let Ok(relative) = Path::new(folder).strip_prefix("/") {
                tree.local
                    .insert(&mut tree.nodes, PathBuf::from("/"), relative, *count);
            }
        }
        tree
    }

    fn local_parent(&self, active: Option<&str>) -> &FolderNode {
        let mut parent = &self.local;
        // Skip the shared absolute prefix, such as /Users/name, above the library.
        while parent.children.len() == 1 && parent.direct == 0 {
            let child = &self.nodes[*parent.children.first_key_value().unwrap().1];
            if child.direct > 0 || child.children.len() != 1 || active == Some(&child.scope) {
                break;
            }
            parent = child;
        }
        parent
    }

    pub fn remote_root(&self, scope: &str) -> Option<&FolderNode> {
        self.remote.get(scope)
    }

    pub fn folders(&self) -> &[FolderNode] {
        &self.nodes
    }

    fn append_children(
        &self,
        parent: &FolderNode,
        toggled: &HashSet<String>,
        depth: usize,
        output: &mut Vec<Row>,
    ) {
        for &i in parent.children.values() {
            let child = &self.nodes[i];
            output.push(Row::Folder(i, depth));
            if child.has_children() && toggled.contains(&child.scope) {
                self.append_children(child, toggled, depth + 1, output);
            }
        }
    }
}

impl FolderNode {
    fn insert(
        &mut self,
        nodes: &mut Vec<FolderNode>,
        mut prefix: PathBuf,
        relative: &Path,
        count: usize,
    ) {
        self.total += count;
        let mut parent = None;
        for component in relative.components() {
            let name = component.as_os_str().to_string_lossy();
            prefix.push(component);
            let next = nodes.len();
            let node = match parent {
                None => &mut *self,
                Some(index) => &mut nodes[index],
            };
            let i = *node.children.entry(name.to_string()).or_insert(next);
            if i == next {
                nodes.push(FolderNode {
                    scope: prefix.to_string_lossy().into_owned(),
                    name: name.into_owned(),
                    ..FolderNode::default()
                });
            }
            nodes[i].total += count;
            parent = Some(i);
        }
        match parent {
            Some(i) => nodes[i].direct += count,
            None => self.direct += count,
        }
    }

    pub fn has_children(&self) -> bool {
        !self.children.is_empty()
    }

    pub fn browse_scope(&self) -> String {
        format!("{FOLDER_TREE_SCOPE}{}", self.scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadowroom::model::remote_root_scope;

    #[test]
    fn local_tree_surfaces_parent_and_reveals_only_expanded_descendants() {
        let tree = FolderTree::from_counts(&[
            ("/home/me/Photos/Trips/2025/Kyoto".into(), 6),
            ("/home/me/Photos/Trips/2026".into(), 4),
            ("/home/me/Photos/Trips".into(), 2),
        ]);
        let hosts = Hosts::default();
        let local_rows = |toggled: &FolderToggles, active| {
            let rows = tree.projection(&hosts, toggled, active, 0);
            rows.range(&tree, &hosts, 0..rows.len())
                .filter_map(|row| match row {
                    SourceRow::Folder(node, depth) => Some((node, depth)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let mut toggled = FolderToggles::default();
        let rows = local_rows(&toggled, None);
        assert_eq!((rows[0].0.name.as_str(), rows[0].0.total), ("Trips", 12));
        assert_eq!(rows.len(), 1);
        toggled.insert(rows[0].0.scope.clone());
        let visible: Vec<_> = local_rows(&toggled, None)
            .into_iter()
            .map(|(node, depth)| (node.name.as_str(), node.total, depth))
            .collect();
        assert_eq!(visible, [("Trips", 12, 0), ("2025", 6, 1), ("2026", 4, 1)]);
        let opened = local_rows(&toggled, Some("/home/me/Photos"));
        assert_eq!(
            (opened[0].0.name.as_str(), opened[0].0.total),
            ("Photos", 12)
        );
    }

    #[test]
    fn projection_reuses_row_positions_until_expansion_or_catalog_changes() {
        let hosts = Hosts::default();
        let tree =
            FolderTree::from_counts(&[("/Photos/B/Two".into(), 2), ("/Photos/A/One".into(), 1)]);
        let mut toggled: FolderToggles =
            ["/Photos".into(), "/Photos/A".into()].into_iter().collect();
        let rows = tree.projection(&hosts, &toggled, None, 0);
        // Revealing an already visible path does not invalidate the list.
        toggled.insert("/Photos".into());
        assert!(!toggled.remove("/Photos/B"));
        assert!(Rc::ptr_eq(
            &rows,
            &tree.projection(&hosts, &toggled, Some("/Photos/A/One"), 0)
        ));
        assert_eq!(rows.len(), 6);
        for _ in 0..2 {
            assert!(matches!(
                rows.range(&tree, &hosts, 0..1).next(),
                Some(SourceRow::Network)
            ));
        }
        let end: Vec<_> = rows.range(&tree, &hosts, 4..6).collect();
        assert!(matches!(end.as_slice(),
            [SourceRow::Folder(one, 2), SourceRow::Folder(b, 1)] if one.name == "One" && b.name == "B"));

        // Same toggle count and row count, different descendants.
        toggled.remove("/Photos/A");
        toggled.insert("/Photos/B".into());
        assert!(rows.range(&tree, &hosts, 4..6).next().is_none());
        let changed = tree.projection(&hosts, &toggled, None, 0);
        assert!(!Rc::ptr_eq(&rows, &changed));
        let end: Vec<_> = changed.range(&tree, &hosts, 4..6).collect();
        assert!(matches!(end.as_slice(),
            [SourceRow::Folder(b, 1), SourceRow::Folder(two, 2)] if b.name == "B" && two.name == "Two"));

        let tree = FolderTree::from_counts(&[]);
        let empty = tree.projection(&hosts, &toggled, None, 0);
        assert!(changed.range(&tree, &hosts, 4..6).next().is_none());
        assert!(matches!(
            empty
                .range(&tree, &hosts, 0..empty.len())
                .collect::<Vec<_>>()
                .as_slice(),
            [
                SourceRow::Network,
                SourceRow::Folders,
                SourceRow::OpenFolder
            ]
        ));
    }

    fn test_host() -> HostSnapshot {
        serde_json::from_value(serde_json::json!({
            "config": { "id": "desk", "display_name": "Desk", "ssh_alias": "desk" },
            "hello": { "protocol_version": 1, "app_version": "test", "device_id": "device",
                       "hostname": "desk", "os": "linux", "arch": "test" },
            "roots": [
                { "id": "a", "volume_id": "1", "identity_kind": "test", "path": "/a", "label": "A" },
                { "id": "b", "volume_id": "2", "identity_kind": "test", "path": "/b", "label": "B" }
            ],
            "state": "connected"
        })).unwrap()
    }

    fn assert_keyboard_rows(rows: &SourceProjection, tree: &FolderTree, hosts: &Hosts) {
        let drawn: Vec<_> = rows
            .range(tree, hosts, 0..rows.len())
            .enumerate()
            .filter_map(|(i, row)| {
                (!matches!(row, SourceRow::Network | SourceRow::Folders)).then_some(i)
            })
            .collect();
        assert_eq!(rows.target_count(), drawn.len());
        for (cursor, row) in drawn.into_iter().enumerate() {
            assert_eq!(rows.target_row(cursor), Some(row));
        }
        assert_eq!(rows.target_row(rows.target_count()), None);
        assert_eq!(rows.target_row(usize::MAX), None);
    }

    #[test]
    fn keyboard_targets_follow_the_visible_tree_and_skip_both_headings() {
        let mut hosts = Hosts::default();
        let mut toggled = FolderToggles::default();
        let empty = FolderTree::default();
        let rows = empty.projection(&hosts, &toggled, None, 0);
        assert_keyboard_rows(&rows, &empty, &hosts);
        assert_eq!(rows.target_row(0), Some(2)); // Open Folder

        let root = remote_root_scope("device", "a");
        let remote = format!("{root}/Trips");
        hosts.insert("desk".into(), test_host());
        let tree = FolderTree::from_counts(&[
            (remote.clone(), 3),
            ("/Photos/Trips".into(), 1),
            ("/Photos/Trips/Day".into(), 2),
        ]);
        toggled.insert("/Photos/Trips".into());
        let active = |rows: &SourceProjection, scope: &str| {
            rows.active_target(&tree, &hosts, |path| path == scope)
        };
        let rows = tree.projection(&hosts, &toggled, None, 1);
        assert_keyboard_rows(&rows, &tree, &hosts);
        // Host, drive A, its Trips folder, drive B, local Trips and Day.
        assert_eq!(active(&rows, &root), Some(1));
        assert_eq!(active(&rows, &remote), Some(2));
        assert_eq!(active(&rows, "/Photos/Trips"), Some(4));
        assert_eq!(active(&rows, "/Photos/Trips/Day"), Some(5));

        toggled.insert("network-host:desk".into());
        toggled.remove("/Photos/Trips");
        let closed = tree.projection(&hosts, &toggled, None, 1);
        assert_keyboard_rows(&closed, &tree, &hosts);
        assert_eq!(active(&rows, "/Photos/Trips"), None); // Retired projection
        assert_eq!(active(&closed, &remote), None);
        assert_eq!(active(&closed, "/Photos/Trips"), Some(1));
        assert_eq!(active(&closed, "/Photos/Trips/Day"), None);
    }

    #[test]
    fn remote_tree_keeps_identical_folders_on_different_drives_separate() {
        let mut hosts = Hosts::from([("desk".into(), test_host())]);
        let a = remote_root_scope("device", "a");
        let b = remote_root_scope("device", "b");
        let tree = FolderTree::from_counts(&[
            (format!("{a}/"), 2),
            (format!("{a}/Photos/2026"), 4),
            (format!("{b}/Photos/2026"), 9),
        ]);
        let mut toggled: FolderToggles = [format!("{a}/Photos")].into_iter().collect();
        let rows = tree.projection(&hosts, &toggled, None, 0);
        assert_eq!(rows.len(), 9);
        hosts.get_mut("desk").unwrap().roots[0].label = "Renamed".into();
        let drives: Vec<_> = rows.range(&tree, &hosts, 2..7).collect();
        assert!(matches!(drives.as_slice(), [
            SourceRow::Drive { scope: a_scope, root, node: Some(first), open: true, .. },
            SourceRow::Folder(_, 2),
            SourceRow::Folder(year, 3),
            SourceRow::Drive { scope: b_scope, node: Some(second), open: true, .. },
            SourceRow::Folder(_, 2),
        ] if a_scope == &a && b_scope == &b && first.total == 6 && second.total == 9
            && root.label == "Renamed" && year.browse_scope() == format!("folder-tree:{a}/Photos/2026")));

        toggled.insert(a);
        let collapsed = tree.projection(&hosts, &toggled, None, 0);
        assert_eq!(collapsed.len(), 7);
        assert!(matches!(
            collapsed.range(&tree, &hosts, 2..3).next(),
            Some(SourceRow::Drive { open: false, .. })
        ));
        toggled.insert("network-host:desk".into());
        let closed = tree.projection(&hosts, &toggled, None, 0);
        assert_eq!(closed.len(), 4);
        assert!(matches!(
            closed.range(&tree, &hosts, 1..2).next(),
            Some(SourceRow::Host { open: false, .. })
        ));
        hosts.clear();
        assert_eq!(tree.projection(&hosts, &toggled, None, 1).len(), 3);
    }
}
