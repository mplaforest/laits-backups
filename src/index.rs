//! Directory index: remote walk, parsing, and the MariaDB store.

use crate::browse::SKIPPED_PATHS;
use crate::config::Server;
use crate::ssh;

/// One directory found by a walk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirRow {
    pub path: String,
    pub parent: String,
    /// Levels below the mount point; a direct child of the mount is 1.
    pub depth: u32,
}

/// Remote command listing directories up to 4 levels below `mount`, staying on
/// that filesystem. Output is NUL-separated.
pub fn walk_command(mount: &str) -> String {
    format!(
        "find {} -xdev -mindepth 1 -maxdepth 4 -type d -print0",
        ssh::shell_quote(mount)
    )
}

/// Parse `find -print0` output for `mount` into rows, sorted by path.
pub fn parse_walk_output(mount: &str, out: &str) -> Vec<DirRow> {
    let mut rows: Vec<DirRow> = out
        .split('\0')
        .filter(|s| !s.is_empty())
        .filter(|p| is_under(mount, p) && !is_skipped(p))
        .map(|p| DirRow {
            path: p.to_string(),
            parent: parent_of(p),
            depth: depth_below(mount, p),
        })
        .collect();
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    rows
}

/// True when `path` is `root` or lies beneath it, on a component boundary.
fn is_under(root: &str, path: &str) -> bool {
    if root == "/" {
        return path.starts_with('/');
    }
    path == root || (path.starts_with(root) && path.as_bytes().get(root.len()) == Some(&b'/'))
}

fn is_skipped(path: &str) -> bool {
    SKIPPED_PATHS
        .iter()
        .any(|s| path == *s || (path.starts_with(s) && path.as_bytes().get(s.len()) == Some(&b'/')))
}

fn parent_of(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => path[..i].to_string(),
    }
}

fn depth_below(mount: &str, path: &str) -> u32 {
    let rest = if mount == "/" { &path[1..] } else { &path[mount.len()..] };
    rest.split('/').filter(|c| !c.is_empty()).count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_command_is_shell_safe_and_bounded() {
        let cmd = walk_command("/mnt/my share");
        assert_eq!(
            cmd,
            "find '/mnt/my share' -xdev -mindepth 1 -maxdepth 4 -type d -print0"
        );
    }

    #[test]
    fn parse_keeps_spaces_quotes_and_newlines_in_names() {
        let out = "/data/a b\0/data/it's\0/data/x\ny\0";
        let rows = parse_walk_output("/data", out);
        let paths: Vec<&str> = rows.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, vec!["/data/a b", "/data/it's", "/data/x\ny"]);
    }

    #[test]
    fn parse_computes_parent_and_depth() {
        let rows = parse_walk_output("/", "/usr\0/usr/local\0/usr/local/bin\0");
        assert_eq!(rows[2].parent, "/usr/local");
        assert_eq!(rows[2].depth, 3);
        assert_eq!(rows[0].parent, "/");
        assert_eq!(rows[0].depth, 1);
    }

    #[test]
    fn parse_drops_skipped_and_out_of_mount_paths() {
        let rows = parse_walk_output("/", "/proc\0/proc/1\0/sys\0/home\0");
        let paths: Vec<&str> = rows.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, vec!["/home"]);
    }
}
