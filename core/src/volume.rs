use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Volume {
    pub mount_point: String,
    pub total: u64,
    pub free: u64,
}

/// Total and free space of the volume that holds `path`.
#[cfg(target_os = "macos")]
pub fn volume(path: &Path) -> io::Result<Volume> {
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: valid C string and a buffer of the right type; read only on success.
    let fs = unsafe {
        if libc::statfs(c_path.as_ptr(), fs.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        fs.assume_init()
    };
    // SAFETY: the kernel fills f_mntonname with a NUL-terminated string.
    let mount_point = unsafe { CStr::from_ptr(fs.f_mntonname.as_ptr()) };
    let block = u64::from(fs.f_bsize);
    Ok(Volume {
        mount_point: mount_point.to_string_lossy().into_owned(),
        total: fs.f_blocks * block,
        free: fs.f_bavail * block,
    })
}
