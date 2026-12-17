//! Durable ownership records and restart recovery for sandbox directories.
//!
//! Each sandbox is created inside a user-private parent directory. Before a
//! child is spawned, an ownership record (format version, random sandbox id,
//! session id, service process identity and creation time) is written
//! atomically inside the experiment directory, outside every plugin copy.
//! After launch the record is completed with the child's process identity.
//!
//! Recovery only removes a directory when the record is complete, the
//! directory identity still matches what a current-session listing bound a
//! short-lived digest to, and both recorded processes are provably gone. Live
//! processes, reused PIDs, unknown platforms, corrupt/unknown records, symlinks
//! and mount crossings are reported and never deleted.

use std::ffi::CString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// Prefix of every experiment directory inside the private parent.
pub const DIR_PREFIX: &str = "nvim-mcp-dbg-";
/// Prefix of the per-user private sandbox parent.
pub const PARENT_PREFIX: &str = "nmcp-";
/// Minimal ownership record stored outside plugin copies.
pub const OWNERSHIP_FILE: &str = ".nvim-mcp-ownership.json";
/// Format version understood by this server.
pub const OWNERSHIP_FORMAT_VERSION: u32 = 1;
const MAX_RECORD_BYTES: u64 = 64 * 1024;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);
static RANDOM_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Identity of one process: PID plus a platform start marker, so a reused
/// PID is distinguishable from the original process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start: String,
}

/// File/directory identity from stat (device + inode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryIdentity {
    pub dev: u64,
    pub ino: u64,
}

/// Ownership record written atomically before launch and completed after
/// spawn. It never contains configuration bodies, tokens or trust digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnershipRecord {
    pub format_version: u32,
    pub sandbox_id: String,
    pub session_id: String,
    pub created_at: String,
    /// `prepared` before launch, `running` after the child was recorded.
    pub state: String,
    pub service: ProcessIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child: Option<ProcessIdentity>,
}

/// Process existence result for a stored identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessVerdict {
    Exited,
    Alive,
    /// A live process now holds the PID but has a different start identity.
    Reused,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordRead {
    Missing,
    Invalid(String),
    UnknownVersion(u64),
    Present {
        digest: String,
        record: OwnershipRecord,
    },
}

/// One candidate returned by a read-only orphan listing.
#[derive(Debug, Clone, Serialize)]
pub struct OrphanCandidate {
    pub candidate_id: Option<String>,
    pub directory_name: String,
    pub reclaimable: bool,
    pub reasons: Vec<String>,
    pub message: Option<String>,
    pub state: Option<String>,
    pub created_at: Option<String>,
    pub session_id: Option<String>,
    pub service_pid: Option<u32>,
    pub child_pid: Option<u32>,
    /// Issued by the MCP session for reclaimable candidates only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest_expires_in_ms: Option<u64>,
}

/// Internal binding carried by a listing; only session-bound grants can use
/// it to authorize deletion.
#[derive(Debug, Clone)]
pub struct ReclaimableCandidate {
    pub candidate_id: String,
    pub directory_name: String,
    pub directory_identity: DirectoryIdentity,
    pub record_digest: String,
}

#[derive(Debug, Clone)]
pub struct OrphanEntry {
    pub candidate: OrphanCandidate,
    pub reclaimable: Option<ReclaimableCandidate>,
}

#[derive(Debug, Clone)]
pub struct OrphanScan {
    pub parent: String,
    pub parent_exists: bool,
    pub parent_secure: bool,
    pub platform_supported: bool,
    pub entries: Vec<OrphanEntry>,
    pub errors: Vec<String>,
}

/// Grant consumed atomically from the session table before cleanup.
#[derive(Debug, Clone)]
pub struct OrphanGrant {
    pub candidate_id: String,
    pub directory_name: String,
    pub directory_identity: DirectoryIdentity,
    pub record_digest: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrphanCleanupReport {
    pub candidate_id: String,
    pub directory_removed: bool,
    pub record_removed: bool,
    pub processes_verified_exited: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct OrphanCleanupError {
    pub reason: String,
    pub message: String,
}

impl std::fmt::Display for OrphanCleanupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.reason, self.message)
    }
}

impl std::error::Error for OrphanCleanupError {}

fn cleanup_error(reason: &str, message: impl Into<String>) -> OrphanCleanupError {
    OrphanCleanupError {
        reason: reason.to_string(),
        message: message.into(),
    }
}

/// Per-user private parent directory for all sandbox experiment roots.
pub fn parent_dir() -> PathBuf {
    std::env::temp_dir().join(format!("{PARENT_PREFIX}{}", effective_uid()))
}

/// Create or verify the private parent for a new experiment.
pub fn ensure_private_parent() -> Result<PathBuf, String> {
    let path = parent_dir();
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => validate_parent_meta(&path, &meta)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        return Err(format!(
                            "cannot create sandbox parent {}: {error}",
                            path.display()
                        ));
                    }
                }
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir(&path).map_err(|error| {
                    format!("cannot create sandbox parent {}: {error}", path.display())
                })?;
            }
            let meta = std::fs::symlink_metadata(&path).map_err(|error| {
                format!("cannot inspect sandbox parent {}: {error}", path.display())
            })?;
            validate_parent_meta(&path, &meta)?;
        }
        Err(error) => {
            return Err(format!(
                "cannot inspect sandbox parent {}: {error}",
                path.display()
            ));
        }
    }
    Ok(path)
}

#[cfg(unix)]
fn effective_uid() -> u32 {
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn effective_uid() -> u32 {
    0
}

#[cfg(unix)]
fn validate_parent_meta(path: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "sandbox parent {} is a symlink; refusing to use it",
            path.display()
        ));
    }
    if !meta.is_dir() {
        return Err(format!(
            "sandbox parent {} is not a directory",
            path.display()
        ));
    }
    let uid = effective_uid();
    if meta.uid() != uid {
        return Err(format!(
            "sandbox parent {} is owned by uid {}, expected current uid {uid}",
            path.display(),
            meta.uid()
        ));
    }
    let mode = meta.mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "sandbox parent {} has permissions {mode:o}; expected a private mode without group/other access",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_parent_meta(path: &Path, _meta: &std::fs::Metadata) -> Result<(), String> {
    Err(format!(
        "sandbox parent ownership checks require Unix metadata: {}",
        path.display()
    ))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Cryptographically random hex token, falling back to a hash seed only when
/// the OS random source is unavailable.
pub fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom")
        && file.read_exact(&mut buffer).is_ok()
    {
        return hex_encode(&buffer);
    }
    let mut output = String::new();
    while output.len() < bytes * 2 {
        let counter = RANDOM_COUNTER.fetch_add(1, Ordering::Relaxed);
        let seed = format!(
            "{}-{counter}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        );
        let hash = blake3::hash(seed.as_bytes());
        output.push_str(&hash.to_hex());
    }
    output.truncate(bytes * 2);
    output
}

/// Owns one experiment directory and removes it safely on drop/close.
pub struct SandboxRoot {
    path: Option<PathBuf>,
    parent: PathBuf,
    name: String,
    sandbox_id: String,
}

impl SandboxRoot {
    /// Exclusively create a new random experiment directory in the private
    /// parent and atomically write the prepared ownership record before any
    /// child process is spawned.
    pub fn create(
        session_id: &str,
        service: ProcessIdentity,
        created_at: &str,
    ) -> Result<(Self, OwnershipRecord), String> {
        let parent = ensure_private_parent()?;
        let mut attempt = 0;
        let (path, name, sandbox_id) = loop {
            attempt += 1;
            if attempt > 32 {
                return Err("cannot allocate a unique sandbox directory".to_string());
            }
            let id = random_hex(4);
            let name = format!("{DIR_PREFIX}{id}");
            let path = parent.join(&name);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => {
                        return Err(format!(
                            "cannot create experiment directory {}: {error}",
                            path.display()
                        ));
                    }
                }
            }
            #[cfg(not(unix))]
            {
                match std::fs::create_dir(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => {
                        return Err(format!(
                            "cannot create experiment directory {}: {error}",
                            path.display()
                        ));
                    }
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
            }
            break (path, name, id);
        };
        let root = Self {
            path: Some(path),
            parent,
            name,
            sandbox_id: sandbox_id.clone(),
        };
        let record = OwnershipRecord {
            format_version: OWNERSHIP_FORMAT_VERSION,
            sandbox_id,
            session_id: session_id.to_string(),
            created_at: created_at.to_string(),
            state: "prepared".to_string(),
            service,
            child: None,
        };
        if let Err(error) = root.write_record(&record) {
            return Err(format!("cannot write ownership record: {error}"));
        }
        Ok((root, record))
    }

    pub fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("sandbox root path is available until closed")
    }

    pub fn sandbox_id(&self) -> &str {
        &self.sandbox_id
    }

    pub fn write_record(&self, record: &OwnershipRecord) -> Result<(), String> {
        write_record_at(self.path(), record)
    }

    /// Remove the directory and its record. On failure the directory (and its
    /// record, which is deleted last) stays in place for recovery retry.
    pub fn close(mut self) -> Result<(), String> {
        let Some(path) = self.path.take() else {
            return Ok(());
        };
        remove_tree_at(&self.parent, &self.name)
            .map_err(|error| format!("{}: {error}", path.display()))
    }
}

