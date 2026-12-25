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

/// Lets this thread use the processor and the disk only when others don't need them.
#[cfg(target_os = "macos")]
pub fn stay_in_the_background() {
    // SAFETY: plain arguments; affects only the calling thread. A failure is harmless.
    unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0) };
}

#[cfg(not(target_os = "macos"))]
pub fn stay_in_the_background() {}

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

/// A time in milliseconds since 1970 as local date and time.
pub fn local_time(milliseconds: u64) -> String {
    let seconds = (milliseconds / 1000) as libc::time_t;
    // SAFETY: `tm` is plain numbers, for which zero is valid, and is only written to.
    let time = unsafe {
        let mut time = std::mem::zeroed::<libc::tm>();
        libc::localtime_r(&seconds, &mut time);
        time
    };
    let (year, month) = (time.tm_year + 1900, time.tm_mon + 1);
    format!("{year}-{month:02}-{:02} {:02}:{:02}", time.tm_mday, time.tm_hour, time.tm_min)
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub id: i32,
    pub name: String,
}

/// The app that a running program is part of. Apps have helpers, which are apps
/// inside the app, so this is the outermost one.
#[cfg(target_os = "macos")]
pub fn app_of(program: &Program) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is as long as the call is told.
    let length = unsafe { libc::proc_pidpath(program.id, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    let path = std::ffi::OsStr::from_bytes(buffer.get(..usize::try_from(length).ok()?)?);
    outermost_app(path.as_ref())
}

#[cfg(not(target_os = "macos"))]
pub fn app_of(_: &Program) -> Option<std::path::PathBuf> {
    None
}

fn outermost_app(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let is_app = |path: &&std::path::Path| path.extension().is_some_and(|end| end == "app");
    path.ancestors().skip(1).filter(is_app).last().map(Into::into)
}

/// The files and folders this user's programs have open. Leaves out the helpers
/// this program starts: until they run, they hold copies of our own open files.
pub fn open_files() -> std::io::Result<Vec<(Program, std::path::PathBuf)>> {
    use std::io::Error;
    // SAFETY: always succeeds and has no arguments.
    let user = unsafe { libc::geteuid() }.to_string();
    let output = std::process::Command::new("/usr/sbin/lsof")
        .args(["-w", "-n", "-P", "-F", "pRcn", "-u", &user])
        // Otherwise lsof escapes letters outside ASCII.
        .env("LC_ALL", "en_US.UTF-8")
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let me = std::process::id().to_string();
    let mut found_me = false;
    let mut is_our_child = false;
    let mut program = Program { id: 0, name: String::new() };
    let mut files = Vec::new();
    for line in text.lines() {
        match line.split_at_checked(1) {
            Some(("p", id)) => {
                found_me |= id == me;
                is_our_child = false;
                program.id = id.parse().unwrap_or(0);
            }
            Some(("R", parent)) => is_our_child = parent == me,
            Some(("c", name)) => program.name = name.to_owned(),
            Some(("n", path)) if path.starts_with('/') && !is_our_child => {
                files.push((program.clone(), path.into()))
            }
            _ => {}
        }
    }
    // lsof reports small problems with the same exit code as real ones, so see
    // whether it lists at least this program.
    if found_me { Ok(files) } else { Err(Error::other("lsof gave no answer")) }
}

/// Exchanges two items in one step, so that neither name is ever missing.
#[cfg(target_os = "macos")]
pub fn swap(one: &std::path::Path, other: &std::path::Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let (one, other) =
        (CString::new(one.as_os_str().as_bytes())?, CString::new(other.as_os_str().as_bytes())?);
    // SAFETY: two valid C strings.
    match unsafe { libc::renamex_np(one.as_ptr(), other.as_ptr(), libc::RENAME_SWAP) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Copies permissions, dates, flags, access lists and extended attributes, but
/// not the contents. Works on a symlink itself.
#[cfg(target_os = "macos")]
pub fn copy_metadata(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    // `copyfile` leaves this one out. It goes first, because a locked item refuses it.
    copy_creation_date(from, to);
    let (from, to) = (CString::new(from.as_os_str().as_bytes())?, CString::new(to.as_os_str().as_bytes())?);
    let flags = libc::COPYFILE_METADATA | libc::COPYFILE_NOFOLLOW_SRC | libc::COPYFILE_NOFOLLOW_DST;
    // SAFETY: two valid C strings, and no state.
    match unsafe { libc::copyfile(from.as_ptr(), to.as_ptr(), std::ptr::null_mut(), flags) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Not worth failing for: every other date is copied by `copyfile`.
#[cfg(target_os = "macos")]
fn copy_creation_date(from: &std::path::Path, to: &std::path::Path) {
    use std::os::macos::fs::MetadataExt;
    use std::os::unix::ffi::OsStrExt;
    let Ok(meta) = from.symlink_metadata() else { return };
    let Ok(to) = std::ffi::CString::new(to.as_os_str().as_bytes()) else { return };
    let mut time = libc::timespec { tv_sec: meta.st_birthtime(), tv_nsec: meta.st_birthtime_nsec() };
    // SAFETY: a struct of plain integers.
    let mut list: libc::attrlist = unsafe { std::mem::zeroed() };
    list.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    list.commonattr = libc::ATTR_CMN_CRTIME;
    // SAFETY: a valid C string, and a buffer of the size passed.
    unsafe {
        libc::setattrlist(
            to.as_ptr(),
            (&raw mut list).cast(),
            (&raw mut time).cast(),
            std::mem::size_of::<libc::timespec>(),
            libc::FSOPT_NOFOLLOW,
        )
    };
}

/// Sets the flags of an item itself, such as "locked".
#[cfg(target_os = "macos")]
pub fn set_flags(path: &std::path::Path, flags: u32) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a valid C string.
    match unsafe { libc::lchflags(path.as_ptr(), flags) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Keeps this file's data out of the memory cache, so that reading it back shows
/// what is really on the drive. Only a hint, so failing is fine.
#[cfg(target_os = "macos")]
pub fn skip_cache(file: &std::fs::File) {
    use std::os::fd::AsRawFd;
    // SAFETY: an open file, and a plain integer argument.
    unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) };
}

/// Waits until everything written to the volume of `path` is stored for good.
#[cfg(target_os = "macos")]
pub fn flush_volume(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    // Values from <unistd.h>.
    const FULL_SYNC: libc::c_int = 1;
    const WAIT: libc::c_int = 2;
    unsafe extern "C" {
        fn sync_volume_np(path: *const libc::c_char, flags: libc::c_int) -> libc::c_int;
    }
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a valid C string.
    match unsafe { sync_volume_np(path.as_ptr(), FULL_SYNC | WAIT) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(target_os = "macos")]
fn volume_attribute(mount_point: &std::path::Path, attribute: u32) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(mount_point.as_os_str().as_bytes()).ok()?;
    // SAFETY: a struct of plain integers.
    let mut list: libc::attrlist = unsafe { std::mem::zeroed() };
    list.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    list.volattr = libc::ATTR_VOL_INFO | attribute;
    let mut buffer = vec![0u8; 1024];
    // SAFETY: valid pointers, and the size of the buffer.
    let status = unsafe {
        libc::getattrlist(path.as_ptr(), (&raw mut list).cast(), buffer.as_mut_ptr().cast(), buffer.len(), 0)
    };
    let length = u32::from_ne_bytes(buffer[..4].try_into().ok()?) as usize;
    if status != 0 || length < 4 || length > buffer.len() {
        return None;
    }
    buffer.truncate(length);
    Some(buffer.split_off(4))
}

/// Tells volumes apart, also after they were renamed or plugged in elsewhere.
#[cfg(target_os = "macos")]
pub fn volume_uuid(mount_point: &std::path::Path) -> Option<String> {
    let bytes: [u8; 16] = volume_attribute(mount_point, libc::ATTR_VOL_UUID)?.get(..16)?.try_into().ok()?;
    (bytes != [0; 16]).then(|| uuid::Uuid::from_bytes(bytes).hyphenated().to_string().to_uppercase())
}

#[cfg(target_os = "macos")]
pub fn volume_name(mount_point: &std::path::Path) -> Option<String> {
    let answer = volume_attribute(mount_point, libc::ATTR_VOL_NAME)?;
    // Where the name starts, counted from here, and its length.
    let start = i32::from_ne_bytes(answer.get(..4)?.try_into().ok()?);
    let length = u32::from_ne_bytes(answer.get(4..8)?.try_into().ok()?) as usize;
    let start = usize::try_from(start).ok()?;
    let name = answer.get(start..start.checked_add(length)?)?;
    Some(String::from_utf8_lossy(name).trim_end_matches('\0').to_owned())
}

/// Data that finds a folder again after it was renamed or moved on its volume.
#[cfg(target_os = "macos")]
pub fn bookmark(path: &std::path::Path) -> Option<Vec<u8>> {
    use objc2_foundation::{NSURL, NSURLBookmarkCreationOptions};
    let url = NSURL::from_directory_path(path)?;
    let data = url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
        NSURLBookmarkCreationOptions::empty(),
        None,
        None,
    );
    data.ok().map(|data| data.to_vec())
}

/// Follows a bookmark. Never asks the user anything, and never connects a drive.
#[cfg(target_os = "macos")]
pub fn follow_bookmark(bookmark: &[u8]) -> Option<std::path::PathBuf> {
    use objc2_foundation::{NSData, NSURL, NSURLBookmarkResolutionOptions};
    let options = NSURLBookmarkResolutionOptions::WithoutUI | NSURLBookmarkResolutionOptions::WithoutMounting;
    let data = NSData::with_bytes(bookmark);
    // SAFETY: there is no place to report that the bookmark is old.
    let url = unsafe {
        NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
            &data,
            options,
            None,
            std::ptr::null_mut(),
        )
    };
    url.ok()?.to_file_path()
}

/// True for an item that iCloud keeps in sync. Replacing it by a link would
/// remove it from the user's other devices.
#[cfg(target_os = "macos")]
pub fn is_in_icloud(path: &std::path::Path) -> bool {
    use objc2_foundation::{NSFileManager, NSURL};
    NSURL::from_file_path(path).is_some_and(|url| NSFileManager::defaultManager().isUbiquitousItemAtURL(&url))
}

/// An access list can forbid deleting an item to everyone, also its owner.
#[cfg(target_os = "macos")]
pub fn remove_access_list(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;
    const ACL_TYPE_EXTENDED: libc::c_int = 0x100;
    unsafe extern "C" {
        fn acl_init(count: libc::c_int) -> *mut libc::c_void;
        fn acl_set_link_np(
            path: *const libc::c_char,
            kind: libc::c_int,
            acl: *mut libc::c_void,
        ) -> libc::c_int;
        fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
    }
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return };
    // SAFETY: a valid C string, and an empty list that is freed once. If this
    // fails, deleting the item fails too and reports why.
    unsafe {
        let acl = acl_init(0);
        if !acl.is_null() {
            acl_set_link_np(path.as_ptr(), ACL_TYPE_EXTENDED, acl);
            acl_free(acl);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::outermost_app;
    use std::path::Path;

    #[test]
    fn a_helper_belongs_to_its_app() {
        let app = |path: &str| outermost_app(Path::new(path)).map(|app| app.display().to_string());
        let helper = "/Applications/Code.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper";
        assert_eq!(app(helper), Some("/Applications/Code.app".into()));
        assert_eq!(
            app("/Applications/Notes.app/Contents/MacOS/Notes"),
            Some("/Applications/Notes.app".into())
        );
        assert_eq!(app("/usr/sbin/tool"), None);
        assert_eq!(app("/opt/tool.app"), None);
    }

    /// A program that this one starts holds copies of our open files until it
    /// runs, which can take seconds on a busy Mac. That is not someone using them.
    #[cfg(target_os = "macos")]
    #[test]
    fn open_files_leaves_out_what_our_own_children_inherit() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().canonicalize().unwrap().join("file");
        std::fs::write(&path, "x").unwrap();
        let users = || super::open_files().unwrap().into_iter().filter(|(_, open)| *open == path).count();
        let file = std::fs::File::open(&path).unwrap();
        assert_eq!(users(), 1);
        let mut child = std::process::Command::new("/bin/sleep").arg("30").stdin(file).spawn().unwrap();
        let left = users();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(left, 0);
    }
}
