use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fuser::{
    BackgroundSession, FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate,
    ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite,
    ReplyXattr, Request, TimeOrNow,
};
use phone_connect_core::proto::{VfsEntry, VfsErrorCode};
use tracing::debug;

use crate::vfs::VfsClient;
use crate::vfs_cache::VfsCache;

/// Cache metadata & directory listings for 30s (invalidated immediately on any write/delete/rename)
/// so browsing folders in Dolphin is instant with 1 single RPC per folder!
const ATTR_TTL: Duration = Duration::from_secs(30);
const DIR_TTL: Duration = Duration::from_secs(30);
const NEG_TTL: Duration = Duration::from_secs(15);
const PID_CACHE_TTL: Duration = Duration::from_secs(10);

/// Background thumbnailers (kio_thumbnail, baloo, ffmpegthumbs) are allowed to preview
/// small image files up to 5 MB (cached on SSD for 3 days), while videos & files > 5 MB
/// are rejected immediately so browsing folders never stalls pulling gigabytes over Wi-Fi.
const THUMBNAIL_MAX_BYTES: u64 = 5 * 1024 * 1024;

const BLOCK_SIZE: u32 = 4096;
const DOLPHIN_MARKER: &str = "phone-connect-vfs-managed";

pub struct FuseMountHandle {
    session: Option<BackgroundSession>,
    mount_point: PathBuf,
}

impl FuseMountHandle {
    pub fn unmount(mut self) {
        if let Some(sess) = self.session.take() {
            drop(sess);
        }
        let _ = std::process::Command::new("fusermount3")
            .args(["-u", "-z"])
            .arg(&self.mount_point)
            .status();
        let _ = std::fs::remove_dir(&self.mount_point);
        remove_dolphin_places_entry(&self.mount_point);
    }
}

impl Drop for FuseMountHandle {
    fn drop(&mut self) {
        if let Some(sess) = self.session.take() {
            drop(sess);
        }
        let _ = std::process::Command::new("fusermount3")
            .args(["-u", "-z"])
            .arg(&self.mount_point)
            .status();
        remove_dolphin_places_entry(&self.mount_point);
    }
}