impl Drop for SandboxRoot {
    fn drop(&mut self) {
        if self.path.take().is_some() {
            let _ = remove_tree_at(&self.parent, &self.name);
        }
    }
}

fn write_record_at(root: &Path, record: &OwnershipRecord) -> Result<(), String> {
    let encoded = serde_json::to_vec_pretty(record)
        .map_err(|error| format!("cannot encode ownership record: {error}"))?;
    let temp_name = format!(
        ".ownership-tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let temp_path = root.join(&temp_name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temp_path)
        .map_err(|error| format!("cannot create {}: {error}", temp_path.display()))?;
    let result = file
        .write_all(&encoded)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("cannot write {}: {error}", temp_path.display()));
    drop(file);
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }
    let record_path = root.join(OWNERSHIP_FILE);
    if let Err(error) = std::fs::rename(&temp_path, &record_path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!(
            "cannot atomically replace {}: {error}",
            record_path.display()
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Process identity
// ---------------------------------------------------------------------------

/// Whether this platform can prove process identity for recovery decisions.
pub fn process_identity_supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "macos"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessQuery {
    Running(ProcessIdentity),
    Exited,
    Unknown(String),
}

/// Query the current process holding `pid`. A zombie counts as exited.
pub fn query_process(pid: u32) -> ProcessQuery {
    if pid == 0 {
        return ProcessQuery::Exited;
    }
    #[cfg(target_os = "linux")]
    {
        query_process_linux(pid)
    }
    #[cfg(target_os = "macos")]
    {
        query_process_macos(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        ProcessQuery::Unknown("process identity is not supported on this platform".to_string())
    }
}

/// Current identity of a live process, if the platform can provide it.
pub fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    match query_process(pid) {
        ProcessQuery::Running(identity) => Some(identity),
        _ => None,
    }
}

/// Identity recorded for a launched process; falls back to a non-claiming
/// marker on platforms where identity is unavailable so creation still works
/// while destructive recovery stays disabled.
pub fn record_process_identity(pid: u32) -> ProcessIdentity {
    process_identity(pid).unwrap_or_else(|| ProcessIdentity {
        pid,
        start: format!("unavailable:{}", std::env::consts::OS),
    })
}

/// Identity of the current server process for the ownership record.
pub fn current_process_identity() -> ProcessIdentity {
    record_process_identity(std::process::id())
}

#[cfg(target_os = "linux")]
fn query_process_linux(pid: u32) -> ProcessQuery {
    let path = format!("/proc/{pid}/stat");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ProcessQuery::Exited;
        }
        Err(error) => {
            return ProcessQuery::Unknown(format!("cannot read {path}: {error}"));
        }
    };
    let Some(close) = text.rfind(')') else {
        return ProcessQuery::Unknown(format!("malformed {path}: missing comm terminator"));
    };
    let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
    if fields.len() < 20 {
        return ProcessQuery::Unknown(format!("malformed {path}: too few fields"));
    }
    if matches!(fields[0], "Z" | "X") {
        return ProcessQuery::Exited;
    }
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|text| text.trim().to_string())
        .unwrap_or_else(|_| "noboot".to_string());
    ProcessQuery::Running(ProcessIdentity {
        pid,
        start: format!("linux:{boot_id}:{}", fields[19]),
    })
}

#[cfg(target_os = "macos")]
fn query_process_macos(pid: u32) -> ProcessQuery {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let result = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut libc::proc_bsdinfo as *mut libc::c_void,
            size,
        )
    };
    if result == size {
        // SZOMB from <sys/proc.h>.
        if info.pbi_status == 5 {
            return ProcessQuery::Exited;
        }
        return ProcessQuery::Running(ProcessIdentity {
            pid,
            start: format!("darwin:{}:{}", info.pbi_start_tvsec, info.pbi_start_tvusec),
        });
    }
    if result <= 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            ProcessQuery::Exited
        } else {
            ProcessQuery::Unknown(format!("proc_pidinfo({pid}) failed: {error}"))
        }
    } else {
        ProcessQuery::Unknown(format!(
            "proc_pidinfo({pid}) returned {result} of {size} bytes"
        ))
    }
}

/// Compare a stored identity with the live process table. A live process with
/// the same PID but a different start marker is treated as reused/ambiguous.
pub fn inspect_process(identity: &ProcessIdentity) -> ProcessVerdict {
    if identity.pid == 0 || identity.start.is_empty() || identity.start.starts_with("unavailable:")
    {
        return ProcessVerdict::Unknown("process identity was not recorded".to_string());
    }
    if !process_identity_supported() {
        return ProcessVerdict::Unknown(
            "process identity is not supported on this platform".to_string(),
        );
    }
    match query_process(identity.pid) {
        ProcessQuery::Exited => ProcessVerdict::Exited,
        ProcessQuery::Running(current) if current.start == identity.start => ProcessVerdict::Alive,
        ProcessQuery::Running(_) => ProcessVerdict::Reused,
        ProcessQuery::Unknown(detail) => ProcessVerdict::Unknown(detail),
    }
}

/// Digest bound to the current session, directory identity, record snapshot
/// and expiry so a cleanup call cannot target a stale or different path.
pub fn compute_grant_digest(
    session_secret: &str,
    candidate_id: &str,
    expires_at_ms: u64,
    identity: DirectoryIdentity,
    record_digest: &str,
) -> String {
    let payload = format!(
        "{session_secret}\n{candidate_id}\n{expires_at_ms}\n{}\n{}\n{record_digest}",
        identity.dev, identity.ino
    );
    blake3::hash(payload.as_bytes()).to_hex().to_string()
}

