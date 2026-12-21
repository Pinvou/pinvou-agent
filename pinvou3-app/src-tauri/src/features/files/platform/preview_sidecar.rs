//! Hardened open of a direct sidecar image child inside a conversion tempdir.
//!
//! The preview sanitizer must not validate a pathname and then reopen it:
//! between check and read the entry could be replaced with a symlink (the
//! tempdir name is timestamp-predictable). The platform adapters here open the
//! child once from a pinned parent directory without following links, so the
//! caller can fstat and read from the returned handle.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Component, Path};

/// Open one direct child of `dir_canonical` for reading without following a
/// final symlink/reparse point. Missing entries return `Ok(None)`; links and
/// non-direct-child names are refused.
pub(in crate::features::files) fn open_direct_child(
    dir_canonical: &Path,
    name: &OsStr,
) -> io::Result<Option<File>> {
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sidecar name must be one direct child component",
            ));
        }
    }
    open_direct_child_impl(dir_canonical, name)
}

#[cfg(unix)]
fn open_direct_child_impl(dir_canonical: &Path, name: &OsStr) -> io::Result<Option<File>> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    use std::os::unix::ffi::OsStrExt as _;

    if !dir_canonical.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "conversion tempdir must be absolute",
        ));
    }
    // SAFETY: the literal root name is NUL terminated; a successful fd is
    // immediately adopted by `File`, whose Drop closes it.
    let root_fd = unsafe {
        libc::open(
            c"/".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if root_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: root_fd is non-negative and not yet owned by any object.
    let mut current = unsafe { File::from_raw_fd(root_fd) };
    for component in dir_canonical.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                let part = CString::new(part.as_bytes()).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "tempdir contains NUL")
                })?;
                // SAFETY: `current` holds the live parent directory fd, `part`
                // is NUL terminated and alive for the call; O_NOFOLLOW and
                // O_DIRECTORY pin each component to a real directory.
                let fd = unsafe {
                    libc::openat(
                        current.as_raw_fd(),
                        part.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                    )
                };
                if fd < 0 {
                    let error = io::Error::last_os_error();
                    return if error.kind() == io::ErrorKind::NotFound {
                        Ok(None)
                    } else {
                        Err(error)
                    };
                }
                // SAFETY: fd is non-negative and not yet adopted; assigning
                // drops the previous handle after this one takes ownership.
                current = unsafe { File::from_raw_fd(fd) };
            }
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "conversion tempdir is not a normalized absolute path",
                ));
            }
        }
    }
    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "sidecar name contains NUL"))?;
    // SAFETY: `current` is a live directory fd, `name` is a single NUL
    // terminated component alive for the call; O_NOFOLLOW rejects a swapped
    // symlink and O_NONBLOCK keeps a planted FIFO from blocking the open.
    let fd = unsafe {
        libc::openat(
            current.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(error)
        };
    }
    // SAFETY: fd is non-negative and freshly returned by openat, not yet owned.
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}

#[cfg(windows)]
fn open_direct_child_impl(dir_canonical: &Path, name: &OsStr) -> io::Result<Option<File>> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };

    let mut options = std::fs::OpenOptions::new();
    options
        .access_mode(FILE_GENERIC_READ)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    match options.open(dir_canonical.join(name)) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(not(any(unix, windows)))]
fn open_direct_child_impl(_dir_canonical: &Path, _name: &OsStr) -> io::Result<Option<File>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "hardened sidecar open is unsupported on this platform",
    ))
}
