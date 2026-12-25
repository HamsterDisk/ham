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