// ---------------------------------------------------------------------------
// Directory operations (fd-relative, no symlink following)
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod unix_fs {
    use super::*;
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};

    #[derive(Debug, Clone, Copy)]
    pub struct FdStat {
        pub dev: u64,
        pub ino: u64,
        pub uid: u32,
        pub mode: u32,
        pub size: u64,
    }

    impl FdStat {
        pub fn identity(&self) -> DirectoryIdentity {
            DirectoryIdentity {
                dev: self.dev,
                ino: self.ino,
            }
        }
        pub fn is_dir(&self) -> bool {
            ((self.mode as libc::mode_t) & libc::S_IFMT) == libc::S_IFDIR
        }
        pub fn is_regular(&self) -> bool {
            ((self.mode as libc::mode_t) & libc::S_IFMT) == libc::S_IFREG
        }
        pub fn is_symlink(&self) -> bool {
            ((self.mode as libc::mode_t) & libc::S_IFMT) == libc::S_IFLNK
        }
    }

    fn reset_errno() {
        #[cfg(target_os = "linux")]
        unsafe {
            *libc::__errno_location() = 0;
        }
        #[cfg(target_os = "macos")]
        unsafe {
            *libc::__error() = 0;
        }
    }

    fn path_cstring(path: &Path) -> std::io::Result<CString> {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))
    }

    pub fn open_dir_nofollow(path: &Path) -> std::io::Result<OwnedFd> {
        let c = path_cstring(path)?;
        let fd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    pub fn openat_owned(dir: RawFd, name: &OsStr, flags: libc::c_int) -> std::io::Result<OwnedFd> {
        let c = CString::new(name.as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in name"))?;
        let fd = unsafe { libc::openat(dir, c.as_ptr(), flags | libc::O_CLOEXEC) };
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    pub fn statat(dir: RawFd, name: &OsStr, flags: libc::c_int) -> std::io::Result<FdStat> {
        let c = CString::new(name.as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in name"))?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let result = unsafe { libc::fstatat(dir, c.as_ptr(), &mut st, flags) };
        if result != 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(FdStat {
                dev: st.st_dev as u64,
                ino: st.st_ino as u64,
                uid: st.st_uid,
                mode: st.st_mode as u32,
                size: st.st_size.max(0) as u64,
            })
        }
    }

    pub fn fstat(fd: RawFd) -> std::io::Result<FdStat> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let result = unsafe { libc::fstat(fd, &mut st) };
        if result != 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(FdStat {
                dev: st.st_dev as u64,
                ino: st.st_ino as u64,
                uid: st.st_uid,
                mode: st.st_mode as u32,
                size: st.st_size.max(0) as u64,
            })
        }
    }

    pub fn read_dir_names(fd: RawFd) -> std::io::Result<Vec<String>> {
        let dup = unsafe { libc::dup(fd) };
        if dup < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // A dup shares the directory offset with the original descriptor;
        // reset it so a second scan (preflight then deletion) sees entries.
        unsafe {
            libc::lseek(dup, 0, libc::SEEK_SET);
        }
        let dir = unsafe { libc::fdopendir(dup) };
        if dir.is_null() {
            let error = std::io::Error::last_os_error();
            unsafe {
                libc::close(dup);
            }
            return Err(error);
        }
        let mut names = Vec::new();
        loop {
            reset_errno();
            let entry = unsafe { libc::readdir(dir) };
            if entry.is_null() {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error().unwrap_or(0) != 0 {
                    unsafe {
                        libc::closedir(dir);
                    }
                    return Err(error);
                }
                break;
            }
            let name = unsafe {
                CStr::from_ptr((*entry).d_name.as_ptr())
                    .to_string_lossy()
                    .into_owned()
            };
            if name != "." && name != ".." {
                names.push(name);
            }
        }
        unsafe {
            libc::closedir(dir);
        }
        Ok(names)
    }

    pub fn unlinkat(dir: RawFd, name: &OsStr, flags: libc::c_int) -> std::io::Result<()> {
        let c = CString::new(name.as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in name"))?;
        let result = unsafe { libc::unlinkat(dir, c.as_ptr(), flags) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    pub fn lock_exclusive(fd: RawFd) -> std::io::Result<()> {
        let result = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    pub fn open_record(dir: RawFd) -> std::io::Result<OwnedFd> {
        openat_owned(
            dir,
            OsStr::new(OWNERSHIP_FILE),
            libc::O_RDONLY | libc::O_NOFOLLOW,
        )
    }

    pub fn read_owned(fd: OwnedFd, max_bytes: u64) -> std::io::Result<Vec<u8>> {
        let file = std::fs::File::from(fd);
        let mut bytes = Vec::new();
        Read::take(file, max_bytes + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub fn raw_fd(fd: &OwnedFd) -> RawFd {
        fd.as_raw_fd()
    }
}

#[cfg(unix)]
use unix_fs::*;

fn validate_record(record: &OwnershipRecord) -> Result<(), String> {
    if record.format_version != OWNERSHIP_FORMAT_VERSION {
        return Err(format!(
            "unsupported ownership format version {}",
            record.format_version
        ));
    }
    if record.sandbox_id.is_empty()
        || record.sandbox_id.len() > 128
        || !record
            .sandbox_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("invalid sandbox_id in ownership record".to_string());
    }
    if record.session_id.is_empty() || record.session_id.len() > 256 {
        return Err("invalid session_id in ownership record".to_string());
    }
    if record.created_at.is_empty() || record.created_at.len() > 128 {
        return Err("invalid created_at in ownership record".to_string());
    }
    match record.state.as_str() {
        "prepared" => {
            if record.child.is_some() {
                return Err("prepared ownership record must not contain a child".to_string());
            }
        }
        "running" => {
            let Some(child) = record.child.as_ref() else {
                return Err("running ownership record is missing the child identity".to_string());
            };
            if child.pid == 0 || child.start.is_empty() {
                return Err("running ownership record has an invalid child identity".to_string());
            }
        }
        other => {
            return Err(format!("unknown ownership state '{other}'"));
        }
    }
    if record.service.pid == 0 || record.service.start.is_empty() {
        return Err("ownership record has an invalid service identity".to_string());
    }
    Ok(())
}

#[cfg(unix)]
fn read_record_at(dir_fd: libc::c_int) -> RecordRead {
    use std::ffi::OsStr;
    let fd = match open_record(dir_fd) {
        Ok(fd) => fd,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return RecordRead::Missing,
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return RecordRead::Invalid("ownership record is a symlink".to_string());
        }
        Err(error) => {
            return RecordRead::Invalid(format!("cannot open ownership record: {error}"));
        }
    };
    let stat = match fstat(raw_fd(&fd)) {
        Ok(stat) => stat,
        Err(error) => {
            return RecordRead::Invalid(format!("cannot stat ownership record: {error}"));
        }
    };
    if !stat.is_regular() {
        return RecordRead::Invalid("ownership record is not a regular file".to_string());
    }
    if stat.uid != effective_uid() {
        return RecordRead::Invalid(
            "ownership record is not owned by the current user".to_string(),
        );
    }
    if stat.size > MAX_RECORD_BYTES {
        return RecordRead::Invalid(format!(
            "ownership record is too large ({} bytes)",
            stat.size
        ));
    }
    let bytes = match read_owned(fd, MAX_RECORD_BYTES) {
        Ok(bytes) => bytes,
        Err(error) => return RecordRead::Invalid(format!("cannot read ownership record: {error}")),
    };
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return RecordRead::Invalid("ownership record is too large".to_string());
    }
    let text = match String::from_utf8(bytes.clone()) {
        Ok(text) => text,
        Err(_) => return RecordRead::Invalid("ownership record is not UTF-8".to_string()),
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            return RecordRead::Invalid(format!("ownership record is not valid JSON: {error}"));
        }
    };
    let Some(version) = value
        .get("format_version")
        .and_then(serde_json::Value::as_u64)
    else {
        return RecordRead::Invalid("ownership record is missing format_version".to_string());
    };
    if version != u64::from(OWNERSHIP_FORMAT_VERSION) {
        return RecordRead::UnknownVersion(version);
    }
    let record: OwnershipRecord = match serde_json::from_value(value) {
        Ok(record) => record,
        Err(error) => {
            return RecordRead::Invalid(format!(
                "ownership record has missing or invalid fields: {error}"
            ));
        }
    };
    if let Err(error) = validate_record(&record) {
        return RecordRead::Invalid(error);
    }
    let digest = blake3::hash(&bytes).to_hex().to_string();
    let _ = OsStr::new(OWNERSHIP_FILE);
    RecordRead::Present { digest, record }
}

#[cfg(not(unix))]
fn read_record_at(_dir_fd: i32) -> RecordRead {
    RecordRead::Invalid("ownership record checks require Unix".to_string())
}

fn add_reason(candidate: &mut OrphanCandidate, reason: &str, message: Option<String>) {
    if !candidate.reasons.iter().any(|existing| existing == reason) {
        candidate.reasons.push(reason.to_string());
    }
    if candidate.message.is_none() {
        candidate.message = message;
    }
}

fn verdict_reason(
    prefix: &str,
    role: &str,
    pid: u32,
    verdict: ProcessVerdict,
) -> Option<(&'static str, String)> {
    match verdict {
        ProcessVerdict::Exited => None,
        ProcessVerdict::Alive => Some((
            if prefix == "service" {
                "service_alive"
            } else {
                "child_alive"
            },
            format!("{role} process {pid} is still running"),
        )),
        ProcessVerdict::Reused => Some((
            if prefix == "service" {
                "service_pid_reused"
            } else {
                "child_pid_reused"
            },
            format!("PID {pid} is now held by another process; attribution is ambiguous"),
        )),
        ProcessVerdict::Unknown(detail) => Some((
            "unknown_process_identity",
            format!("cannot verify {role} process {pid}: {detail}"),
        )),
    }
}

#[cfg(unix)]
fn preflight_tree(dir_fd: libc::c_int, root_dev: u64) -> Result<(), OrphanCleanupError> {
    use std::ffi::OsStr;
    let names = read_dir_names(dir_fd)
        .map_err(|error| cleanup_error("unreadable", format!("cannot list directory: {error}")))?;
    for name in names {
        if name == OWNERSHIP_FILE {
            continue;
        }
        let stat =
            statat(dir_fd, OsStr::new(&name), libc::AT_SYMLINK_NOFOLLOW).map_err(|error| {
                cleanup_error(
                    "cleanup_failed",
                    format!("cannot stat {name} before cleanup: {error}"),
                )
            })?;
        if stat.is_dir() {
            if stat.dev != root_dev {
                return Err(cleanup_error(
                    "mount_boundary",
                    format!("directory {name} crosses a mount boundary"),
                ));
            }
            let child = openat_owned(
                dir_fd,
                OsStr::new(&name),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            )
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    cleanup_error("permission_denied", format!("cannot open {name}: {error}"))
                } else {
                    cleanup_error(
                        "stale_candidate",
                        format!("directory {name} changed during verification: {error}"),
                    )
                }
            })?;
            let child_stat = fstat(raw_fd(&child)).map_err(|error| {
                cleanup_error("cleanup_failed", format!("cannot stat {name}: {error}"))
            })?;
            if !child_stat.is_dir()
                || child_stat.dev != stat.dev
                || child_stat.ino != stat.ino
                || child_stat.dev != root_dev
            {
                return Err(cleanup_error(
                    "stale_candidate",
                    format!("directory {name} changed during verification"),
                ));
            }
            preflight_tree(raw_fd(&child), root_dev)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn inspect_candidate(
    parent_fd: libc::c_int,
    parent_dev: u64,
    name: &str,
    platform_supported: bool,
) -> OrphanEntry {
    use std::ffi::OsStr;
    let mut candidate = OrphanCandidate {
        candidate_id: None,
        directory_name: name.to_string(),
        reclaimable: false,
        reasons: Vec::new(),
        message: None,
        state: None,
        created_at: None,
        session_id: None,
        service_pid: None,
        child_pid: None,
        cleanup_digest: None,
        digest_expires_in_ms: None,
    };
    let stat = match statat(parent_fd, OsStr::new(name), libc::AT_SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            add_reason(
                &mut candidate,
                "missing",
                Some("directory disappeared while listing".to_string()),
            );
            return OrphanEntry {
                candidate,
                reclaimable: None,
            };
        }
        Err(error) => {
            add_reason(
                &mut candidate,
                "unreadable",
                Some(format!("cannot inspect directory entry: {error}")),
            );
            return OrphanEntry {
                candidate,
                reclaimable: None,
            };
        }
    };
    if stat.is_symlink() {
        add_reason(
            &mut candidate,
            "symlink",
            Some("candidate is a symlink; it will not be followed or deleted".to_string()),
        );
        return OrphanEntry {
            candidate,
            reclaimable: None,
        };
    }
    if !stat.is_dir() {
        add_reason(
            &mut candidate,
            "not_directory",
            Some("candidate is not a directory".to_string()),
        );
        return OrphanEntry {
            candidate,
            reclaimable: None,
        };
    }
    if stat.uid != effective_uid() {
        add_reason(
            &mut candidate,
            "not_owned",
            Some(format!(
                "candidate is owned by uid {}, not the current user",
                stat.uid
            )),
        );
        return OrphanEntry {
            candidate,
            reclaimable: None,
        };
    }
    if stat.dev != parent_dev {
        add_reason(
            &mut candidate,
            "mount_boundary",
            Some("candidate directory is on a different filesystem than the parent".to_string()),
        );
        return OrphanEntry {
            candidate,
            reclaimable: None,
        };
    }
    let dir = match openat_owned(
        parent_fd,
        OsStr::new(name),
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
    ) {
        Ok(dir) => dir,
        Err(error) => {
            let (reason, message) = if error.kind() == std::io::ErrorKind::PermissionDenied {
                (
                    "permission_denied",
                    format!("cannot open candidate directory: {error}"),
                )
            } else if error.raw_os_error() == Some(libc::ELOOP)
                || error.raw_os_error() == Some(libc::ENOTDIR)
            {
                (
                    "stale_candidate",
                    format!("candidate changed while listing: {error}"),
                )
            } else {
                (
                    "unreadable",
                    format!("cannot open candidate directory: {error}"),
                )
            };
            add_reason(&mut candidate, reason, Some(message));
            return OrphanEntry {
                candidate,
                reclaimable: None,
            };
        }
    };
    let dir_stat = match fstat(raw_fd(&dir)) {
        Ok(stat) => stat,
        Err(error) => {
            add_reason(
                &mut candidate,
                "unreadable",
                Some(format!("cannot stat candidate directory: {error}")),
            );
            return OrphanEntry {
                candidate,
                reclaimable: None,
            };
        }
    };
    if !dir_stat.is_dir() || dir_stat.uid != effective_uid() {
        add_reason(
            &mut candidate,
            "stale_candidate",
            Some("candidate identity or ownership changed while listing".to_string()),
        );
        return OrphanEntry {
            candidate,
            reclaimable: None,
        };
    }
    let directory_identity = dir_stat.identity();

    let (record_digest, mut reclaimable) = match read_record_at(raw_fd(&dir)) {
        RecordRead::Missing => {
            add_reason(
                &mut candidate,
                "missing_record",
                Some(
                    "directory has no ownership record (legacy or unrecorded); inspect and clean it manually"
                        .to_string(),
                ),
            );
            return OrphanEntry {
                candidate,
                reclaimable: None,
            };
        }
        RecordRead::UnknownVersion(version) => {
            add_reason(
                &mut candidate,
                "unknown_record_version",
                Some(format!(
                    "ownership record format version {version} is not supported"
                )),
            );
            return OrphanEntry {
                candidate,
                reclaimable: None,
            };
        }
        RecordRead::Invalid(detail) => {
            add_reason(&mut candidate, "invalid_record", Some(detail));
            return OrphanEntry {
                candidate,
                reclaimable: None,
            };
        }
        RecordRead::Present { digest, record } => {
            candidate.candidate_id = Some(record.sandbox_id.clone());
            candidate.state = Some(record.state.clone());
            candidate.created_at = Some(record.created_at.clone());
            candidate.session_id = Some(record.session_id.clone());
            candidate.service_pid = Some(record.service.pid);
            candidate.child_pid = record.child.as_ref().map(|child| child.pid);
            if format!("{DIR_PREFIX}{}", record.sandbox_id) != name {
                add_reason(
                    &mut candidate,
                    "invalid_record",
                    Some("ownership record id does not match the directory name".to_string()),
                );
                return OrphanEntry {
                    candidate,
                    reclaimable: None,
                };
            }
            if !platform_supported {
                add_reason(
                    &mut candidate,
                    "unsupported_platform",
                    Some(
                        "process identity is unavailable; destructive cleanup is disabled"
                            .to_string(),
                    ),
                );
            } else {
                if let Some((reason, message)) = verdict_reason(
                    "service",
                    "service",
                    record.service.pid,
                    inspect_process(&record.service),
                ) {
                    add_reason(&mut candidate, reason, Some(message));
                }
                if record.state != "running" || record.child.is_none() {
                    add_reason(
                        &mut candidate,
                        "record_incomplete",
                        Some(
                            "ownership record was not completed after launch; it may belong to a racing launch"
                                .to_string(),
                        ),
                    );
                } else if let Some(child) = record.child.as_ref()
                    && let Some((reason, message)) =
                        verdict_reason("child", "child", child.pid, inspect_process(child))
                {
                    add_reason(&mut candidate, reason, Some(message));
                }
            }
            (digest, record.state == "running" && record.child.is_some())
        }
    };

    if candidate.reasons.is_empty()
        && reclaimable
        && let Err(error) = preflight_tree(raw_fd(&dir), parent_dev)
    {
        add_reason(&mut candidate, &error.reason, Some(error.message));
    }
    reclaimable = candidate.reasons.is_empty() && reclaimable;
    candidate.reclaimable = reclaimable;
    let reclaimable = if reclaimable {
        Some(ReclaimableCandidate {
            candidate_id: candidate.candidate_id.clone().unwrap_or_default(),
            directory_name: name.to_string(),
            directory_identity,
            record_digest,
        })
    } else {
        None
    };
    OrphanEntry {
        candidate,
        reclaimable,
    }
}

/// Read-only scan of the private parent for leftover experiment directories.
/// Nothing is created, modified or deleted.
pub fn list_orphans() -> Result<OrphanScan, String> {
    list_orphans_in(&parent_dir())
}

fn list_orphans_in(parent: &Path) -> Result<OrphanScan, String> {
    let parent = parent.to_path_buf();
    let mut scan = OrphanScan {
        parent: parent.display().to_string(),
        parent_exists: false,
        parent_secure: false,
        platform_supported: process_identity_supported(),
        entries: Vec::new(),
        errors: Vec::new(),
    };
    let meta = match std::fs::symlink_metadata(&parent) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            scan.parent_secure = true;
            return Ok(scan);
        }
        Err(error) => {
            return Err(format!(
                "cannot inspect sandbox parent {}: {error}",
                parent.display()
            ));
        }
    };
    scan.parent_exists = true;
    validate_parent_meta(&parent, &meta)?;
    scan.parent_secure = true;

    #[cfg(unix)]
    {
        let parent_fd = open_dir_nofollow(&parent)
            .map_err(|error| format!("cannot open sandbox parent {}: {error}", parent.display()))?;
        let parent_stat = fstat(raw_fd(&parent_fd))
            .map_err(|error| format!("cannot stat sandbox parent {}: {error}", parent.display()))?;
        if !parent_stat.is_dir() || parent_stat.uid != effective_uid() {
            return Err(format!(
                "sandbox parent {} changed ownership while listing",
                parent.display()
            ));
        }
        let mut names = read_dir_names(raw_fd(&parent_fd))
            .map_err(|error| format!("cannot list sandbox parent {}: {error}", parent.display()))?;
        names.sort();
        for name in names {
            if !name.starts_with(DIR_PREFIX) || name.starts_with("nvim-mcp-dbg-test-") {
                continue;
            }
            scan.entries.push(inspect_candidate(
                raw_fd(&parent_fd),
                parent_stat.dev,
                &name,
                scan.platform_supported,
            ));
        }
        scan.entries.sort_by(|left, right| {
            left.candidate
                .directory_name
                .cmp(&right.candidate.directory_name)
        });
    }
    #[cfg(not(unix))]
    {
        scan.errors
            .push("orphan scanning requires Unix directory ownership support".to_string());
    }
    Ok(scan)
}

