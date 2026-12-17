//! Content that every architecture's system holds identically, so a medium can store it once.
//!
//! A multi-architecture medium carries one root filesystem per architecture. Most of the bytes in
//! those roots are not architecture specific (firmware blobs, locale data, documentation), so the
//! same file would otherwise be written once per architecture.

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Files smaller than this (16 KiB) are never split into shared layers: each costs a line
/// in the exclude list and a lookup at mount time, while files >= 16 KiB cover compressed
/// firmware blobs, kernel modules, and shared desktop/system libraries cleanly.
pub const MIN_SHARED_BYTES: u64 = 16 * 1024;

/// What must match, besides the content, for two files to be one shared file: the size, the
/// permission bits and the owner.
type Identity = (u64, u32, u32, u32);

#[cfg(unix)]
fn identity(m: &Metadata) -> Identity {
    use std::os::unix::fs::MetadataExt;
    (m.len(), m.mode(), m.uid(), m.gid())
}

/// Permission bits and owners do not exist off Unix; only the size can differ.
#[cfg(not(unix))]
fn identity(m: &Metadata) -> Identity {
    (m.len(), 0, 0, 0)
}

/// Regular files of at least [`MIN_SHARED_BYTES`] under `root`, by path relative to it, skipping
/// the top-level directories in `skip`. Symlinks are not followed and not listed.
fn candidates(root: &Path, skip: &[&str]) -> Result<BTreeMap<PathBuf, Identity>> {
    let mut found = BTreeMap::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let dir = root.join(&rel);
        for entry in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
            let entry = entry?;
            let child = rel.join(entry.file_name());
            if rel.as_os_str().is_empty() && skip.iter().any(|s| entry.file_name() == *s) {
                continue;
            }
            let meta = entry.metadata()?;
            if meta.is_dir() {
                stack.push(child);
            } else if meta.is_file() && meta.len() >= MIN_SHARED_BYTES {
                found.insert(child, identity(&meta));
            }
        }
    }
    Ok(found)
}

fn digest(path: &Path) -> Result<[u8; 32]> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hasher.finalize().into());
        }
        hasher.update(&buf[..n]);
    }
}

/// Paths, relative to each root, of the regular files that exist with the same content, size,
/// permissions and owner in every one of `roots`, sorted. Top-level directories named in `skip`
/// (the kernel and initramfs directory, which are stored per architecture) are left out.
///
/// With fewer than two roots nothing is shared and the result is empty.
pub fn shared_files(roots: &[&Path], skip: &[&str]) -> Result<Vec<PathBuf>> {
    shared_files_excluding(roots, skip, &BTreeSet::new())
}

/// Like [`shared_files`], omitting any relative paths already present in `exclude` (used by
/// multi-level squashfs deduplication so a file is emitted in at most one shared layer).
pub fn shared_files_excluding(
    roots: &[&Path],
    skip: &[&str],
    exclude: &BTreeSet<PathBuf>,
) -> Result<Vec<PathBuf>> {
    let Some((first, rest)) = roots.split_first() else {
        return Ok(Vec::new());
    };
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    let mut survivors = candidates(first, skip)?;
    if !exclude.is_empty() {
        survivors.retain(|path, _| !exclude.contains(path));
    }
    for root in rest {
        let others = candidates(root, skip)?;
        survivors.retain(|path, id| others.get(path) == Some(id));
    }
    let mut shared = Vec::new();
    for path in survivors.into_keys() {
        let want = digest(&first.join(&path))?;
        let mut same = true;
        for root in rest {
            if digest(&root.join(&path))? != want {
                same = false;
                break;
            }
        }
        if same {
            shared.push(path);
        }
    }
    Ok(shared)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("janus-shared-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Tree(dir)
        }

        fn file(&self, rel: &str, content: &[u8]) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content).unwrap();
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn big(byte: u8) -> Vec<u8> {
        vec![byte; MIN_SHARED_BYTES as usize]
    }

    #[test]
    fn a_file_with_the_same_content_in_every_root_is_shared() {
        let (a, b, c) = (
            Tree::new("same-a"),
            Tree::new("same-b"),
            Tree::new("same-c"),
        );
        for t in [&a, &b, &c] {
            t.file("lib/firmware/blob.bin", &big(7));
        }
        let got = shared_files(&[&a.0, &b.0, &c.0], &[]).unwrap();
        assert_eq!(got, vec![PathBuf::from("lib/firmware/blob.bin")]);
    }

    #[test]
    fn the_same_size_with_different_content_is_not_shared() {
        let (a, b) = (Tree::new("diff-a"), Tree::new("diff-b"));
        a.file("usr/bin/tool", &big(1));
        b.file("usr/bin/tool", &big(2));
        assert!(shared_files(&[&a.0, &b.0], &[]).unwrap().is_empty());
    }

    #[test]
    fn a_file_missing_from_one_root_is_not_shared() {
        let (a, b, c) = (
            Tree::new("miss-a"),
            Tree::new("miss-b"),
            Tree::new("miss-c"),
        );
        a.file("only/ab.bin", &big(3));
        b.file("only/ab.bin", &big(3));
        c.file("other.bin", &big(3));
        assert!(shared_files(&[&a.0, &b.0, &c.0], &[]).unwrap().is_empty());
    }

    #[test]
    fn small_files_are_not_shared() {
        let (a, b) = (Tree::new("small-a"), Tree::new("small-b"));
        a.file("etc/hostname", b"janus");
        b.file("etc/hostname", b"janus");
        assert!(shared_files(&[&a.0, &b.0], &[]).unwrap().is_empty());
    }

    #[test]
    fn skipped_top_level_directories_are_not_shared_but_nested_ones_of_that_name_are() {
        let (a, b) = (Tree::new("skip-a"), Tree::new("skip-b"));
        for t in [&a, &b] {
            t.file("boot/initramfs", &big(4));
            t.file("usr/share/boot/data.bin", &big(5));
        }
        let got = shared_files(&[&a.0, &b.0], &["boot"]).unwrap();
        assert_eq!(got, vec![PathBuf::from("usr/share/boot/data.bin")]);
    }

    #[test]
    fn nothing_is_shared_by_fewer_than_two_roots() {
        let a = Tree::new("one-a");
        a.file("lib/blob.bin", &big(6));
        assert!(shared_files(&[&a.0], &[]).unwrap().is_empty());
        assert!(shared_files(&[], &[]).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_files_with_different_permissions_are_not_shared() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let (a, b) = (Tree::new("perm-a"), Tree::new("perm-b"));
        for t in [&a, &b] {
            t.file("bin/real", &big(8));
            t.file("bin/modal", &big(9));
            symlink("real", t.0.join("bin/link")).unwrap();
        }
        fs::set_permissions(a.0.join("bin/modal"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(b.0.join("bin/modal"), fs::Permissions::from_mode(0o644)).unwrap();
        let got = shared_files(&[&a.0, &b.0], &[]).unwrap();
        assert_eq!(got, vec![PathBuf::from("bin/real")]);
    }

    #[test]
    fn excluded_paths_are_omitted_from_next_level() {
        let (a, b) = (Tree::new("excl-a"), Tree::new("excl-b"));
        for t in [&a, &b] {
            t.file("usr/share/global.bin", &big(1));
            t.file("usr/lib/per-arch.so", &big(2));
        }
        let mut excl = BTreeSet::new();
        excl.insert(PathBuf::from("usr/share/global.bin"));
        let got = shared_files_excluding(&[&a.0, &b.0], &[], &excl).unwrap();
        assert_eq!(got, vec![PathBuf::from("usr/lib/per-arch.so")]);
    }
}
