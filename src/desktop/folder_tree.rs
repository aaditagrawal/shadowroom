use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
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

    pub(super) fn source_rows(&self) -> Vec<SourceRow<'_>> {
        let mut rows = vec![SourceRow::Network];
        for (id, host) in &self.remote_hosts {
            let key = format!("network-host:{id}");
            let open = !self.folder_toggles.contains(&key);
            rows.push(SourceRow::Host {
                id,
                host,
                key,
                open,
            });
            if open && let Some(hello) = &host.hello {
                for root in &host.roots {
                    let scope = shadowroom::model::remote_root_scope(&hello.device_id, &root.id);
                    let node = self.folder_tree.remote_root(&scope);
                    let open = !self.folder_toggles.contains(&scope);
                    rows.push(SourceRow::Drive {
                        host_id: id,
                        host,
                        root,
                        scope,
                        node,
                        open,
                    });
                    if let Some(node) = node.filter(|_| open) {
                        rows.extend(
                            node.visible_children(&self.folder_toggles, 2)
                                .into_iter()
                                .map(|(folder, depth)| SourceRow::Folder(folder, depth)),
                        );
                    }
                }
            }
        }
        rows.push(SourceRow::Folders);
        let active = self
            .scope
            .as_deref()
            .and_then(|scope| scope.strip_prefix(FOLDER_TREE_SCOPE));
        let local = self.folder_tree.local_rows(&self.folder_toggles, active);
        if local.is_empty() {
            rows.push(SourceRow::OpenFolder);
        } else {
            rows.extend(
                local
                    .into_iter()
                    .map(|(folder, depth)| SourceRow::Folder(folder, depth)),
            );
        }
        rows
    }
}

#[derive(Default)]
pub(super) struct FolderNode {
    pub scope: String,
    pub name: String,
    pub total: usize,
    direct: usize,
    children: BTreeMap<String, FolderNode>,
}

impl FolderTree {
    pub fn from_counts(folders: &[(String, usize)]) -> Self {
        let mut tree = Self::default();
        for (folder, count) in folders {
            if folder.starts_with("remote-root:") {
                if let Some((root, relative)) = folder.split_once('/') {
                    tree.remote.entry(root.to_owned()).or_default().insert(
                        PathBuf::from(root),
                        Path::new(relative),
                        *count,
                    );
                }
            } else if let Ok(relative) = Path::new(folder).strip_prefix("/") {
                tree.local.insert(PathBuf::from("/"), relative, *count);
            }
        }
        tree
    }

    pub fn local_rows<'a>(
        &'a self,
        toggled: &HashSet<String>,
        active: Option<&str>,
    ) -> Vec<(&'a FolderNode, usize)> {
        let mut parent = &self.local;
        // Skip the shared absolute prefix, such as /Users/name, above the library.
        while parent.children.len() == 1 && parent.direct == 0 {
            let child = parent.children.first_key_value().unwrap().1;
            if child.direct > 0 || child.children.len() != 1 || active == Some(&child.scope) {
                break;
            }
            parent = child;
        }
        parent.visible_children(toggled, 0)
    }

    pub fn remote_root(&self, scope: &str) -> Option<&FolderNode> {
        self.remote.get(scope)
    }

    pub fn folders(&self) -> impl Iterator<Item = &FolderNode> {
        let mut stack: Vec<_> = self
            .remote
            .values()
            .flat_map(|root| root.children.values())
            .chain(self.local.children.values())
            .collect();
        std::iter::from_fn(move || {
            let folder = stack.pop()?;
            stack.extend(folder.children.values());
            Some(folder)
        })
    }
}

impl FolderNode {
    fn insert(&mut self, mut prefix: PathBuf, relative: &Path, count: usize) {
        let mut node = self;
        node.total += count;
        for component in relative.components() {
            let name = component.as_os_str().to_string_lossy();
            prefix.push(component);
            node = node
                .children
                .entry(name.to_string())
                .or_insert_with(|| FolderNode {
                    scope: prefix.to_string_lossy().into_owned(),
                    name: name.into_owned(),
                    ..FolderNode::default()
                });
            node.total += count;
        }
        node.direct += count;
    }

    pub fn has_children(&self) -> bool {
        !self.children.is_empty()
    }

    pub fn browse_scope(&self) -> String {
        format!("{FOLDER_TREE_SCOPE}{}", self.scope)
    }

    pub fn visible_children(
        &self,
        toggled: &HashSet<String>,
        depth: usize,
    ) -> Vec<(&FolderNode, usize)> {
        let mut visible = Vec::new();
        self.append_children(toggled, depth, &mut visible);
        visible
    }

    fn append_children<'a>(
        &'a self,
        toggled: &HashSet<String>,
        depth: usize,
        output: &mut Vec<(&'a FolderNode, usize)>,
    ) {
        for child in self.children.values() {
            output.push((child, depth));
            if toggled.contains(&child.scope) {
                child.append_children(toggled, depth + 1, output);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_tree_surfaces_parent_and_reveals_only_expanded_descendants() {
        let tree = FolderTree::from_counts(&[
            ("/home/me/Photos/Trips/2025/Kyoto".into(), 6),
            ("/home/me/Photos/Trips/2026".into(), 4),
            ("/home/me/Photos/Trips".into(), 2),
        ]);
        let mut toggled = HashSet::new();
        let rows = tree.local_rows(&toggled, None);
        assert_eq!((rows[0].0.name.as_str(), rows[0].0.total), ("Trips", 12));
        assert_eq!(rows.len(), 1);
        toggled.insert(rows[0].0.scope.clone());
        let visible: Vec<_> = tree
            .local_rows(&toggled, None)
            .into_iter()
            .map(|(node, depth)| (node.name.as_str(), node.total, depth))
            .collect();
        assert_eq!(visible, [("Trips", 12, 0), ("2025", 6, 1), ("2026", 4, 1)]);
        let opened = tree.local_rows(&toggled, Some("/home/me/Photos"));
        assert_eq!(
            (opened[0].0.name.as_str(), opened[0].0.total),
            ("Photos", 12)
        );
    }

    #[test]
    fn remote_tree_keeps_identical_folders_on_different_drives_separate() {
        let tree = FolderTree::from_counts(&[
            ("remote-root:a/".into(), 2),
            ("remote-root:a/Photos/2026".into(), 4),
            ("remote-root:b/Photos/2026".into(), 9),
        ]);
        let a = tree.remote_root("remote-root:a").unwrap();
        let b = tree.remote_root("remote-root:b").unwrap();
        assert_eq!((a.total, b.total), (6, 9));
        let toggled = HashSet::from(["remote-root:a/Photos".into()]);
        let rows_a = a.visible_children(&toggled, 2);
        let rows_b = b.visible_children(&toggled, 2);
        assert_eq!(rows_a.len(), 2);
        assert_eq!(rows_b.len(), 1);
        assert_eq!(
            rows_a[1].0.browse_scope(),
            "folder-tree:remote-root:a/Photos/2026"
        );
        assert_eq!(rows_a[1].1, 3);
    }
}