pub fn mount_phone_fuse(
    vfs: Arc<VfsClient>,
    cache: Arc<VfsCache>,
    rt: tokio::runtime::Handle,
    device_name: &str,
    read_only: bool,
) -> Result<(FuseMountHandle, String), String> {
    let safe_name = sanitize_mount_name(device_name);
    let base_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("phone-connect");
    let mount_point = base_dir.join(&safe_name);

    // Clear any stale mount from a previous crash before re-mounting
    let _ = std::process::Command::new("fusermount3")
        .args(["-u", "-z"])
        .arg(&mount_point)
        .status();
    std::fs::create_dir_all(&mount_point)
        .map_err(|e| format!("Không thể tạo thư mục mount {}: {e}", mount_point.display()))?;

    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };

    let fs = PhoneFuseFs::new(vfs, cache, rt, safe_name.clone(), uid, gid, read_only);
    let mut options = vec![
        MountOption::FSName(format!("phone-connect:{safe_name}")),
        MountOption::NoAtime,
        MountOption::DefaultPermissions,
    ];
    if read_only {
        options.push(MountOption::RO);
    }

    let session = fuser::spawn_mount2(fs, &mount_point, &options).map_err(|e| {
        format!(
            "Không thể gắn FUSE tại {} (kiểm tra gói fuse3 / /dev/fuse): {e}",
            mount_point.display()
        )
    })?;

    upsert_dolphin_places_entry(&mount_point, device_name);

    let display = mount_point.display().to_string();
    Ok((
        FuseMountHandle {
            session: Some(session),
            mount_point,
        },
        display,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallerKind {
    NormalApp,
    BackgroundPreviewer,
    BulkCopier,
}

struct CachedAttr {
    attr: FileAttr,
    modified_ms: u64,
    fetched_at: Instant,
}

struct CachedDir {
    entries: Vec<(u64, FileType, String)>,
    child_names: HashSet<String>,
    fetched_at: Instant,
}

struct InodeTable {
    next_ino: u64,
    ino_to_path: HashMap<u64, String>,
    path_to_ino: HashMap<String, u64>,
    attr_cache: HashMap<u64, CachedAttr>,
    dir_cache: HashMap<u64, CachedDir>,
    negative_cache: HashMap<String, Instant>,
    pid_cache: HashMap<u32, (CallerKind, Instant)>,
}

impl InodeTable {
    fn new() -> Self {
        let mut ino_to_path = HashMap::new();
        let mut path_to_ino = HashMap::new();
        ino_to_path.insert(1, String::new());
        path_to_ino.insert(String::new(), 1);
        Self {
            next_ino: 2,
            ino_to_path,
            path_to_ino,
            attr_cache: HashMap::new(),
            dir_cache: HashMap::new(),
            negative_cache: HashMap::new(),
            pid_cache: HashMap::new(),
        }
    }

    fn get_or_alloc(&mut self, path: &str) -> u64 {
        if let Some(&ino) = self.path_to_ino.get(path) {
            return ino;
        }
        let ino = self.next_ino;
        self.next_ino += 1;
        self.ino_to_path.insert(ino, path.to_string());
        self.path_to_ino.insert(path.to_string(), ino);
        ino
    }

    fn path_of(&self, ino: u64) -> Option<String> {
        self.ino_to_path.get(&ino).cloned()
    }

    fn ino_of(&self, path: &str) -> Option<u64> {
        self.path_to_ino.get(path).copied()
    }

    fn get_cached_attr(&self, ino: u64) -> Option<(FileAttr, u64)> {
        self.attr_cache.get(&ino).and_then(|c| {
            if c.fetched_at.elapsed() < ATTR_TTL {
                Some((c.attr, c.modified_ms))
            } else {
                None
            }
        })
    }

    fn put_attr(&mut self, ino: u64, attr: FileAttr, modified_ms: u64) {
        if let Some(p) = self.ino_to_path.get(&ino).cloned() {
            self.negative_cache.remove(&p);
        }
        self.attr_cache.insert(
            ino,
            CachedAttr {
                attr,
                modified_ms,
                fetched_at: Instant::now(),
            },
        );
    }

    fn get_cached_dir(&self, dir_ino: u64) -> Option<&CachedDir> {
        self.dir_cache
            .get(&dir_ino)
            .filter(|d| d.fetched_at.elapsed() < DIR_TTL)
    }

    fn put_dir(&mut self, dir_ino: u64, entries: Vec<(u64, FileType, String)>) {
        let child_names: HashSet<String> = entries.iter().map(|(_, _, n)| n.clone()).collect();
        self.dir_cache.insert(
            dir_ino,
            CachedDir {
                entries,
                child_names,
                fetched_at: Instant::now(),
            },
        );
    }

    fn is_negatively_cached(&self, path: &str) -> bool {
        self.negative_cache
            .get(path)
            .map(|t| t.elapsed() < NEG_TTL)
            .unwrap_or(false)
    }

    fn put_negative(&mut self, path: &str) {
        if self.negative_cache.len() > 2048 {
            self.negative_cache.retain(|_, t| t.elapsed() < NEG_TTL);
        }
        self.negative_cache.insert(path.to_string(), Instant::now());
    }

    fn invalidate(&mut self, ino: u64) {
        self.attr_cache.remove(&ino);
        self.dir_cache.remove(&ino);
    }

    fn invalidate_dir(&mut self, dir_ino: u64) {
        self.dir_cache.remove(&dir_ino);
    }

    fn invalidate_path(&mut self, path: &str) {
        self.negative_cache.remove(path);
        if let Some(&ino) = self.path_to_ino.get(path) {
            self.attr_cache.remove(&ino);
            self.dir_cache.remove(&ino);
        }
    }

    fn remove_path(&mut self, path: &str) {
        if let Some(ino) = self.path_to_ino.remove(path) {
            self.ino_to_path.remove(&ino);
            self.attr_cache.remove(&ino);
            self.dir_cache.remove(&ino);
        }
    }

    fn rename_prefix(&mut self, old_path: &str, new_path: &str) {
        self.remove_path(new_path);
        self.negative_cache.remove(new_path);

        let prefix = format!("{old_path}/");
        let updates: Vec<(u64, String)> = self
            .ino_to_path
            .iter()
            .filter_map(|(&ino, p)| {
                if p == old_path {
                    Some((ino, new_path.to_string()))
                } else if let Some(rest) = p.strip_prefix(&prefix) {
                    Some((ino, format!("{new_path}/{rest}")))
                } else {
                    None
                }
            })
            .collect();

        for (ino, updated) in updates {
            if let Some(prev) = self.ino_to_path.insert(ino, updated.clone()) {
                self.path_to_ino.remove(&prev);
            }
            self.path_to_ino.insert(updated, ino);
            self.attr_cache.remove(&ino);
            self.dir_cache.remove(&ino);
        }
    }

    fn classify_pid(&mut self, pid: u32) -> CallerKind {
        if let Some(&(kind, ts)) = self.pid_cache.get(&pid) {
            if ts.elapsed() < PID_CACHE_TTL {
                return kind;
            }
        }
        let kind = inspect_proc_caller(pid);
        if self.pid_cache.len() > 256 {
            self.pid_cache.retain(|_, (_, ts)| ts.elapsed() < PID_CACHE_TTL);
        }
        self.pid_cache.insert(pid, (kind, Instant::now()));
        kind
    }
}

struct PhoneFuseFs {
    vfs: Arc<VfsClient>,
    cache: Arc<VfsCache>,
    rt: tokio::runtime::Handle,
    device_key: String,
    inodes: RwLock<InodeTable>,
    uid: u32,
    gid: u32,
    read_only: bool,
}

impl PhoneFuseFs {
    fn new(
        vfs: Arc<VfsClient>,
        cache: Arc<VfsCache>,
        rt: tokio::runtime::Handle,
        device_key: String,
        uid: u32,
        gid: u32,
        read_only: bool,
    ) -> Self {
        Self {
            vfs,
            cache,
            rt,
            device_key,
            inodes: RwLock::new(InodeTable::new()),
            uid,
            gid,
            read_only,
        }
    }

    fn child_path(parent: &str, name: &str) -> String {
        if parent.is_empty() {
            name.to_string()
        } else {
            format!("{parent}/{name}")
        }
    }

    fn entry_to_attr(&self, ino: u64, entry: &VfsEntry) -> FileAttr {
        let ts = if entry.modified_ms > 0 {
            UNIX_EPOCH + Duration::from_millis(entry.modified_ms)
        } else {
            SystemTime::now()
        };
        let kind = if entry.is_dir {
            FileType::Directory
        } else {
            FileType::RegularFile
        };
        let perm = if entry.is_dir {
            if self.read_only || entry.read_only {
                0o555
            } else {
                0o755
            }
        } else if self.read_only || entry.read_only {
            0o444
        } else {
            0o644
        };
        let blocks = (entry.size_bytes + 511) / 512;
        FileAttr {
            ino,
            size: entry.size_bytes,
            blocks,
            atime: ts,
            mtime: ts,
            ctime: ts,
            crtime: ts,
            kind,
            perm,
            nlink: if entry.is_dir { 2 } else { 1 },
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: BLOCK_SIZE,
            flags: 0,
        }
    }

    fn root_attr(&self) -> FileAttr {
        let now = SystemTime::now();
        FileAttr {
            ino: 1,
            size: 0,
            blocks: 0,
            atime: now,
            mtime: now,
            ctime: now,
            crtime: now,
            kind: FileType::Directory,
            perm: if self.read_only { 0o555 } else { 0o755 },
            nlink: 2,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: BLOCK_SIZE,
            flags: 0,
        }
    }

    /// Returns `(path, size_bytes, modified_ms)` for an inode, hitting RAM cache first.
    fn resolve_file_meta(&self, ino: u64) -> Result<(String, u64, u64), VfsErrorCode> {
        let (path, cached) = {
            let table = self.inodes.read().unwrap();
            let path = table.path_of(ino).ok_or(VfsErrorCode::VfsErrorNotFound)?;
            let cached = table.get_cached_attr(ino);
            (path, cached)
        };
        if let Some((attr, modified_ms)) = cached {
            return Ok((path, attr.size, modified_ms));
        }
        let entry = self.rt.block_on(self.vfs.stat(&path))?;
        let attr = self.entry_to_attr(ino, &entry);
        self.inodes
            .write()
            .unwrap()
            .put_attr(ino, attr, entry.modified_ms);
        Ok((path, entry.size_bytes, entry.modified_ms))
    }

    fn caller_kind(&self, req: &Request<'_>) -> CallerKind {
        self.inodes.write().unwrap().classify_pid(req.pid())
    }
}

/// Immediately reject noisy Linux/KDE virtual probe files so Dolphin never stalls
/// asking Android for `.directory`, `.Trash-1000`, `.hidden`, etc.
fn is_virtual_probe_name(name: &str) -> bool {
    matches!(
        name,
        ".directory"
            | ".hidden"
            | ".Trash"
            | ".xdg-volume-info"
            | "autorun.inf"
            | "desktop.ini"
            | ".DS_Store"
            | ".Spotlight-V100"
            | ".fseventsd"
    ) || name.starts_with(".Trash-")
        || name.starts_with("._")
}

/// Checks whether a filename is a lightweight image format eligible for Dolphin thumbnails.
fn is_thumbnail_image_path(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some("jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "heic" | "avif")
    )
}

/// Inspects `/proc/<pid>/comm` and `/proc/<pid>/cmdline` to distinguish:
/// - Background previewers/indexers (`kio_thumbnail`, `baloo`, `ffmpegthumbs`, `tumblerd`)
/// - Bulk file copiers (`cp`, `mv`, `rsync`, `kioworker file.so`)
/// - Normal user applications (`gwenview`, `vlc`, `okular`, `dolphin`, etc.)
fn inspect_proc_caller(pid: u32) -> CallerKind {
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let cmdline_raw = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let cmdline = String::from_utf8_lossy(&cmdline_raw)
        .replace('\0', " ")
        .to_ascii_lowercase();

    if comm.starts_with("baloo")
        || comm.contains("thumbnail")
        || comm.contains("ffmpegthumb")
        || comm.contains("tumblerd")
        || comm.contains("kfilemetadata")
        || ((comm.contains("kioworker") || comm.contains("kioslave"))
            && (cmdline.contains("thumbnail") || cmdline.contains("ffmpegthumb")))
    {
        return CallerKind::BackgroundPreviewer;
    }

    if matches!(comm.as_str(), "cp" | "mv" | "rsync")
        || ((comm.contains("kioworker") || comm.contains("kioslave"))
            && cmdline.contains("file.so"))
    {
        return CallerKind::BulkCopier;
    }

    CallerKind::NormalApp
}

fn should_allow_previewer(path: &str, size_bytes: u64) -> bool {
    size_bytes <= THUMBNAIL_MAX_BYTES && is_thumbnail_image_path(path)
}

fn vfs_err_to_errno(code: VfsErrorCode) -> libc::c_int {
    match code {
        VfsErrorCode::VfsErrorNone => 0,
        VfsErrorCode::VfsErrorNotFound => libc::ENOENT,
        VfsErrorCode::VfsErrorPermissionDenied => libc::EACCES,
        VfsErrorCode::VfsErrorAlreadyExists => libc::EEXIST,
        VfsErrorCode::VfsErrorNotADirectory => libc::ENOTDIR,
        VfsErrorCode::VfsErrorIsADirectory => libc::EISDIR,
        VfsErrorCode::VfsErrorNotEmpty => libc::ENOTEMPTY,
        VfsErrorCode::VfsErrorReadOnly => libc::EROFS,
        VfsErrorCode::VfsErrorInvalidPath => libc::EINVAL,
        VfsErrorCode::VfsErrorIo => libc::EIO,
    }
}

impl Filesystem for PhoneFuseFs {
    fn lookup(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let Some(name_str) = name.to_str() else {
            reply.error(libc::EINVAL);
            return;
        };

        // 1. Short-circuit noisy KDE/Linux virtual files in 0ms
        if is_virtual_probe_name(name_str) {
            reply.error(libc::ENOENT);
            return;
        }

        let full_path = {
            let table = self.inodes.read().unwrap();
            let Some(parent_path) = table.path_of(parent) else {
                reply.error(libc::ENOENT);
                return;
            };
            let full = Self::child_path(&parent_path, name_str);

            // 2. If parent directory listing is fresh in RAM, answer hit OR miss in 0ms!
            if let Some(dir) = table.get_cached_dir(parent) {
                if !dir.child_names.contains(name_str) {
                    reply.error(libc::ENOENT);
                    return;
                }
                if let Some(child_ino) = table.ino_of(&full) {
                    if let Some((attr, _)) = table.get_cached_attr(child_ino) {
                        reply.entry(&ATTR_TTL, &attr, 0);
                        return;
                    }
                }
            }

            // 3. Negative cache hit -> 0ms
            if table.is_negatively_cached(&full) {
                reply.error(libc::ENOENT);
                return;
            }
            full
        };

        // 4. Fallback to Android stat RPC
        match self.rt.block_on(self.vfs.stat(&full_path)) {
            Ok(entry) => {
                let mut table = self.inodes.write().unwrap();
                let ino = table.get_or_alloc(&full_path);
                let attr = self.entry_to_attr(ino, &entry);
                table.put_attr(ino, attr, entry.modified_ms);
                reply.entry(&ATTR_TTL, &attr, 0);
            }
            Err(code) => {
                if code == VfsErrorCode::VfsErrorNotFound {
                    self.inodes.write().unwrap().put_negative(&full_path);
                }
                reply.error(vfs_err_to_errno(code));
            }
        }
    }

    fn getattr(&mut self, _req: &Request<'_>, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        if ino == 1 {
            reply.attr(&ATTR_TTL, &self.root_attr());
            return;
        }
        {
            let table = self.inodes.read().unwrap();
            if let Some((cached, _)) = table.get_cached_attr(ino) {
                reply.attr(&ATTR_TTL, &cached);
                return;
            }
        }
        let path = match self.inodes.read().unwrap().path_of(ino) {
            Some(p) => p,
            None => {
                reply.error(libc::ENOENT);
                return;
            }
        };
        match self.rt.block_on(self.vfs.stat(&path)) {
            Ok(entry) => {
                let attr = self.entry_to_attr(ino, &entry);
                self.inodes
                    .write()
                    .unwrap()
                    .put_attr(ino, attr, entry.modified_ms);
                reply.attr(&ATTR_TTL, &attr);
            }
            Err(code) => reply.error(vfs_err_to_errno(code)),
        }
    }

    fn getxattr(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        _name: &OsStr,
        _size: u32,
        reply: ReplyXattr,
    ) {
        reply.error(libc::ENODATA);
    }

    fn listxattr(&mut self, _req: &Request<'_>, _ino: u64, size: u32, reply: ReplyXattr) {
        if size == 0 {
            reply.size(0);
        } else {
            reply.data(&[]);
        }
    }

    fn setattr(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        _mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<u64>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        if ino == 1 {
            reply.attr(&ATTR_TTL, &self.root_attr());
            return;
        }
        let path = match self.inodes.read().unwrap().path_of(ino) {
            Some(p) => p,
            None => {
                reply.error(libc::ENOENT);
                return;
            }
        };
        if let Some(new_size) = size {
            if self.read_only {
                reply.error(libc::EROFS);
                return;
            }
            if let Err(code) = self.rt.block_on(self.vfs.truncate(&path, new_size)) {
                reply.error(vfs_err_to_errno(code));
                return;
            }
            self.inodes.write().unwrap().invalidate(ino);
            self.rt.block_on(self.cache.invalidate_stream());
        }
        match self.rt.block_on(self.vfs.stat(&path)) {
            Ok(entry) => {
                let attr = self.entry_to_attr(ino, &entry);
                self.inodes
                    .write()
                    .unwrap()
                    .put_attr(ino, attr, entry.modified_ms);
                reply.attr(&ATTR_TTL, &attr);
            }
            Err(code) => reply.error(vfs_err_to_errno(code)),
        }
    }

    fn readdir(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        // 1. Serve immediately from 30s RAM directory cache if fresh!
        let cached_entries = {
            let table = self.inodes.read().unwrap();
            table.get_cached_dir(ino).map(|d| d.entries.clone())
        };

        let entries_list = if let Some(list) = cached_entries {
            list
        } else {
            let dir_path = match self.inodes.read().unwrap().path_of(ino) {
                Some(p) => p,
                None => {
                    reply.error(libc::ENOENT);
                    return;
                }
            };

            let entries = match self.rt.block_on(self.vfs.list_dir(&dir_path)) {
                Ok(list) => list,
                Err(code) => {
                    reply.error(vfs_err_to_errno(code));
                    return;
                }
            };

            let mut full_list: Vec<(u64, FileType, String)> = Vec::with_capacity(entries.len() + 2);
            full_list.push((ino, FileType::Directory, ".".to_string()));
            full_list.push((1, FileType::Directory, "..".to_string()));

            {
                let mut table = self.inodes.write().unwrap();
                for entry in &entries {
                    let child = Self::child_path(&dir_path, &entry.name);
                    let child_ino = table.get_or_alloc(&child);
                    let attr = self.entry_to_attr(child_ino, entry);
                    table.put_attr(child_ino, attr, entry.modified_ms);
                    full_list.push((child_ino, attr.kind, entry.name.clone()));
                }
                table.put_dir(ino, full_list.clone());
            }
            full_list
        };

        for (idx, (child_ino, kind, name)) in
            entries_list.into_iter().enumerate().skip(offset as usize)
        {
            if reply.add(child_ino, (idx + 1) as i64, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn open(&mut self, req: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        let wants_write = (flags & (libc::O_WRONLY | libc::O_RDWR | libc::O_TRUNC)) != 0;
        if wants_write && self.read_only {
            reply.error(libc::EROFS);
            return;
        }

        // Block background thumbnailer / indexer on videos & files > 5 MB while allowing small image thumbnails
        if !wants_write && self.caller_kind(req) == CallerKind::BackgroundPreviewer {
            if let Ok((path, size_bytes, _)) = self.resolve_file_meta(ino) {
                if !should_allow_previewer(&path, size_bytes) {
                    debug!(path = %path, size_bytes, "Blocked background previewer on large/non-image file");
                    reply.error(libc::EACCES);
                    return;
                }
            }
        }

        if (flags & libc::O_TRUNC) != 0 {
            if let Some(path) = self.inodes.read().unwrap().path_of(ino) {
                if let Err(code) = self.rt.block_on(self.vfs.truncate(&path, 0)) {
                    reply.error(vfs_err_to_errno(code));
                    return;
                }
                self.inodes.write().unwrap().invalidate(ino);
                self.rt.block_on(self.cache.invalidate_stream());
            }
        }
        reply.opened(0, 0);
    }

    fn read(
        &mut self,
        req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        if offset < 0 {
            reply.error(libc::EINVAL);
            return;
        }
        let (path, size_bytes, modified_ms) = match self.resolve_file_meta(ino) {
            Ok(meta) => meta,
            Err(code) => {
                reply.error(vfs_err_to_errno(code));
                return;
            }
        };

        let caller = self.caller_kind(req);
        if caller == CallerKind::BackgroundPreviewer && !should_allow_previewer(&path, size_bytes) {
            reply.error(libc::EACCES);
            return;
        }

        let bypass_disk_cache = caller == CallerKind::BulkCopier;
        match self.rt.block_on(self.cache.read_range(
            &self.vfs,
            &self.device_key,
            &path,
            size_bytes,
            modified_ms,
            offset as u64,
            size,
            bypass_disk_cache,
        )) {
            Ok(bytes) => reply.data(&bytes),
            Err(code) => reply.error(vfs_err_to_errno(code)),
        }
    }

    fn write(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        data: &[u8],
        _write_flags: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyWrite,
    ) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        if offset < 0 {
            reply.error(libc::EINVAL);
            return;
        }
        let path = match self.inodes.read().unwrap().path_of(ino) {
            Some(p) => p,
            None => {
                reply.error(libc::ENOENT);
                return;
            }
        };
        match self
            .rt
            .block_on(self.vfs.write(&path, offset as u64, data, true, false))
        {
            Ok(written) => {
                self.inodes.write().unwrap().invalidate(ino);
                self.rt.block_on(self.cache.invalidate_stream());
                reply.written(written);
            }
            Err(code) => reply.error(vfs_err_to_errno(code)),
        }
    }

    fn create(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        _flags: i32,
        reply: ReplyCreate,
    ) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let Some(name_str) = name.to_str() else {
            reply.error(libc::EINVAL);
            return;
        };
        let parent_path = match self.inodes.read().unwrap().path_of(parent) {
            Some(p) => p,
            None => {
                reply.error(libc::ENOENT);
                return;
            }
        };
        let full_path = Self::child_path(&parent_path, name_str);
        match self.rt.block_on(self.vfs.create(&full_path)) {
            Ok(entry) => {
                let mut table = self.inodes.write().unwrap();
                let ino = table.get_or_alloc(&full_path);
                let attr = self.entry_to_attr(ino, &entry);
                table.put_attr(ino, attr, entry.modified_ms);
                table.invalidate_dir(parent);
                reply.created(&ATTR_TTL, &attr, 0, 0, 0);
            }
            Err(code) => reply.error(vfs_err_to_errno(code)),
        }
    }

    fn mkdir(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        reply: ReplyEntry,
    ) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let Some(name_str) = name.to_str() else {
            reply.error(libc::EINVAL);
            return;
        };
        let parent_path = match self.inodes.read().unwrap().path_of(parent) {
            Some(p) => p,
            None => {
                reply.error(libc::ENOENT);
                return;
            }
        };
        let full_path = Self::child_path(&parent_path, name_str);
        match self.rt.block_on(self.vfs.mkdir(&full_path)) {
            Ok(entry) => {
                let mut table = self.inodes.write().unwrap();
                let ino = table.get_or_alloc(&full_path);
                let attr = self.entry_to_attr(ino, &entry);
                table.put_attr(ino, attr, entry.modified_ms);
                table.invalidate_dir(parent);
                reply.entry(&ATTR_TTL, &attr, 0);
            }
            Err(code) => reply.error(vfs_err_to_errno(code)),
        }
    }

    fn unlink(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let Some(name_str) = name.to_str() else {
            reply.error(libc::EINVAL);
            return;
        };
        let parent_path = match self.inodes.read().unwrap().path_of(parent) {
            Some(p) => p,
            None => {
                reply.error(libc::ENOENT);
                return;
            }
        };
        let full_path = Self::child_path(&parent_path, name_str);
        match self.rt.block_on(self.vfs.delete(&full_path, false)) {
            Ok(()) => {
                let mut table = self.inodes.write().unwrap();
                table.remove_path(&full_path);
                table.invalidate_dir(parent);
                drop(table);
                self.rt.block_on(self.cache.invalidate_stream());
                reply.ok();
            }
            Err(code) => reply.error(vfs_err_to_errno(code)),
        }
    }

    fn rmdir(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        self.unlink(_req, parent, name, reply);
    }

    fn rename(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        _flags: u32,
        reply: ReplyEmpty,
    ) {
        if self.read_only {
            reply.error(libc::EROFS);
            return;
        }
        let (Some(old_name), Some(new_name)) = (name.to_str(), newname.to_str()) else {
            reply.error(libc::EINVAL);
            return;
        };
        let (old_parent, new_parent) = {
            let table = self.inodes.read().unwrap();
            (table.path_of(parent), table.path_of(newparent))
        };
        let (Some(op), Some(np)) = (old_parent, new_parent) else {
            reply.error(libc::ENOENT);
            return;
        };
        let from = Self::child_path(&op, old_name);
        let to = Self::child_path(&np, new_name);
        match self.rt.block_on(self.vfs.rename(&from, &to)) {
            Ok(()) => {
                let mut table = self.inodes.write().unwrap();
                table.rename_prefix(&from, &to);
                table.invalidate_path(&op);
                table.invalidate_path(&np);
                table.invalidate_dir(parent);
                table.invalidate_dir(newparent);
                drop(table);
                self.rt.block_on(self.cache.invalidate_stream());
                reply.ok();
            }
            Err(code) => reply.error(vfs_err_to_errno(code)),
        }
    }

    fn statfs(&mut self, _req: &Request<'_>, ino: u64, reply: ReplyStatfs) {
        let path = self
            .inodes
            .read()
            .unwrap()
            .path_of(ino)
            .unwrap_or_default();
        match self.rt.block_on(self.vfs.stat_fs(&path)) {
            Ok((total, avail)) => {
                let bsize = BLOCK_SIZE as u64;
                let blocks = total / bsize;
                let bavail = avail / bsize;
                reply.statfs(
                    blocks, bavail, bavail, 1_000_000, 1_000_000, BLOCK_SIZE, 255, BLOCK_SIZE,
                );
            }
            Err(_) => {
                reply.statfs(0, 0, 0, 0, 0, BLOCK_SIZE, 255, BLOCK_SIZE);
            }
        }
    }

    fn flush(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        _fh: u64,
        _lock_owner: u64,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn fsync(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        _fh: u64,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }
}

fn sanitize_mount_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim().replace(' ', "_");
    if trimmed.is_empty() {
        "AndroidPhone".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

// ============================================================================
// KDE Dolphin Places sidebar integration (~/.local/share/user-places.xbel)
// ============================================================================
fn dolphin_places_path() -> Option<PathBuf> {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(data_home.join("user-places.xbel"))
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn upsert_dolphin_places_entry(mount_point: &Path, device_name: &str) {
    let Some(xbel_path) = dolphin_places_path() else {
        return;
    };
    let existing = match std::fs::read_to_string(&xbel_path) {
        Ok(s) => s,
        Err(_) => {
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xbel>\n<xbel xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\" xmlns:kdepriv=\"http://www.kde.org/kdepriv\" xmlns:mime=\"http://www.freedesktop.org/standards/shared-mime-info\">\n</xbel>\n".to_string()
        }
    };

    let cleaned = strip_managed_bookmarks(&existing);
    let href = format!("file://{}", xml_escape(&mount_point.display().to_string()));
    let title = xml_escape(&format!("{device_name} (Phone Connect)"));
    let bookmark = format!(
        " <bookmark href=\"{href}\">\n  <title>{title}</title>\n  <info>\n   <metadata owner=\"http://freedesktop.org\">\n    <bookmark:icon name=\"smartphone\"/>\n   </metadata>\n   <metadata owner=\"http://www.kde.org\">\n    <ID>phone-connect-{DOLPHIN_MARKER}</ID>\n    <isSystemItem>false</isSystemItem>\n   </metadata>\n  </info>\n </bookmark>\n"
    );

    if let Some(pos) = cleaned.rfind("</xbel>") {
        let mut updated = String::with_capacity(cleaned.len() + bookmark.len());
        updated.push_str(&cleaned[..pos]);
        updated.push_str(&bookmark);
        updated.push_str(&cleaned[pos..]);

        if let Some(parent) = xbel_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = xbel_path.with_extension("xbel.tmp");
        if std::fs::write(&tmp, updated).is_ok() {
            let _ = std::fs::rename(&tmp, &xbel_path);
            debug!(path = %xbel_path.display(), "Registered phone drive in Dolphin Places");
        }
    }
}

fn remove_dolphin_places_entry(_mount_point: &Path) {
    let Some(xbel_path) = dolphin_places_path() else {
        return;
    };
    let Ok(existing) = std::fs::read_to_string(&xbel_path) else {
        return;
    };
    if !existing.contains(DOLPHIN_MARKER) {
        return;
    }
    let cleaned = strip_managed_bookmarks(&existing);
    let tmp = xbel_path.with_extension("xbel.tmp");
    if std::fs::write(&tmp, cleaned).is_ok() {
        let _ = std::fs::rename(&tmp, &xbel_path);
        debug!("Removed phone drive from Dolphin Places");
    }
}

fn strip_managed_bookmarks(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<bookmark ") {
        let Some(end_rel) = rest[start..].find("</bookmark>") else {
            break;
        };
        let end = start + end_rel + "</bookmark>".len();
        let block = &rest[start..end];
        if block.contains(DOLPHIN_MARKER) {
            let trimmed_prefix = rest[..start].trim_end_matches(' ');
            out.push_str(trimmed_prefix);
            rest = rest[end..].strip_prefix('\n').unwrap_or(&rest[end..]);
        } else {
            out.push_str(&rest[..end]);
            rest = &rest[end..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_managed_bookmarks_preserves_user_entries() {
        let sample = "<xbel>\n <bookmark href=\"file:///home/user\">\n  <title>Home</title>\n </bookmark>\n <bookmark href=\"file:///run/user/1000/phone-connect/Pixel\">\n  <title>Pixel</title>\n  <ID>phone-connect-phone-connect-vfs-managed</ID>\n </bookmark>\n</xbel>\n";
        let cleaned = strip_managed_bookmarks(sample);
        assert!(cleaned.contains("file:///home/user"));
        assert!(!cleaned.contains(DOLPHIN_MARKER));
    }

    #[test]
    fn previewer_filter_allows_small_images_and_blocks_videos_or_large_files() {
        assert!(should_allow_previewer("DCIM/IMG_001.jpg", 2 * 1024 * 1024));
        assert!(!should_allow_previewer("DCIM/IMG_HUGE.png", 8 * 1024 * 1024));
        assert!(!should_allow_previewer("Movies/clip.mp4", 1 * 1024 * 1024));
        assert!(is_virtual_probe_name(".directory"));
        assert!(is_virtual_probe_name(".Trash-1000"));
        assert!(!is_virtual_probe_name("DCIM"));
    }
}
