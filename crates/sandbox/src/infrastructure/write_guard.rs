use std::ffi::{CString, c_int, c_long, c_uint};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const CREATE_RULESET_VERSION: c_uint = 1;
const NO_FLAGS: c_uint = 0;
const RULE_PATH_BENEATH: c_int = 1;
// The first version that lets a process move files between folders.
const OLDEST_ABI: c_long = 2;

const WRITE_FILE: u64 = 1 << 1;
const REMOVE_DIR: u64 = 1 << 4;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_CHAR: u64 = 1 << 6;
const MAKE_DIR: u64 = 1 << 7;
const MAKE_REG: u64 = 1 << 8;
const MAKE_SOCK: u64 = 1 << 9;
const MAKE_FIFO: u64 = 1 << 10;
const MAKE_BLOCK: u64 = 1 << 11;
const MAKE_SYM: u64 = 1 << 12;
const REFER: u64 = 1 << 13;
const CHANGES: u64 = WRITE_FILE
    | REMOVE_DIR
    | REMOVE_FILE
    | MAKE_CHAR
    | MAKE_DIR
    | MAKE_REG
    | MAKE_SOCK
    | MAKE_FIFO
    | MAKE_BLOCK
    | MAKE_SYM
    | REFER;

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
}

#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: c_int,
}

pub fn can_protect_folders() -> bool {
    // SAFETY: a null attribute with size 0 only asks for the version.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0_usize,
            CREATE_RULESET_VERSION,
        )
    };
    abi >= OLDEST_ABI
}

/// Stops this process and everything it starts from changing `folder`, or adding and removing entries next to it
/// or above it. Landlock only grants access, so every other entry on the way down to `folder` is granted.
pub(super) fn protect(folder: &Path) -> io::Result<()> {
    let folder = folder.canonicalize()?;
    let ruleset = create_ruleset()?;
    let mut inside = folder.as_path();
    while let Some(parent) = inside.parent() {
        for entry in std::fs::read_dir(parent)?.flatten().map(|entry| entry.path()).filter(|path| path != inside) {
            allow_changes(&ruleset, &entry)?;
        }
        inside = parent;
    }
    // SAFETY: plain syscalls; `ruleset` is an open ruleset descriptor.
    unsafe {
        checked(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).into())?;
        checked(libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), NO_FLAGS))?;
    }
    Ok(())
}

fn create_ruleset() -> io::Result<OwnedFd> {
    let attr = RulesetAttr { handled_access_fs: CHANGES };
    // SAFETY: `attr` is valid for the size given; the returned descriptor is owned by nobody else.
    unsafe {
        let fd = checked(libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const attr,
            size_of::<RulesetAttr>(),
            NO_FLAGS,
        ))?;
        Ok(OwnedFd::from_raw_fd(c_int::try_from(fd).map_err(io::Error::other)?))
    }
}

fn allow_changes(ruleset: &OwnedFd, path: &Path) -> io::Result<()> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `name` is a valid C string; the returned descriptor is owned by nobody else.
    let opened = unsafe {
        let fd = libc::open(name.as_ptr(), libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC);
        if fd < 0 {
            // Entries come and go while other jobs run; an entry without a rule stays closed to this job.
            return Ok(());
        }
        std::fs::File::from(OwnedFd::from_raw_fd(fd))
    };
    let kind = opened.metadata()?.file_type();
    if kind.is_symlink() {
        return Ok(());
    }
    let allowed_access = if kind.is_dir() { CHANGES } else { WRITE_FILE };
    let attr = PathBeneathAttr { allowed_access, parent_fd: opened.as_raw_fd() };
    // SAFETY: `attr` holds an open descriptor and outlives the call.
    unsafe {
        checked(libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            RULE_PATH_BENEATH,
            &raw const attr,
            NO_FLAGS,
        ))?;
    }
    Ok(())
}

fn checked(result: c_long) -> io::Result<c_long> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}
