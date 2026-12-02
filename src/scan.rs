//! Disk scanning, system-path protection and group classification.

use std::collections::{HashMap, HashSet};
use std::os::macos::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// `SF_RESTRICTED` from <sys/stat.h>: the file is protected by SIP.
const SF_RESTRICTED: u32 = 0x0008_0000;

/// Paths (and everything under them) that are never deletable.
const PROTECTED_TREES: &[&str] = &[
    "/System", "/bin", "/sbin", "/usr", "/private", "/Library", "/dev", "/cores", "/etc", "/var", "/tmp",
];
/// Same, relative to $HOME.
const PROTECTED_HOME_TREES: &[&str] = &[
    "Library/Keychains",
    "Library/Mobile Documents", // iCloud Drive: deleting here deletes in the cloud
    "Library/CloudStorage",     // Dropbox, Google Drive, OneDrive...
    "Library/Mail",
    "Library/Messages",
    "Library/Preferences",
    "Library/Accounts",
    "Pictures/Photos Library.photoslibrary",
];
/// Exactly these paths are protected (their children are fine).
const PROTECTED_EXACT_HOME: &[&str] = &["", "Library", "Library/Application Support", "Library/Containers", ".Trash"];
/// Never descended into when scanning "/": other volumes and firmlinked duplicates.
const SKIP_MOUNTS: &[&str] = &["/System/Volumes", "/Volumes", "/dev", "/net", "/home", "/cores"];

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/".into())
}

/// True if deleting `path` could break macOS or lose cloud/account data.
pub fn is_protected(path: &Path, home: &Path) -> bool {
    if path == Path::new("/") || path == Path::new("/Applications") || path == Path::new("/Users") {
        return true;
    }
    if path.starts_with("/usr/local") {
        return false;
    }
    if PROTECTED_TREES.iter().any(|p| path.starts_with(p)) {
        return true;
    }
    if let Ok(rel) = path.strip_prefix(home) {
        if PROTECTED_EXACT_HOME.iter().any(|p| rel == Path::new(p)) {
            return true;
        }
        return PROTECTED_HOME_TREES.iter().any(|p| rel.starts_with(p));
    }
    // Outside $HOME and /Applications (other users, /opt...) is read-only.
    !path.starts_with("/Applications")
}

pub fn is_sip_restricted(path: &Path) -> bool {
    std::fs::symlink_metadata(path).map(|m| m.st_flags() & SF_RESTRICTED != 0).unwrap_or(false)
}

pub fn can_delete(path: &Path, home: &Path) -> bool {
    !is_protected(path, home) && !is_sip_restricted(path)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Group {
    System,
    Apps,
    Library,
    Dev,
    Media,
    Documents,
    Other,
    Trash,
    Free,
}

impl Group {
    /// Order used by the grid and the per-group totals array.
    pub const ALL: [Group; 9] = [
        Group::System,
        Group::Apps,
        Group::Library,
        Group::Dev,
        Group::Media,
        Group::Documents,
        Group::Other,
        Group::Trash,
        Group::Free,
    ];

    pub fn idx(self) -> usize {
        Group::ALL.iter().position(|g| *g == self).unwrap()
    }

    pub fn label(self) -> &'static str {
        match self {
            Group::System => "Sistema y otros",
            Group::Apps => "Aplicaciones",
            Group::Library => "Datos de apps",
            Group::Dev => "Desarrollo y cachés",
            Group::Media => "Fotos, música y video",
            Group::Documents => "Documentos y descargas",
            Group::Other => "Otros archivos",
            Group::Trash => "Papelera",
            Group::Free => "Libre",
        }
    }

    pub fn rgb(self) -> [u8; 3] {
        match self {
            Group::System => [0x6e, 0x77, 0x81],
            Group::Apps => [0x82, 0x50, 0xdf],
            Group::Library => [0x21, 0x8b, 0xff],
            Group::Dev => [0xe1, 0x6f, 0x24],
            Group::Media => [0xdb, 0x61, 0xa2],
            Group::Documents => [0x2d, 0xa4, 0x4e],
            Group::Other => [0xd4, 0xa7, 0x2c],
            Group::Trash => [0xcf, 0x22, 0x2e],
            Group::Free => [0x2d, 0x33, 0x3b],
        }
    }
}

const DEV_HOME: &[&str] = &[
    "Library/Caches",
    "Library/Developer",
    "Library/pnpm",
    ".npm",
    ".pnpm-store",
    ".bun",
    ".cargo",
    ".rustup",
    ".gradle",
    ".m2",
    ".pub-cache",
    ".cache",
    ".cocoapods",
    ".nvm",
    ".docker",
    "go",
    "miniconda3",
    "anaconda3",
    "Library/Containers/com.docker.docker",
];
const DEV_DIR_NAMES: &[&str] = &["node_modules", ".venv", "__pycache__", "DerivedData", ".gradle"];