#[cfg(unix)]
fn remove_contents_except_record(
    dir_fd: libc::c_int,
    root_dev: u64,
) -> Result<(), OrphanCleanupError> {
    use std::ffi::OsStr;
    let names = read_dir_names(dir_fd).map_err(|error| {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            cleanup_error(
                "permission_denied",
                format!("cannot list directory: {error}"),
            )
        } else {
            cleanup_error("cleanup_failed", format!("cannot list directory: {error}"))
        }
    })?;
    for name in names {
        if name == OWNERSHIP_FILE {
            continue;
        }
        let stat =
            statat(dir_fd, OsStr::new(&name), libc::AT_SYMLINK_NOFOLLOW).map_err(|error| {
                cleanup_error("cleanup_failed", format!("cannot stat {name}: {error}"))
            })?;
        if stat.is_dir() {
            if stat.dev != root_dev {
                return Err(cleanup_error(
                    "mount_boundary",
                    format!("directory {name} crosses a mount boundary"),
                ));
            }
            let child = openat_owned(
                dir_fd,
                OsStr::new(&name),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            )
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    cleanup_error("permission_denied", format!("cannot open {name}: {error}"))
                } else {
                    cleanup_error("cleanup_failed", format!("cannot open {name}: {error}"))
                }
            })?;
            let child_stat = fstat(raw_fd(&child)).map_err(|error| {
                cleanup_error("cleanup_failed", format!("cannot stat {name}: {error}"))
            })?;
            if !child_stat.is_dir()
                || child_stat.dev != stat.dev
                || child_stat.ino != stat.ino
                || child_stat.dev != root_dev
            {
                return Err(cleanup_error(
                    "stale_candidate",
                    format!("directory {name} changed during cleanup"),
                ));
            }
            remove_contents_except_record(raw_fd(&child), root_dev)?;
            drop(child);
            unlinkat(dir_fd, OsStr::new(&name), libc::AT_REMOVEDIR)
                .map_err(|error| map_unlink_error(&name, error))?;
        } else {
            unlinkat(dir_fd, OsStr::new(&name), 0)
                .map_err(|error| map_unlink_error(&name, error))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn map_unlink_error(name: &str, error: std::io::Error) -> OrphanCleanupError {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        cleanup_error(
            "permission_denied",
            format!("cannot remove {name}: {error}"),
        )
    } else {
        cleanup_error("cleanup_failed", format!("cannot remove {name}: {error}"))
    }
}

