//! `uninstall --purge`: delete the bridge's own files from its data folder and nothing else.
//!
//! The folder is opened once, without following links, and every check and deletion after that is
//! made relative to the open folder (`openat`, `fstatat`, `unlinkat`). Swapping the folder, or its
//! `stop` folder, for a link while purge runs can't redirect a deletion somewhere else.
use crate::db;
use anyhow::{Context, Result, bail};
use std::ffi::CString;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const DB_FILES: [&str; 4] = [
    "bridge.sqlite",
    "bridge.sqlite-wal",
    "bridge.sqlite-shm",
    "bridge.sqlite-journal",
];

fn cstr(s: &str) -> Result<CString> {
    CString::new(s).context("file name with a NUL byte")
}

fn last_err() -> std::io::Error {
    std::io::Error::last_os_error()
}

/// Open a folder by path, refusing a link in its last component.
fn open_dir(path: &Path) -> std::io::Result<OwnedFd> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // SAFETY: a valid C string and plain flags; the result is checked.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        Err(last_err())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

/// Open an entry of an open folder without following a link.
fn open_at(dir: RawFd, name: &str, flags: libc::c_int) -> Result<std::io::Result<OwnedFd>> {
    let c = cstr(name)?;
    // SAFETY: `dir` is an open folder and `c` a valid C string; the result is checked.
    let fd = unsafe { libc::openat(dir, c.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    Ok(if fd < 0 {
        Err(last_err())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    })
}

/// `lstat` of an entry of an open folder: None when it doesn't exist.
fn stat_at(dir: RawFd, name: &str) -> Result<Option<libc::stat>> {
    let c = cstr(name)?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid folder, C string and output buffer.
    if unsafe { libc::fstatat(dir, c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0 {
        return Ok(Some(st));
    }
    let e = last_err();
    if e.kind() == std::io::ErrorKind::NotFound {
        Ok(None)
    } else {
        Err(e).with_context(|| format!("check {name}"))
    }
}

fn fstat(fd: RawFd) -> Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid descriptor and output buffer.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(last_err()).context("fstat");
    }
    Ok(st)
}

fn is_reg(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFREG
}

fn is_dir(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFDIR
}

fn mine(st: &libc::stat) -> bool {
    // SAFETY: getuid can't fail.
    st.st_uid == unsafe { libc::getuid() }
}

/// Delete a regular file of this user from an open folder. Returns whether one was deleted.
fn remove_file_at(dir: RawFd, name: &str) -> Result<bool> {
    match stat_at(dir, name)? {
        Some(st) if is_reg(&st) && mine(&st) => {
            let c = cstr(name)?;
            // SAFETY: valid folder and C string.
            if unsafe { libc::unlinkat(dir, c.as_ptr(), 0) } != 0 {
                return Err(last_err()).with_context(|| format!("delete {name}"));
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Names in an open folder.
fn list(dir: RawFd) -> Result<Vec<String>> {
    // fdopendir takes over the descriptor it is given, so it gets its own copy of the folder.
    let own = open_at(dir, ".", libc::O_RDONLY | libc::O_DIRECTORY)??;
    let raw = own.as_raw_fd();
    std::mem::forget(own);
    // SAFETY: `raw` is an open folder descriptor that fdopendir now owns; closedir releases it.
    let d = unsafe { libc::fdopendir(raw) };
    if d.is_null() {
        unsafe { libc::close(raw) };
        return Err(last_err()).context("list folder");
    }
    let mut out = Vec::new();
    loop {
        // SAFETY: `d` is a valid DIR*; the entry is read before the next call.
        let e = unsafe { libc::readdir(d) };
        if e.is_null() {
            break;
        }
        let name = unsafe { std::ffi::CStr::from_ptr((*e).d_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        if name != "." && name != ".." {
            out.push(name);
        }
    }
    unsafe { libc::closedir(d) };
    Ok(out)
}

/// The marker read through the open folder: a regular file of this user with the right first line.
fn marker_ok(dir: RawFd) -> Result<bool> {
    let Some(st) = stat_at(dir, db::MARKER)? else {
        return Ok(false);
    };
    if !is_reg(&st) || !mine(&st) {
        return Ok(false);
    }
    let Ok(fd) = open_at(dir, db::MARKER, libc::O_RDONLY)? else {
        return Ok(false);
    };
    let st2 = fstat(fd.as_raw_fd())?;
    if st2.st_ino != st.st_ino || st2.st_dev != st.st_dev {
        bail!("the marker changed while it was being read; nothing was deleted");
    }
    let mut text = String::new();
    std::fs::File::from(fd)
        .take(4096)
        .read_to_string(&mut text)?;
    Ok(db::marker_text_ok(&text))
}

/// Delete the bridge's own files in `path`: its database and journal files and stop flags (`ALL` or
/// a pair id). Other files stay; while any are left, so do the marker and the folder.
pub fn purge(path: &Path) -> Result<()> {
    let dir = match open_dir(path) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("nothing to purge: {} doesn't exist", path.display());
            return Ok(());
        }
        Err(e) => bail!(
            "{} can't be opened as a plain folder ({e}); nothing was deleted",
            path.display()
        ),
    };
    let d = dir.as_raw_fd();
    let top = fstat(d)?;
    if !is_dir(&top) || !mine(&top) {
        bail!(
            "{} isn't a folder of this user; nothing was deleted",
            path.display()
        );
    }
    if !marker_ok(d)? {
        println!(
            "{} has no valid agent-bridge marker, so it is not treated as the bridge's; nothing was deleted. (`agent-bridge doctor` marks a folder that holds a bridge database.)",
            path.display()
        );
        return Ok(());
    }
    // The database must be the bridge's too: a marker beside someone else's database is refused.
    if let Some(st) = stat_at(d, "bridge.sqlite")? {
        let db_path = path.join("bridge.sqlite");
        let before = std::fs::symlink_metadata(&db_path).ok();
        use std::os::unix::fs::MetadataExt;
        let same = |m: &Option<std::fs::Metadata>| {
            m.as_ref()
                .is_some_and(|m| m.ino() == st.st_ino && m.dev() == st.st_dev as u64)
        };
        if !is_reg(&st)
            || !mine(&st)
            || !same(&before)
            || !db::is_bridge_db(&db_path)
            || !same(&std::fs::symlink_metadata(&db_path).ok())
        {
            bail!(
                "{} is not a bridge database of this user (or it changed during the check); nothing was deleted",
                db_path.display()
            );
        }
    }
    // Bridge processes still running would recreate the files at once.
    let holders = db::db_holders(&path.join("bridge.sqlite"))?;
    if !holders.is_empty() {
        bail!(
            "{} bridge process(es) still have the database open (pids {}). Close those chats or quit the apps, then run purge again; nothing was deleted.",
            holders.len(),
            holders
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let mut removed = 0;
    for name in DB_FILES {
        removed += remove_file_at(d, name)? as usize;
    }
    match open_at(d, "stop", libc::O_RDONLY | libc::O_DIRECTORY)? {
        Ok(stop) => {
            let s = stop.as_raw_fd();
            if mine(&fstat(s)?) {
                for name in list(s)? {
                    if (name == "ALL" || db::valid_pair_id(&name)) && remove_file_at(s, &name)? {
                        removed += 1;
                    }
                }
                let c = cstr("stop")?;
                // Only goes if empty.
                unsafe { libc::unlinkat(d, c.as_ptr(), libc::AT_REMOVEDIR) };
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => println!(
            "left {}: it isn't a plain folder",
            path.join("stop").display()
        ),
    }
    for name in list(d)? {
        if name.starts_with(&format!("{}.tmp-", db::MARKER)) {
            removed += remove_file_at(d, &name)? as usize;
        }
    }
    // The marker goes last, and only when nothing else is left: a folder that keeps other files
    // stays marked, so a later install or purge still recognizes it.
    let mut left: Vec<String> = list(d)?.into_iter().filter(|n| n != db::MARKER).collect();
    if left.is_empty() {
        removed += remove_file_at(d, db::MARKER)? as usize;
        left = list(d)?;
    }
    if left.is_empty() {
        // The path must still name the folder that was emptied.
        use std::os::unix::fs::MetadataExt;
        let now = std::fs::symlink_metadata(path)?;
        if now.ino() == top.st_ino && now.dev() == top.st_dev as u64 && now.is_dir() {
            std::fs::remove_dir(path).with_context(|| format!("delete {}", path.display()))?;
            println!("deleted {} ({removed} bridge files)", path.display());
        } else {
            println!(
                "deleted {removed} bridge files; {} changed meanwhile, so it was left",
                path.display()
            );
        }
    } else {
        println!(
            "deleted {removed} bridge files; kept {} because it holds other files: {}",
            path.display(),
            left.join(", ")
        );
    }
    Ok(())
}
