//! Remote directory tree for choosing what to back up.
//!
//! Top level = mount points from `df`. A node's children are loaded the first
//! time it is checked, and are only shown while their parent is checked.
//! Mount points start unchecked; checking one checks everything beneath it.

use crate::config::Server;
use crate::ssh;

/// Kernel and runtime pseudo-filesystems. They are never backed up or expanded.
pub const SKIPPED_PATHS: &[&str] = &["/proc", "/sys", "/dev", "/run"];

fn is_skipped(path: &str) -> bool {
    SKIPPED_PATHS.contains(&path)
}

#[derive(Clone, Debug)]
pub struct Node {
    pub path: String,
    pub checked: bool,
    /// `None` until a checked node has been listed.
    pub children: Option<Vec<Node>>,
    pub loading: bool,
    pub error: Option<String>,
}

impl Node {
    pub fn new(path: String, checked: bool) -> Self {
        Self {
            path,
            checked,
            children: None,
            loading: false,
            error: None,
        }
    }

    /// Last path component, shown next to the checkbox.
    pub fn label(&self) -> &str {
        if self.path == "/" {
            return "/";
        }
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// Result of a background listing, sent back to the UI thread.
pub enum Listing {
    Mounts(Result<Vec<String>, String>),
    Children {
        path: String,
        result: Result<Vec<String>, String>,
    },
}

/// Mount points of local filesystems, from `df -P`.
pub fn list_mounts(server: &Server) -> Result<Vec<String>, String> {
    let out = ssh::run_remote(
        server,
        "df -P -l -x tmpfs -x devtmpfs -x squashfs -x overlay -x efivarfs -x autofs -x cgroup -x cgroup2",
    )?;

    let mut mounts: Vec<String> = out
        .lines()
        .skip(1) // header
        .filter_map(mount_point_from_df_line)
        .collect();
    mounts.retain(|m| !is_skipped(m));
    mounts.sort();
    mounts.dedup();
    Ok(mounts)
}

/// `df -P` columns: Filesystem, 1024-blocks, Used, Available, Capacity, Mounted on.
/// The mount point is the remainder of the line after five fields, so it may
/// contain spaces.
fn mount_point_from_df_line(line: &str) -> Option<String> {
    let mut rest = line.trim_start();
    for _ in 0..5 {
        let end = rest.find(char::is_whitespace)?;
        rest = rest[end..].trim_start();
    }
    let mount = rest.trim_end();
    (!mount.is_empty()).then(|| mount.to_string())
}

/// Immediate subdirectories of `path`, as full paths.
pub fn list_children(server: &Server, path: &str) -> Result<Vec<String>, String> {
    let cmd = format!(
        "find {} -mindepth 1 -maxdepth 1 -type d -print0",
        ssh::shell_quote(path)
    );
    let out = ssh::run_remote(server, &cmd)?;

    let mut dirs: Vec<String> = out
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    dirs.retain(|d| !is_skipped(d));
    dirs.sort();
    Ok(dirs)
}

/// Build child nodes. Mount points start unchecked; subdirectories inherit
/// the checked state of their parent.
pub fn nodes_from_paths(paths: Vec<String>, checked: bool) -> Vec<Node> {
    paths.into_iter().map(|p| Node::new(p, checked)).collect()
}

/// Find the node whose path is `path`, searching the tree.
pub fn find_mut<'a>(nodes: &'a mut [Node], path: &str) -> Option<&'a mut Node> {
    for node in nodes.iter_mut() {
        if node.path == path {
            return Some(node);
        }
        if is_ancestor(&node.path, path)
            && let Some(children) = node.children.as_mut()
            && let Some(found) = find_mut(children, path)
        {
            return Some(found);
        }
    }
    None
}

fn is_ancestor(ancestor: &str, path: &str) -> bool {
    if ancestor == "/" {
        return path.starts_with('/') && path != "/";
    }
    path.len() > ancestor.len() && path.starts_with(ancestor) && path.as_bytes()[ancestor.len()] == b'/'
}

/// True while any node in the tree has a listing in flight.
pub fn any_loading(nodes: &[Node]) -> bool {
    nodes
        .iter()
        .any(|n| n.loading || n.children.as_deref().is_some_and(any_loading))
}

/// Full paths of every node that would be backed up: checked, with every
/// ancestor checked too (unchecking a parent excludes its subtree).
pub fn selected_paths(nodes: &[Node]) -> Vec<String> {
    let mut out = Vec::new();
    collect_selected(nodes, &mut out);
    out
}

fn collect_selected(nodes: &[Node], out: &mut Vec<String>) {
    for node in nodes.iter().filter(|n| n.checked) {
        out.push(node.path.clone());
        if let Some(children) = &node.children {
            collect_selected(children, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_pseudo_filesystems_only_at_top_level() {
        assert!(is_skipped("/proc") && is_skipped("/sys") && is_skipped("/dev") && is_skipped("/run"));
        assert!(!is_skipped("/usr") && !is_skipped("/home/proc"));
    }

    #[test]
    fn parses_df_mount_points_including_spaces() {
        assert_eq!(
            mount_point_from_df_line("/dev/sda1  1024  512  512  50%  /").as_deref(),
            Some("/")
        );
        assert_eq!(
            mount_point_from_df_line("//nas/share 2048 1 2047 1% /mnt/my share").as_deref(),
            Some("/mnt/my share")
        );
        assert_eq!(mount_point_from_df_line("garbage"), None);
    }

    #[test]
    fn selection_excludes_subtree_of_unchecked_parent() {
        let mut home = Node::new("/home".into(), true);
        home.children = Some(vec![Node::new("/home/alice".into(), true)]);
        let mut root = Node::new("/".into(), true);
        root.children = Some(vec![Node::new("/boot".into(), true)]);
        let mut nodes = vec![root, home];
        nodes[1].checked = false;
        assert_eq!(selected_paths(&nodes), vec!["/", "/boot"]);
    }

    #[test]
    fn find_mut_locates_nested_nodes() {
        let mut usr = Node::new("/usr".into(), true);
        usr.children = Some(vec![Node::new("/usr/local".into(), true)]);
        let mut nodes = vec![Node::new("/".into(), true), usr];
        nodes[1].children.as_mut().unwrap()[0].loading = true;
        assert!(find_mut(&mut nodes, "/usr/local").unwrap().loading);
        assert!(find_mut(&mut nodes, "/usr/nope").is_none());
    }
}