#[cfg(unix)]
fn remove_tree_at(parent: &Path, name: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    let parent_fd = open_dir_nofollow(parent).map_err(|error| {
        format!(
            "cannot open sandbox parent {} for removal: {error}",
            parent.display()
        )
    })?;
    let dir = openat_owned(
        raw_fd(&parent_fd),
        OsStr::new(name),
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
    )
    .map_err(|error| format!("cannot open experiment directory {name}: {error}"))?;
    let parent_stat = fstat(raw_fd(&parent_fd))
        .map_err(|error| format!("cannot stat sandbox parent {}: {error}", parent.display()))?;
    if parent_stat.mode & 0o300 != 0o300 {
        return Err(format!(
            "sandbox parent {} is not writable by the current user",
            parent.display()
        ));
    }
    let stat = fstat(raw_fd(&dir))
        .map_err(|error| format!("cannot stat experiment directory {name}: {error}"))?;
    if stat.mode & 0o300 != 0o300 {
        return Err(format!(
            "experiment directory {} is not writable by the current user",
            parent.join(name).display()
        ));
    }
    remove_contents_except_record(raw_fd(&dir), stat.dev).map_err(|error| format!("{error}"))?;
    // The record is removed last so a partial failure stays retryable.
    match unlinkat(raw_fd(&dir), OsStr::new(OWNERSHIP_FILE), 0) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("cannot remove ownership record of {name}: {error}"));
        }
    }
    drop(dir);
    unlinkat(raw_fd(&parent_fd), OsStr::new(name), libc::AT_REMOVEDIR)
        .map_err(|error| format!("cannot remove experiment directory {name}: {error}"))
}