pub fn classify(path: &Path, home: &Path) -> Group {
    let Ok(rel) = path.strip_prefix(home) else {
        return if path.starts_with("/Applications") { Group::Apps } else { Group::System };
    };
    if rel.starts_with(".Trash") {
        return Group::Trash;
    }
    if DEV_HOME.iter().any(|p| rel.starts_with(p))
        || rel.components().any(|c| DEV_DIR_NAMES.iter().any(|n| c.as_os_str() == *n))
    {
        return Group::Dev;
    }
    if rel.starts_with("Applications") {
        return Group::Apps;
    }
    if rel.starts_with("Library") {
        return Group::Library;
    }
    if ["Pictures", "Movies", "Music"].iter().any(|p| rel.starts_with(p)) {
        return Group::Media;
    }
    if ["Documents", "Desktop", "Downloads"].iter().any(|p| rel.starts_with(p)) {
        return Group::Documents;
    }
    Group::Other
}

/// Bytes actually allocated on disk (APFS clones/sparse files report less than `len`).
pub fn allocated(m: &std::fs::Metadata) -> u64 {
    m.st_blocks() * 512
}

/// Per-directory sizes are kept this many levels below each scan root;
/// deeper files roll up into their ancestor at the cap.
// ponytail: depth cap bounds memory on huge trees; raise it if users want to drill deeper.
const MAX_DEPTH: usize = 9;

/// Files at least this big get their own row; smaller ones only count toward their folder.
const BIG_FILE: u64 = 50_000_000;

#[derive(Default)]
pub struct Scan {
    /// Sizes of directories, plus files >= BIG_FILE.
    pub dirs: HashMap<PathBuf, u64>,
    pub groups: [u64; 9],
    pub disk_total: u64,
    pub disk_free: u64,
    pub roots: Vec<PathBuf>,
    pub errors: u64,
}

impl Scan {
    pub fn size(&self, p: &Path) -> u64 {
        self.dirs.get(p).copied().unwrap_or(0)
    }

    /// Immediate children of `dir` that we have sizes for, biggest first.
    pub fn children(&self, dir: &Path) -> Vec<(PathBuf, u64)> {
        let mut v: Vec<_> = self
            .dirs
            .iter()
            .filter(|(p, _)| p.parent() == Some(dir))
            .map(|(p, s)| (p.clone(), *s))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v
    }

    /// Biggest top-most entries of a group (whose parent belongs to another group).
    pub fn group_items(&self, g: Group, home: &Path, limit: usize) -> Vec<(PathBuf, u64)> {
        let mut v: Vec<_> = self
            .dirs
            .iter()
            .filter(|(p, _)| {
                classify(p, home) == g
                    && p.parent().is_none_or(|parent| !self.dirs.contains_key(parent) || classify(parent, home) != g)
            })
            .map(|(p, s)| (p.clone(), *s))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v.truncate(limit);
        v
    }

    /// Bookkeeping after `path` was deleted, without rescanning.
    // ponytail: the whole size is charged to path's own group; a folder spanning groups
    // leaves the grid slightly off until the next rescan.
    pub fn forget(&mut self, path: &Path, home: &Path) {
        let size = self.size(path);
        for a in path.ancestors().skip(1) {
            if let Some(s) = self.dirs.get_mut(a) {
                *s = s.saturating_sub(size);
            }
        }
        self.dirs.retain(|p, _| !p.starts_with(path));
        let g = classify(path, home).idx();
        self.groups[g] = self.groups[g].saturating_sub(size);
        self.disk_free += size;
    }

    /// Bytes used that we did not scan (system volume, other users, snapshots, purgeable).
    pub fn recompute_system(&mut self) {
        let used = self.disk_total.saturating_sub(self.disk_free);
        let scanned: u64 = Group::ALL
            .iter()
            .filter(|g| !matches!(g, Group::System | Group::Free))
            .map(|g| self.groups[g.idx()])
            .sum();
        self.groups[Group::System.idx()] = used.saturating_sub(scanned);
        self.groups[Group::Free.idx()] = self.disk_free;
    }
}

/// Moves `path` to the Trash or deletes it for good. Refuses protected paths no matter
/// what the UI allowed: this is the last line of defence.
pub fn remove(path: &Path, home: &Path, to_trash: bool) -> Result<(), String> {
    if !can_delete(path, home) {
        return Err(format!("{}: protegido, no se toca", path.display()));
    }
    let r = if to_trash {
        trash::delete(path).map_err(|e| e.to_string())
    } else if path.is_dir() && !path.is_symlink() {
        std::fs::remove_dir_all(path).map_err(|e| e.to_string())
    } else {
        std::fs::remove_file(path).map_err(|e| e.to_string())
    };
    r.map_err(|e| format!("{}: {e}", path.display()))
}

pub fn disk_space() -> (u64, u64) {
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::statfs(c"/".as_ptr(), &mut s) } == 0;
    if !ok {
        return (0, 0);
    }
    let bs = s.f_bsize as u64;
    (s.f_blocks * bs, s.f_bavail * bs)
}

/// Each walk gets its own thread pool: jwalk's shared default pool returns an error
/// (an empty walk) when another walk keeps it busy for over a second.
fn own_pool() -> jwalk::Parallelism {
    jwalk::Parallelism::RayonNewPool(0)
}

