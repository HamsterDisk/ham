//! The few macOS calls the standard library does not cover.

/// Makes this thread's reads leave no trace: no access-time updates, and no
/// downloading of iCloud files that are only placeholders on this Mac.
#[cfg(target_os = "macos")]
pub fn read_without_side_effects() {
    // Values from <sys/resource.h>.
    const TYPE_ATIME_UPDATES: libc::c_int = 2;
    const TYPE_MATERIALIZE_DATALESS: libc::c_int = 3;
    const SCOPE_THREAD: libc::c_int = 1;
    const OFF: libc::c_int = 1;
    unsafe extern "C" {
        fn setiopolicy_np(iotype: libc::c_int, scope: libc::c_int, policy: libc::c_int) -> libc::c_int;
    }
    // SAFETY: plain integer arguments; affects only the calling thread.
    // A failure is harmless: placeholders are also checked by flag.
    unsafe {
        setiopolicy_np(TYPE_ATIME_UPDATES, SCOPE_THREAD, OFF);
        setiopolicy_np(TYPE_MATERIALIZE_DATALESS, SCOPE_THREAD, OFF);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn read_without_side_effects() {}

/// Bytes that deleting this file would free at once: those not shared with an
/// APFS clone or held by a snapshot. `None` if the disk can't tell.
#[cfg(target_os = "macos")]
pub fn private_size(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    // Values from <sys/attr.h>.
    const CMNEXT_PRIVATESIZE: u32 = 0x8;
    const NOFOLLOW: u32 = 0x1;
    const CMN_EXTENDED: u32 = 0x20;
    #[repr(C)]
    #[derive(Default)]
    struct AttrList {
        bitmap_count: u16,
        reserved: u16,
        common: u32,
        volume: u32,
        dir: u32,
        file: u32,
        fork: u32,
    }
    #[repr(C, packed(4))]
    #[derive(Default)]
    struct Answer {
        length: u32,
        size: i64,
    }
    unsafe extern "C" {
        fn getattrlist(
            path: *const libc::c_char,
            list: *mut AttrList,
            buffer: *mut Answer,
            size: usize,
            options: u32,
        ) -> libc::c_int;
    }
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut list = AttrList { bitmap_count: 5, fork: CMNEXT_PRIVATESIZE, ..AttrList::default() };
    let mut answer = Answer::default();
    let expected = std::mem::size_of::<Answer>();
    // SAFETY: valid C string, and buffers that match the sizes passed.
    let status =
        unsafe { getattrlist(path.as_ptr(), &mut list, &mut answer, expected, NOFOLLOW | CMN_EXTENDED) };
    let complete = status == 0 && answer.length as usize == expected;
    complete.then(|| u64::try_from(answer.size).ok()).flatten()
}

#[cfg(not(target_os = "macos"))]
pub fn private_size(_: &std::path::Path) -> Option<u64> {
    None
}

/// True for an item whose content lives only in iCloud or another cloud drive.
#[cfg(target_os = "macos")]
pub fn is_cloud_only(meta: &std::fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    const SF_DATALESS: u32 = 0x4000_0000;
    meta.st_flags() & SF_DATALESS != 0
}

#[cfg(not(target_os = "macos"))]
pub fn is_cloud_only(_: &std::fs::Metadata) -> bool {
    false
}

/// Moves an item to the Trash of the disk it is on, and returns its new place.
/// If there is no Trash, this fails and the item stays.
#[cfg(target_os = "macos")]
pub fn move_to_trash(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    use objc2_foundation::{NSFileManager, NSURL};
    use std::io::Error;
    // A symlink itself must never be followed, and a lossy name could be another item.
    let url = NSURL::from_file_path(path).ok_or_else(|| Error::other("macOS can't handle this path"))?;
    let mut trashed = None;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, Some(&mut trashed))
        .map_err(|error| Error::other(error.localizedDescription().to_string()))?;
    trashed
        .and_then(|url| url.to_file_path())
        .ok_or_else(|| Error::other("it was moved to the Trash, but macOS did not say where"))
}

#[cfg(not(target_os = "macos"))]
pub fn move_to_trash(_: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Like `rename`, but fails if there is something at `to`.
#[cfg(target_os = "macos")]
pub fn rename_without_replacing(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let (from, to) = (CString::new(from.as_os_str().as_bytes())?, CString::new(to.as_os_str().as_bytes())?);
    // SAFETY: two valid C strings.
    match unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn rename_without_replacing(_: &std::path::Path, _: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// The files and folders this user's programs have open, with the program names.
pub fn open_files() -> std::io::Result<Vec<(String, std::path::PathBuf)>> {
    use std::io::Error;
    // SAFETY: always succeeds and has no arguments.
    let user = unsafe { libc::geteuid() }.to_string();
    let output = std::process::Command::new("/usr/sbin/lsof")
        .args(["-w", "-n", "-P", "-F", "pcn", "-u", &user])
        // Otherwise lsof escapes letters outside ASCII.
        .env("LC_ALL", "en_US.UTF-8")
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let me = std::process::id().to_string();
    let mut found_me = false;
    let mut program = "";
    let mut files = Vec::new();
    for line in text.lines() {
        match line.split_at_checked(1) {
            Some(("p", id)) => found_me |= id == me,
            Some(("c", name)) => program = name,
            Some(("n", path)) if path.starts_with('/') => files.push((program.to_owned(), path.into())),
            _ => {}
        }
    }
    // lsof reports small problems with the same exit code as real ones, so see
    // whether it lists at least this program.
    if found_me { Ok(files) } else { Err(Error::other("lsof gave no answer")) }
}
