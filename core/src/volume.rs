use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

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

/// A disk or part of one that is connected now.
#[derive(Debug, Clone, Serialize)]
pub struct Mounted {
    pub mount_point: PathBuf,
    pub name: String,
    /// Stays the same wherever the volume is plugged in. Not every kind has one.
    pub uuid: Option<String>,
    pub file_system: String,
    pub writable: bool,
    /// False for volumes that macOS hides, such as its own.
    pub visible: bool,
    /// Volumes with the same container share their free space.
    pub container: String,
    pub total: u64,
    pub free: u64,
}

impl Mounted {
    /// Only APFS keeps everything about a file: its links, dates and attributes.
    pub fn is_apfs(&self) -> bool {
        self.file_system == "apfs"
    }

    /// macOS keeps small volumes of its own on every Mac, some of them writable.
    pub fn is_part_of_macos(&self) -> bool {
        self.mount_point == Path::new("/")
            || ["/System", "/private/var/vm", "/Volumes/Recovery"]
                .iter()
                .any(|folder| self.mount_point.starts_with(folder))
    }

    pub fn is_time_machine(&self) -> bool {
        ["Backups.backupdb", "backup_manifest.plist", ".com.apple.timemachine.donotpresent"]
            .iter()
            .any(|name| self.mount_point.join(name).symlink_metadata().is_ok())
    }
}

/// All connected volumes, without waiting for network drives that don't answer.
#[cfg(target_os = "macos")]
pub fn mounted() -> io::Result<Vec<Mounted>> {
    // SAFETY: with no buffer, this only counts the volumes.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    // A few more, in case one is connected right now.
    let mut found: Vec<libc::statfs> = Vec::with_capacity(count as usize + 8);
    let bytes = found.capacity() * std::mem::size_of::<libc::statfs>();
    // SAFETY: the buffer has the size passed, and the kernel reports how many it filled.
    unsafe {
        let count = libc::getfsstat(found.as_mut_ptr(), bytes as libc::c_int, libc::MNT_NOWAIT);
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        found.set_len(count as usize);
    }
    Ok(found.iter().map(describe).collect())
}

/// The volume that holds `path`.
#[cfg(target_os = "macos")]
pub fn mounted_at(path: &Path) -> io::Result<Mounted> {
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: valid C string and a buffer of the right type; read only on success.
    let fs = unsafe {
        if libc::statfs(c_path.as_ptr(), fs.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        fs.assume_init()
    };
    Ok(describe(&fs))
}

#[cfg(target_os = "macos")]
fn describe(fs: &libc::statfs) -> Mounted {
    use std::ffi::OsStr;
    // SAFETY: the kernel fills these with NUL-terminated strings.
    let text = |chars: &[libc::c_char]| unsafe { CStr::from_ptr(chars.as_ptr()) }.to_owned();
    let mount_point = PathBuf::from(OsStr::from_bytes(text(&fs.f_mntonname).to_bytes()));
    let device = text(&fs.f_mntfromname).to_string_lossy().into_owned();
    let device = device.rsplit("/dev/").next().unwrap_or_default();
    // "disk3s1s1" is a part of "disk3".
    let digits =
        device.strip_prefix("disk").map_or(0, |rest| rest.bytes().take_while(u8::is_ascii_digit).count());
    let container = if digits > 0 { device[..4 + digits].to_owned() } else { device.to_owned() };
    let block = u64::from(fs.f_bsize);
    let file_system = text(&fs.f_fstypename).to_string_lossy().into_owned();
    // Asking a network drive could wait for a long time.
    let is_local = fs.f_flags & libc::MNT_LOCAL as u32 != 0;
    let uuid = if is_local { crate::platform::volume_uuid(&mount_point) } else { None };
    let name = if is_local { crate::platform::volume_name(&mount_point) } else { None };
    let last = || mount_point.file_name().map_or("/".into(), |name| name.to_string_lossy().into_owned());
    Mounted {
        name: name.filter(|name| !name.is_empty()).unwrap_or_else(last),
        uuid,
        file_system,
        writable: fs.f_flags & libc::MNT_RDONLY as u32 == 0,
        visible: fs.f_flags & libc::MNT_DONTBROWSE as u32 == 0,
        container,
        total: fs.f_blocks * block,
        free: fs.f_bavail * block,
        mount_point,
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn knows_the_volumes_of_macos() {
        let at = |path: &str| Mounted { mount_point: path.into(), ..mounted_at(Path::new("/")).unwrap() };
        for path in ["/", "/System/Volumes/Data", "/System/Volumes/Hardware", "/Volumes/Recovery"] {
            assert!(at(path).is_part_of_macos(), "{path}");
        }
        for path in ["/Volumes/SSD", "/Volumes/Recovery 2", "/private/tmp/drive"] {
            assert!(!at(path).is_part_of_macos(), "{path}");
        }
    }
}