/// Size of one tree, deduplicating hard links. Used for language caches.
pub fn tree_size(root: &Path) -> u64 {
    let mut seen = HashSet::new();
    jwalk::WalkDir::new(root)
        .parallelism(own_pool())
        .skip_hidden(false)
        .follow_links(false)
        .into_iter()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| !m.is_dir() && (m.st_nlink() <= 1 || seen.insert((m.st_dev(), m.st_ino()))))
        .map(|m| allocated(&m))
        .sum()
}

/// Walk `roots`, never entering protected paths (unless `include_system`), SIP-restricted
/// dirs or other volumes. `progress` receives the running byte count.
pub fn scan(include_system: bool, progress: &AtomicU64) -> Scan {
    let home = home();
    let roots: Vec<PathBuf> =
        if include_system { vec!["/".into()] } else { vec![home.clone(), "/Applications".into()] };
    let mut out = Scan { roots: roots.clone(), ..Default::default() };
    let mut seen_links = HashSet::new();

    for root in &roots {
        let root_depth = root.components().count();
        let home_c = home.clone();
        let walker = jwalk::WalkDir::new(root).parallelism(own_pool()).skip_hidden(false).follow_links(false).process_read_dir(
            move |_, _, _, children| {
                children.retain(|c| {
                    let Ok(c) = c else { return true };
                    let p = c.path();
                    !SKIP_MOUNTS.iter().any(|m| p.starts_with(m))
                        && (include_system || !(c.file_type.is_dir() && skip_when_safe(&p, &home_c)))
                });
            },
        );
        for entry in walker {
            let Ok(e) = entry else {
                out.errors += 1;
                continue;
            };
            if e.file_type.is_dir() {
                continue;
            }
            let Ok(m) = e.metadata() else {
                out.errors += 1;
                continue;
            };
            if m.st_nlink() > 1 && !seen_links.insert((m.st_dev(), m.st_ino())) {
                continue;
            }
            let size = allocated(&m);
            let path = e.path();
            out.groups[classify(&path, &home).idx()] += size;
            if size >= BIG_FILE && path.components().count() <= root_depth + MAX_DEPTH {
                out.dirs.insert(path.clone(), size);
            }
            for a in path.ancestors().skip(1) {
                let depth = a.components().count();
                if depth < root_depth {
                    break;
                }
                if depth <= root_depth + MAX_DEPTH {
                    *out.dirs.entry(a.to_path_buf()).or_default() += size;
                }
            }
            progress.fetch_add(size, Ordering::Relaxed);
        }
    }
    (out.disk_total, out.disk_free) = disk_space();
    out.recompute_system();
    out
}

/// In safe mode, don't even read protected trees or SIP-restricted dirs.
fn skip_when_safe(p: &Path, home: &Path) -> bool {
    let protected_tree = match p.strip_prefix(home) {
        Ok(rel) => PROTECTED_HOME_TREES.iter().any(|t| rel.starts_with(t)),
        Err(_) => is_protected(p, home) && p != Path::new("/Applications"),
    };
    protected_tree || is_sip_restricted(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protection_rules() {
        let h = Path::new("/Users/test");
        for p in ["/System/Library", "/usr/bin", "/Library/Extensions", "/Users/test", "/Users/test/Library",
            "/Users/test/Library/Keychains/login.keychain-db", "/Users/test/Library/Mobile Documents/x",
            "/Applications", "/", "/Users/other/Documents"]
        {
            assert!(is_protected(Path::new(p), h), "{p} should be protected");
        }
        for p in ["/Users/test/Library/Caches/foo", "/Users/test/Downloads/a.zip", "/Applications/Foo.app",
            "/usr/local/lib/x", "/Users/test/code/app/node_modules"]
        {
            assert!(!is_protected(Path::new(p), h), "{p} should be deletable");
        }
    }

    #[test]
    fn classification() {
        let h = Path::new("/Users/test");
        let c = |p: &str| classify(Path::new(p), h);
        assert_eq!(c("/Users/test/code/app/node_modules/x/y.js"), Group::Dev);
        assert_eq!(c("/Users/test/Library/Caches/com.foo"), Group::Dev);
        assert_eq!(c("/Users/test/Library/Application Support/x"), Group::Library);
        assert_eq!(c("/Users/test/Downloads/a.dmg"), Group::Documents);
        assert_eq!(c("/Users/test/.Trash/a"), Group::Trash);
        assert_eq!(c("/Applications/Foo.app"), Group::Apps);
        assert_eq!(c("/opt/homebrew"), Group::System);
    }

    #[test]
    fn remove_refuses_protected() {
        let h = home();
        assert!(remove(Path::new("/System/Library/CoreServices"), &h, false).is_err());
        assert!(remove(&h.join("Library/Keychains"), &h, true).is_err());
        assert!(Path::new("/System/Library/CoreServices").exists());
    }

    #[test]
    fn hard_links_count_once() {
        let dir = std::env::temp_dir().join(format!("freedom-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), vec![1u8; 100_000]).unwrap();
        std::fs::hard_link(dir.join("a"), dir.join("b")).unwrap();
        let size = tree_size(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!((100_000..=110_000).contains(&size), "got {size}");
    }
}