#[cfg(not(unix))]
fn remove_tree_at(_parent: &Path, _name: &str) -> Result<(), String> {
    Err("safe sandbox directory removal requires Unix".to_string())
}

/// Delete one listed orphan after re-verifying its directory identity,
/// ownership record, process identities, lock and mount boundaries. Never
/// kills processes and never follows links.
pub fn cleanup_orphan(grant: &OrphanGrant) -> Result<OrphanCleanupReport, OrphanCleanupError> {
    cleanup_orphan_in(&parent_dir(), grant)
}

fn cleanup_orphan_in(
    parent: &Path,
    grant: &OrphanGrant,
) -> Result<OrphanCleanupReport, OrphanCleanupError> {
    if grant.candidate_id.is_empty()
        || grant.candidate_id.len() > 128
        || !grant
            .candidate_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(cleanup_error(
            "invalid_candidate",
            "candidate_id must be a sandbox identifier, not a path",
        ));
    }
    let expected_name = format!("{DIR_PREFIX}{}", grant.candidate_id);
    if grant.directory_name != expected_name {
        return Err(cleanup_error(
            "stale_candidate",
            "candidate directory name does not match the listed identifier",
        ));
    }
    if !process_identity_supported() {
        return Err(cleanup_error(
            "unsupported_platform",
            "process identity is not supported on this platform; destructive cleanup is disabled",
        ));
    }
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        let parent = parent.to_path_buf();
        let meta = std::fs::symlink_metadata(&parent).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                cleanup_error("candidate_missing", "sandbox parent does not exist")
            } else {
                cleanup_error(
                    "permission_denied",
                    format!("cannot inspect sandbox parent: {error}"),
                )
            }
        })?;
        validate_parent_meta(&parent, &meta)
            .map_err(|message| cleanup_error("parent_not_private", message))?;
        let parent_fd = open_dir_nofollow(&parent).map_err(|error| {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                cleanup_error(
                    "permission_denied",
                    format!("cannot open sandbox parent: {error}"),
                )
            } else {
                cleanup_error(
                    "cleanup_failed",
                    format!("cannot open sandbox parent: {error}"),
                )
            }
        })?;
        let parent_stat = fstat(raw_fd(&parent_fd)).map_err(|error| {
            cleanup_error(
                "cleanup_failed",
                format!("cannot stat sandbox parent: {error}"),
            )
        })?;
        if !parent_stat.is_dir() || parent_stat.uid != effective_uid() {
            return Err(cleanup_error(
                "stale_candidate",
                "sandbox parent changed ownership while cleaning",
            ));
        }
        if parent_stat.mode & 0o300 != 0o300 {
            return Err(cleanup_error(
                "permission_denied",
                "sandbox parent is not writable by the current user",
            ));
        }
        let dir = openat_owned(
            raw_fd(&parent_fd),
            OsStr::new(&grant.directory_name),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                cleanup_error("candidate_missing", "candidate directory no longer exists")
            } else if error.kind() == std::io::ErrorKind::PermissionDenied {
                cleanup_error(
                    "permission_denied",
                    format!("cannot open candidate directory: {error}"),
                )
            } else {
                cleanup_error(
                    "stale_candidate",
                    format!("candidate directory changed after listing: {error}"),
                )
            }
        })?;
        // Exclusive lock so a concurrent cleanup or writer cannot race the
        // verification and deletion.
        lock_exclusive(raw_fd(&dir)).map_err(|error| {
            let code = error.raw_os_error();
            if code == Some(libc::EWOULDBLOCK) || code == Some(libc::EAGAIN) {
                cleanup_error("busy", "candidate directory is locked by another operation")
            } else {
                cleanup_error(
                    "lock_failed",
                    format!("cannot lock candidate directory: {error}"),
                )
            }
        })?;
        let dir_stat = fstat(raw_fd(&dir)).map_err(|error| {
            cleanup_error("cleanup_failed", format!("cannot stat candidate: {error}"))
        })?;
        if !dir_stat.is_dir()
            || dir_stat.uid != effective_uid()
            || dir_stat.identity() != grant.directory_identity
        {
            return Err(cleanup_error(
                "stale_candidate",
                "directory identity changed after listing",
            ));
        }
        if dir_stat.mode & 0o300 != 0o300 {
            return Err(cleanup_error(
                "permission_denied",
                "candidate directory is not writable by the current user",
            ));
        }
        if dir_stat.dev != parent_stat.dev {
            return Err(cleanup_error(
                "mount_boundary",
                "candidate directory crosses a mount boundary",
            ));
        }
        let (digest, record) = match read_record_at(raw_fd(&dir)) {
            RecordRead::Present { digest, record } => (digest, record),
            RecordRead::Missing => {
                return Err(cleanup_error(
                    "stale_candidate",
                    "ownership record disappeared after listing",
                ));
            }
            RecordRead::UnknownVersion(version) => {
                return Err(cleanup_error(
                    "unknown_record_version",
                    format!("ownership record format version {version} is not supported"),
                ));
            }
            RecordRead::Invalid(detail) => {
                return Err(cleanup_error("invalid_record", detail));
            }
        };
        if digest != grant.record_digest {
            return Err(cleanup_error(
                "stale_candidate",
                "ownership record changed after listing",
            ));
        }
        if record.sandbox_id != grant.candidate_id {
            return Err(cleanup_error(
                "stale_candidate",
                "ownership record id does not match the candidate",
            ));
        }
        if let Err(error) = validate_record(&record) {
            return Err(cleanup_error("invalid_record", error));
        }
        if record.state != "running" || record.child.is_none() {
            return Err(cleanup_error(
                "record_incomplete",
                "ownership record was not completed after launch",
            ));
        }
        if let Some((reason, message)) = verdict_reason(
            "service",
            "service",
            record.service.pid,
            inspect_process(&record.service),
        ) {
            return Err(cleanup_error(reason, message));
        }
        if let Some(child) = record.child.as_ref()
            && let Some((reason, message)) =
                verdict_reason("child", "child", child.pid, inspect_process(child))
        {
            return Err(cleanup_error(reason, message));
        }
        preflight_tree(raw_fd(&dir), dir_stat.dev)?;
        remove_contents_except_record(raw_fd(&dir), dir_stat.dev)?;
        match unlinkat(raw_fd(&dir), OsStr::new(OWNERSHIP_FILE), 0) {
            Ok(()) => {}
            Err(error) => {
                return Err(cleanup_error(
                    "cleanup_failed",
                    format!("cannot remove ownership record: {error}"),
                ));
            }
        }
        let record_removed = true;
        drop(dir);
        unlinkat(
            raw_fd(&parent_fd),
            OsStr::new(&grant.directory_name),
            libc::AT_REMOVEDIR,
        )
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                cleanup_error(
                    "permission_denied",
                    format!("cannot remove directory: {error}"),
                )
            } else {
                cleanup_error(
                    "cleanup_failed",
                    format!("cannot remove directory: {error}"),
                )
            }
        })?;
        Ok(OrphanCleanupReport {
            candidate_id: grant.candidate_id.clone(),
            directory_removed: true,
            record_removed,
            processes_verified_exited: true,
            notes: Vec::new(),
        })
    }
    #[cfg(not(unix))]
    {
        Err(cleanup_error(
            "unsupported_platform",
            "safe orphan cleanup requires Unix directory ownership support",
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn process_identity_of_current_process_is_stable() {
        let first = current_process_identity();
        let second = current_process_identity();
        assert!(first.pid > 0);
        assert!(!first.start.is_empty());
        assert_eq!(first, second);
        assert_eq!(inspect_process(&first), ProcessVerdict::Alive);
    }

    #[test]
    fn random_tokens_are_hex_and_vary() {
        let a = random_hex(6);
        let b = random_hex(6);
        assert_eq!(a.len(), 12);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn validate_record_rejects_incomplete_or_unknown_states() {
        let record = OwnershipRecord {
            format_version: 1,
            sandbox_id: "abc123".into(),
            session_id: "session".into(),
            created_at: "2026-12-18T00:00:00Z".into(),
            state: "prepared".into(),
            service: ProcessIdentity {
                pid: 1,
                start: "start".into(),
            },
            child: None,
        };
        validate_record(&record).expect("prepared record is valid");
        let mut running = record.clone();
        running.state = "running".into();
        assert!(validate_record(&running).is_err());
        running.child = Some(ProcessIdentity {
            pid: 2,
            start: "child".into(),
        });
        validate_record(&running).expect("running record with child is valid");
        let mut unknown = record;
        unknown.state = "other".into();
        assert!(validate_record(&unknown).is_err());
    }

    fn private_parent() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("nvim-mcp-recovery-test-")
            .tempdir()
            .unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn dead_pid() -> u32 {
        for pid in (3_000_000..3_000_100).rev() {
            if matches!(query_process(pid), ProcessQuery::Exited) {
                return pid;
            }
        }
        panic!("no unused pid found for recovery test");
    }

    fn dead_identity(pid: u32) -> ProcessIdentity {
        ProcessIdentity {
            pid,
            start: "unused-start-marker".to_string(),
        }
    }

    fn running_record(
        id: &str,
        service: ProcessIdentity,
        child: ProcessIdentity,
    ) -> OwnershipRecord {
        OwnershipRecord {
            format_version: OWNERSHIP_FORMAT_VERSION,
            sandbox_id: id.to_string(),
            session_id: "old-session".to_string(),
            created_at: "2026-12-18T00:00:00Z".to_string(),
            state: "running".to_string(),
            service,
            child: Some(child),
        }
    }

    fn candidate_dir(parent: &Path, id: &str, record: Option<&OwnershipRecord>) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = parent.join(format!("{DIR_PREFIX}{id}"));
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        if let Some(record) = record {
            write_record_at(&path, record).unwrap();
        }
        path
    }

    fn entry<'a>(scan: &'a OrphanScan, id: &str) -> &'a OrphanEntry {
        scan.entries
            .iter()
            .find(|entry| entry.candidate.directory_name == format!("{DIR_PREFIX}{id}"))
            .unwrap_or_else(|| panic!("missing candidate {id} in {:?}", scan.entries))
    }

    fn snapshot(parent: &Path) -> Vec<(PathBuf, u64, String)> {
        let mut items = Vec::new();
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64, String)>) {
            let mut entries: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            entries.sort();
            for path in entries {
                let meta = std::fs::symlink_metadata(&path).unwrap();
                let bytes = if meta.is_file() {
                    std::fs::read(&path)
                        .map(|data| blake3::hash(&data).to_hex().to_string())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                out.push((path.clone(), meta.len(), bytes));
                if meta.is_dir() {
                    walk(&path, out);
                }
            }
        }
        walk(parent, &mut items);
        items
    }

    #[test]
    fn list_orphans_filters_candidates_without_touching_disk() {
        let parent = private_parent();
        let dead = dead_pid();
        let service_dead = dead_identity(dead);
        let child_dead = dead_identity(dead);
        let current = current_process_identity();

        candidate_dir(
            parent.path(),
            "deadone0001",
            Some(&running_record(
                "deadone0001",
                service_dead.clone(),
                child_dead.clone(),
            )),
        );
        candidate_dir(
            parent.path(),
            "alivechild1",
            Some(&running_record(
                "alivechild1",
                service_dead.clone(),
                current.clone(),
            )),
        );
        candidate_dir(
            parent.path(),
            "reusedpid01",
            Some(&running_record(
                "reusedpid01",
                service_dead.clone(),
                ProcessIdentity {
                    pid: current.pid,
                    start: "other-start".to_string(),
                },
            )),
        );
        candidate_dir(
            parent.path(),
            "serviceup01",
            Some(&running_record(
                "serviceup01",
                current.clone(),
                child_dead.clone(),
            )),
        );
        let unknown_version = parent.path().join(format!("{DIR_PREFIX}unknownver1"));
        std::fs::create_dir(&unknown_version).unwrap();
        std::fs::write(
            unknown_version.join(OWNERSHIP_FILE),
            serde_json::json!({"format_version": 99, "sandbox_id": "unknownver1"}).to_string(),
        )
        .unwrap();
        let corrupt = candidate_dir(parent.path(), "corrupt001", None);
        std::fs::write(corrupt.join(OWNERSHIP_FILE), "{not json").unwrap();
        candidate_dir(parent.path(), "missingrec1", None);
        let mut prepared = running_record("prepared01", service_dead.clone(), child_dead.clone());
        prepared.state = "prepared".to_string();
        prepared.child = None;
        candidate_dir(parent.path(), "prepared01", Some(&prepared));

        let outside = tempfile::tempdir().unwrap();
        let sentinel = outside.path().join("sentinel.txt");
        std::fs::write(&sentinel, "do not touch").unwrap();
        std::os::unix::fs::symlink(
            outside.path(),
            parent.path().join(format!("{DIR_PREFIX}link000001")),
        )
        .unwrap();
        std::fs::write(parent.path().join("user-note.txt"), "private user file").unwrap();

        let before = snapshot(parent.path());
        let scan = list_orphans_in(parent.path()).unwrap();
        assert!(scan.parent_exists && scan.parent_secure && scan.platform_supported);
        let after = snapshot(parent.path());
        assert_eq!(before, after, "listing must not modify the parent tree");

        let dead_entry = entry(&scan, "deadone0001");
        assert!(
            dead_entry.candidate.reclaimable,
            "{:?}",
            dead_entry.candidate
        );
        assert!(dead_entry.candidate.reasons.is_empty());
        assert_eq!(
            dead_entry.candidate.candidate_id.as_deref(),
            Some("deadone0001")
        );
        let grant = dead_entry
            .reclaimable
            .as_ref()
            .expect("reclaimable binding");
        assert_eq!(grant.record_digest.len(), 64);

        assert_eq!(
            entry(&scan, "alivechild1").candidate.reasons,
            vec!["child_alive".to_string()]
        );
        assert_eq!(
            entry(&scan, "reusedpid01").candidate.reasons,
            vec!["child_pid_reused".to_string()]
        );
        assert_eq!(
            entry(&scan, "serviceup01").candidate.reasons,
            vec!["service_alive".to_string()]
        );
        assert_eq!(
            entry(&scan, "unknownver1").candidate.reasons,
            vec!["unknown_record_version".to_string()]
        );
        assert_eq!(
            entry(&scan, "corrupt001").candidate.reasons,
            vec!["invalid_record".to_string()]
        );
        assert_eq!(
            entry(&scan, "missingrec1").candidate.reasons,
            vec!["missing_record".to_string()]
        );
        assert_eq!(
            entry(&scan, "prepared01").candidate.reasons,
            vec!["record_incomplete".to_string()]
        );
        assert_eq!(
            entry(&scan, "link000001").candidate.reasons,
            vec!["symlink".to_string()]
        );
        for id in [
            "alivechild1",
            "reusedpid01",
            "serviceup01",
            "unknownver1",
            "corrupt001",
            "missingrec1",
            "prepared01",
            "link000001",
        ] {
            assert!(
                entry(&scan, id).reclaimable.is_none(),
                "{id} must not be reclaimable"
            );
        }
        assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "do not touch");
        assert!(
            scan.entries
                .iter()
                .all(|entry| entry.candidate.directory_name != "user-note.txt")
        );
    }

    #[test]
    fn cleanup_orphan_requires_matching_identity_and_never_follows_links() {
        let parent = private_parent();
        let dead = dead_pid();
        let service_dead = dead_identity(dead);
        let child_dead = dead_identity(dead);

        // Happy path: dead service and child, unchanged directory and record.
        candidate_dir(
            parent.path(),
            "cleanable01",
            Some(&running_record(
                "cleanable01",
                service_dead.clone(),
                child_dead.clone(),
            )),
        );
        let scan = list_orphans_in(parent.path()).unwrap();
        let cleanable = entry(&scan, "cleanable01");
        let binding = cleanable.reclaimable.clone().unwrap();
        let grant = OrphanGrant {
            candidate_id: binding.candidate_id,
            directory_name: binding.directory_name,
            directory_identity: binding.directory_identity,
            record_digest: binding.record_digest,
        };
        let report = cleanup_orphan_in(parent.path(), &grant).unwrap();
        assert!(
            report.directory_removed && report.record_removed && report.processes_verified_exited
        );
        assert!(
            !parent
                .path()
                .join(format!("{DIR_PREFIX}cleanable01"))
                .exists()
        );
        let repeated = cleanup_orphan_in(parent.path(), &grant).unwrap_err();
        assert_eq!(repeated.reason, "candidate_missing");

        // Directory identity changed after listing: reject, preserve sentinel.
        candidate_dir(
            parent.path(),
            "swapdir0001",
            Some(&running_record(
                "swapdir0001",
                service_dead.clone(),
                child_dead.clone(),
            )),
        );
        let scan = list_orphans_in(parent.path()).unwrap();
        let binding = entry(&scan, "swapdir0001").reclaimable.clone().unwrap();
        let stale_grant = OrphanGrant {
            candidate_id: binding.candidate_id,
            directory_name: binding.directory_name,
            directory_identity: binding.directory_identity,
            record_digest: binding.record_digest,
        };
        let swapped_path = parent.path().join(format!("{DIR_PREFIX}swapdir0001"));
        std::fs::remove_dir_all(&swapped_path).unwrap();
        candidate_dir(
            parent.path(),
            "swapdir0001",
            Some(&running_record(
                "swapdir0001",
                service_dead.clone(),
                child_dead.clone(),
            )),
        );
        let sentinel = swapped_path.join("sentinel.txt");
        std::fs::write(&sentinel, "keep me").unwrap();
        let error = cleanup_orphan_in(parent.path(), &stale_grant).unwrap_err();
        assert_eq!(error.reason, "stale_candidate", "{error}");
        assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "keep me");

        // Record changed after listing: reject by record digest.
        candidate_dir(
            parent.path(),
            "recordchg1",
            Some(&running_record(
                "recordchg1",
                service_dead.clone(),
                child_dead.clone(),
            )),
        );
        let scan = list_orphans_in(parent.path()).unwrap();
        let binding = entry(&scan, "recordchg1").reclaimable.clone().unwrap();
        let record_grant = OrphanGrant {
            candidate_id: binding.candidate_id,
            directory_name: binding.directory_name,
            directory_identity: binding.directory_identity,
            record_digest: binding.record_digest,
        };
        let record_path = parent
            .path()
            .join(format!("{DIR_PREFIX}recordchg1"))
            .join(OWNERSHIP_FILE);
        let mut changed = running_record("recordchg1", service_dead.clone(), child_dead.clone());
        changed.created_at = "2026-12-19T00:00:00Z".to_string();
        write_record_at(record_path.parent().unwrap(), &changed).unwrap();
        let error = cleanup_orphan_in(parent.path(), &record_grant).unwrap_err();
        assert_eq!(error.reason, "stale_candidate", "{error}");

        // Active child: even a forged grant must fail the process re-check.
        let current = current_process_identity();
        let alive_path = candidate_dir(
            parent.path(),
            "alive000001",
            Some(&running_record(
                "alive000001",
                service_dead.clone(),
                current,
            )),
        );
        std::fs::write(alive_path.join("sentinel.txt"), "alive sentinel").unwrap();
        let dir = open_dir_nofollow(&alive_path).unwrap();
        let identity = fstat(raw_fd(&dir)).unwrap().identity();
        let record = read_record_at(raw_fd(&dir));
        let RecordRead::Present { digest, .. } = record else {
            panic!("expected record");
        };
        let alive_grant = OrphanGrant {
            candidate_id: "alive000001".to_string(),
            directory_name: format!("{DIR_PREFIX}alive000001"),
            directory_identity: identity,
            record_digest: digest,
        };
        let error = cleanup_orphan_in(parent.path(), &alive_grant).unwrap_err();
        assert_eq!(error.reason, "child_alive", "{error}");
        assert!(alive_path.join("sentinel.txt").exists());

        // Inner symlink is removed without following it.
        let target = tempfile::tempdir().unwrap();
        let outside_file = target.path().join("outside.txt");
        std::fs::write(&outside_file, "outside untouched").unwrap();
        let inner = candidate_dir(
            parent.path(),
            "innerlink1",
            Some(&running_record(
                "innerlink1",
                service_dead.clone(),
                child_dead.clone(),
            )),
        );
        std::os::unix::fs::symlink(target.path(), inner.join("linked-dir")).unwrap();
        let scan = list_orphans_in(parent.path()).unwrap();
        let binding = entry(&scan, "innerlink1").reclaimable.clone().unwrap();
        let inner_grant = OrphanGrant {
            candidate_id: binding.candidate_id,
            directory_name: binding.directory_name,
            directory_identity: binding.directory_identity,
            record_digest: binding.record_digest,
        };
        cleanup_orphan_in(parent.path(), &inner_grant).unwrap();
        assert_eq!(
            std::fs::read_to_string(&outside_file).unwrap(),
            "outside untouched"
        );
        assert!(!inner.exists());

        // Permission failure keeps the record for retry; restoring permissions
        // makes a fresh listing and cleanup succeed.
        use std::os::unix::fs::PermissionsExt;
        if effective_uid() != 0 {
            let perm_path = candidate_dir(
                parent.path(),
                "perm000001",
                Some(&running_record(
                    "perm000001",
                    service_dead.clone(),
                    child_dead.clone(),
                )),
            );
            std::fs::write(perm_path.join("blocked.txt"), "x").unwrap();
            let scan = list_orphans_in(parent.path()).unwrap();
            let binding = entry(&scan, "perm000001").reclaimable.clone().unwrap();
            let perm_grant = OrphanGrant {
                candidate_id: binding.candidate_id,
                directory_name: binding.directory_name,
                directory_identity: binding.directory_identity,
                record_digest: binding.record_digest,
            };
            std::fs::set_permissions(&perm_path, std::fs::Permissions::from_mode(0o500)).unwrap();
            let error = cleanup_orphan_in(parent.path(), &perm_grant).unwrap_err();
            assert!(
                matches!(
                    error.reason.as_str(),
                    "permission_denied" | "cleanup_failed"
                ),
                "{error}"
            );
            assert!(
                perm_path.join(OWNERSHIP_FILE).exists(),
                "record must stay for retry"
            );
            std::fs::set_permissions(&perm_path, std::fs::Permissions::from_mode(0o700)).unwrap();
            let scan = list_orphans_in(parent.path()).unwrap();
            let binding = entry(&scan, "perm000001").reclaimable.clone().unwrap();
            let retry_grant = OrphanGrant {
                candidate_id: binding.candidate_id,
                directory_name: binding.directory_name,
                directory_identity: binding.directory_identity,
                record_digest: binding.record_digest,
            };
            cleanup_orphan_in(parent.path(), &retry_grant).unwrap();
            assert!(!perm_path.exists());
        }
    }

    #[test]
    fn stored_identity_with_other_start_is_reused_not_alive() {
        let current = current_process_identity();
        let forged = ProcessIdentity {
            pid: current.pid,
            start: "darwin:0:0".into(),
        };
        if forged.start != current.start {
            assert_eq!(inspect_process(&forged), ProcessVerdict::Reused);
        }
        let impossible = ProcessIdentity {
            pid: 0,
            start: "x".into(),
        };
        assert!(matches!(
            inspect_process(&impossible),
            ProcessVerdict::Unknown(_)
        ));
    }
}
