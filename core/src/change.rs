//! Every delete, rename and link that HamsterDisk makes on the disk goes through
//! this module. Each function checks the "never touch" list again, whatever its
//! caller has checked before.
//!
//! Things leave through the Trash. There are three exceptions: a backup that the
//! user confirmed is no longer needed, an empty folder or link that HamsterDisk
//! made itself, and what is in the Trash already when the user empties it.
//!
//! There is one exception to the "never touch" list: uninstalling an app may move
//! the private folder of that app in Containers to the Trash, and back.

use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use crate::platform;
use crate::rules::Rules;

/// Something that can take an item without destroying it.
pub trait Trash: Send + Sync {
    /// Moves `path` to the Trash and returns where it is now. Must fail, and
    /// leave the item alone, if there is no Trash for it.
    fn trash(&self, path: &Path) -> io::Result<PathBuf>;
}

/// The Trash of macOS.
pub struct SystemTrash;

impl Trash for SystemTrash {
    fn trash(&self, path: &Path) -> io::Result<PathBuf> {
        platform::move_to_trash(path)
    }
}

fn refuse(why: &str, path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, format!("{} {why}", path.display()))
}

/// Looks at where the item really is, whatever links lead to its folder.
fn guard(rules: &Rules, path: &Path) -> io::Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(refuse("can't be changed", path));
    };
    let real = parent.canonicalize()?.join(name);
    if rules.is_protected(path) || rules.is_protected(&real) {
        return Err(refuse("is on the never touch list", path));
    }
    if rules.inside_home(&real).is_some_and(|inside| inside.is_empty()) {
        return Err(refuse("is your home folder", path));
    }
    Ok(())
}

/// Moves an item to the Trash.
pub(crate) fn trash(rules: &Rules, trash: &dyn Trash, path: &Path) -> io::Result<PathBuf> {
    guard(rules, path)?;
    trash.trash(path)
}

/// The private folder of one app in Containers itself, not a link to somewhere or
/// something inside it.
fn guard_container(rules: &Rules, path: &Path) -> io::Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(refuse("can't be changed", path));
    };
    if parent.canonicalize()?.join(name) != path || !rules.is_container(path) {
        return Err(refuse("is not the private folder of an app", path));
    }
    Ok(())
}

/// Moves the private folder of an app to the Trash, for an uninstall in which the
/// user picked it. Reads all of it first, so nothing moves if macOS or the user
/// doesn't allow that, or if a photo library is in it. Returns its size too.
pub(crate) fn trash_container(rules: &Rules, trash: &dyn Trash, path: &Path) -> io::Result<(PathBuf, u64)> {
    guard_container(rules, path)?;
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(refuse("is not a folder", path));
    }
    let allocated = check_container(rules, path, meta.dev())?;
    Ok((trash.trash(path)?, allocated))
}

/// Its size on the disk.
fn check_container(rules: &Rules, folder: &Path, device: u64) -> io::Result<u64> {
    let mut allocated = 0;
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let meta = path.symlink_metadata()?;
        if rules.is_protected_by_name(&path) {
            return Err(refuse("is on the never touch list", &path));
        }
        if meta.dev() != device {
            return Err(refuse("is on another disk", &path));
        }
        allocated += meta.blocks() * 512;
        if meta.is_dir() {
            allocated += check_container(rules, &path, device)?;
        }
    }
    Ok(allocated)
}

/// Puts the private folder of an app back from the Trash.
pub(crate) fn put_container_back(rules: &Rules, from: &Path, to: &Path) -> io::Result<()> {
    guard(rules, from)?;
    guard_container(rules, to)?;
    platform::rename_without_replacing(from, to)
}

/// Renames an item. Fails if there is something at `to`.
pub(crate) fn rename(rules: &Rules, from: &Path, to: &Path) -> io::Result<()> {
    guard(rules, from)?;
    guard(rules, to)?;
    platform::rename_without_replacing(from, to)
}

/// Exchanges two items in one step.
pub(crate) fn swap(rules: &Rules, one: &Path, other: &Path) -> io::Result<()> {
    guard(rules, one)?;
    guard(rules, other)?;
    platform::swap(one, other)
}

/// Makes a symlink. Fails if there is something at `at`.
pub(crate) fn link(rules: &Rules, target: &Path, at: &Path) -> io::Result<()> {
    guard(rules, at)?;
    symlink(target, at)
}

/// Makes a second name for a file. Fails if there is something at `at`.
pub(crate) fn hard_link(rules: &Rules, file: &Path, at: &Path) -> io::Result<()> {
    guard(rules, at)?;
    fs::hard_link(file, at)
}

pub(crate) fn is_link_to(path: &Path, target: &Path) -> bool {
    fs::read_link(path).is_ok_and(|found| found == target)
}

/// Removes a symlink that HamsterDisk made, and nothing else.
pub(crate) fn remove_link(rules: &Rules, path: &Path, target: &Path) -> io::Result<()> {
    guard(rules, path)?;
    if !is_link_to(path, target) {
        return Err(refuse("is not the link that HamsterDisk made", path));
    }
    fs::remove_file(path)
}

/// Removes a folder only if it is empty.
pub(crate) fn remove_empty_folder(rules: &Rules, path: &Path) -> io::Result<()> {
    guard(rules, path)?;
    fs::remove_dir(path)
}

/// Replaces our link at `path` by the item at `new`, without a moment in which
/// `path` is missing. Whatever else is at `path` stays there.
pub(crate) fn replace_link(rules: &Rules, path: &Path, target: &Path, new: &Path) -> io::Result<()> {
    if !is_link_to(path, target) {
        return Err(refuse("is not the link that HamsterDisk made", path));
    }
    swap(rules, path, new)?;
    if is_link_to(new, target) {
        return remove_link(rules, new, target);
    }
    // Somebody put another item there in the last moment.
    swap(rules, path, new)?;
    Err(refuse("was changed by another program", path))
}

/// Replaces a small file, such as a tool's settings, in one step. Follows links,
/// because people keep their settings in linked folders.
pub(crate) fn replace_file(rules: &Rules, path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    guard(rules, &real)?;
    let mut name = real.file_name().unwrap_or_default().to_owned();
    name.push(format!(".hamsterdisk-{}", std::process::id()));
    let new = real.with_file_name(name);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    let done = file.write_all(contents).and_then(|()| file.sync_all()).and_then(|()| match real.exists() {
        true => platform::copy_metadata(&real, &new),
        false => Ok(()),
    });
    // The dates of the old file would be wrong for the new one.
    let done = done.and_then(|()| file.set_modified(std::time::SystemTime::now()));
    if let Err(error) = done.and_then(|()| fs::rename(&new, &real)) {
        // Our own unfinished file.
        let _ = fs::remove_file(&new);
        return Err(error);
    }
    Ok(())
}

/// Writes a file for measuring a drive, and removes it again.
pub(crate) fn with_scratch_file<T>(
    rules: &Rules,
    path: &Path,
    work: impl FnOnce(&fs::File) -> io::Result<T>,
) -> io::Result<T> {
    guard(rules, path)?;
    let file = fs::OpenOptions::new().read(true).write(true).create_new(true).open(path)?;
    let result = work(&file);
    drop(file);
    fs::remove_file(path)?;
    result
}

/// Deletes a folder for good. This is only for the second copy of a moved folder,
/// after the user confirmed that the first one works.
///
/// Its name must carry the number of the move, and it must still be the same
/// folder as back then.
pub(crate) fn delete_confirmed_copy(rules: &Rules, path: &Path, move_id: &str, inode: u64) -> io::Result<()> {
    guard(rules, path)?;
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let meta = path.symlink_metadata()?;
    let is_ours = uuid::Uuid::parse_str(move_id).is_ok() && name.ends_with(move_id);
    if !is_ours || !meta.is_dir() || meta.ino() != inode {
        return Err(refuse("is not the copy that HamsterDisk made", path));
    }
    // Look at everything first, so that nothing is deleted if one item can't be.
    check_before_delete(rules, path, meta.dev())?;
    delete_folder(path, meta.dev())
}

/// Deletes one item of the Trash in the home folder for good, after the user
/// confirmed it. It must still be the item that the user was told about.
///
/// The "never touch" list doesn't count here: it is about places, and whatever is
/// in the Trash was thrown away.
pub(crate) fn delete_from_trash(home: &Path, path: &Path, inode: u64) -> io::Result<()> {
    let trash = home.join(".Trash");
    if path.parent() != Some(&*trash) || path.file_name().is_none() || trash.canonicalize()? != trash {
        return Err(refuse("is not in the Trash", path));
    }
    let meta = path.symlink_metadata()?;
    if meta.ino() != inode {
        return Err(refuse("is a different item now", path));
    }
    if meta.dev() != trash.symlink_metadata()?.dev() {
        return Err(refuse("is on another disk", path));
    }
    if meta.is_dir() {
        return delete_folder(path, meta.dev());
    }
    fs::remove_file(path).or_else(|error| {
        if error.kind() != io::ErrorKind::PermissionDenied {
            return Err(error);
        }
        unlock(path)?;
        fs::remove_file(path)
    })
}

fn check_before_delete(rules: &Rules, folder: &Path, device: u64) -> io::Result<()> {
    if rules.is_protected(folder) {
        return Err(refuse("is on the never touch list", folder));
    }
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.dev() != device {
            return Err(refuse("is on another disk", &entry.path()));
        }
        if meta.is_dir() {
            check_before_delete(rules, &entry.path(), device)?;
        }
    }
    Ok(())
}

/// Never follows a link, and never leaves the disk.
fn delete_folder(folder: &Path, device: u64) -> io::Result<()> {
    unlock(folder)?;
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let meta = path.symlink_metadata()?;
        if meta.dev() != device {
            return Err(refuse("is on another disk", &path));
        }
        if meta.is_dir() {
            delete_folder(&path, device)?;
        } else if let Err(error) = fs::remove_file(&path) {
            if error.kind() != io::ErrorKind::PermissionDenied {
                return Err(error);
            }
            unlock(&path)?;
            fs::remove_file(&path)?;
        }
    }
    fs::remove_dir(folder)
}

/// Read-only and locked items are normal in caches, and can't be deleted as they are.
fn unlock(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        if meta.st_flags() != 0 {
            platform::set_flags(path, 0)?;
        }
        platform::remove_access_list(path);
    }
    if meta.is_dir() && meta.permissions().mode() & 0o700 != 0o700 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0b1e6f0e-6f3a-4a53-9e57-0a52a8f3d3f1";

    fn home() -> (tempfile::TempDir, PathBuf, Rules) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let rules = Rules::new(&home);
        (temp, home, rules)
    }

    #[test]
    fn nothing_on_the_never_touch_list_can_be_changed() {
        let (_temp, home, rules) = home();
        fs::create_dir_all(home.join(".ssh/keys")).unwrap();
        fs::create_dir(home.join("code")).unwrap();
        symlink(home.join(".ssh"), home.join("code/innocent")).unwrap();
        for path in [".ssh", ".ssh/keys", "code/innocent/keys"] {
            let path = home.join(path);
            assert!(rename(&rules, &path, &home.join("x")).is_err());
            assert!(swap(&rules, &home.join("code"), &path).is_err());
            assert!(remove_empty_folder(&rules, &path).is_err());
            assert!(link(&rules, &home, &path.join("new")).is_err());
            assert!(trash(&rules, &SystemTrash, &path).is_err());
        }
        assert!(rename(&rules, &home, &home.with_file_name("x")).is_err());
        assert!(home.join(".ssh/keys").exists());
    }

    /// Fails the test if something gets as far as the Trash.
    struct NoTrash;

    impl Trash for NoTrash {
        fn trash(&self, path: &Path) -> io::Result<PathBuf> {
            panic!("{} went to the Trash", path.display());
        }
    }

    #[test]
    fn only_the_whole_folder_of_an_app_leaves_containers() {
        let (_temp, home, rules) = home();
        let containers = home.join("Library/Containers");
        fs::create_dir_all(containers.join("org.example.Notes/Data")).unwrap();
        fs::create_dir_all(containers.join("org.example.Pics/Data/My.photoslibrary")).unwrap();
        fs::create_dir_all(home.join("Library/Group Containers/group.x")).unwrap();
        fs::create_dir(home.join(".ssh")).unwrap();
        symlink(home.join(".ssh"), containers.join("link")).unwrap();
        symlink(&containers, home.join("way")).unwrap();
        for path in [
            "Library/Containers",
            "Library/Containers/org.example.Notes/Data",
            "Library/Containers/org.example.Pics",
            "Library/Containers/link",
            "Library/Group Containers/group.x",
            "way/org.example.Notes",
            ".ssh",
        ] {
            assert!(trash_container(&rules, &NoTrash, &home.join(path)).is_err(), "{path}");
        }
        // Everything else still refuses it.
        assert!(trash(&rules, &NoTrash, &containers.join("org.example.Notes")).is_err());
        assert!(rename(&rules, &containers.join("org.example.Notes"), &home.join("x")).is_err());
    }

    #[test]
    fn only_our_own_copies_can_be_deleted() {
        let (_temp, home, rules) = home();
        let folder = home.join(format!("app.backup-{ID}"));
        fs::create_dir_all(folder.join("a")).unwrap();
        fs::write(home.join("outside"), "x").unwrap();
        symlink(&home, folder.join("a/link")).unwrap();
        let inode = folder.metadata().unwrap().ino();
        let other = home.join("app");
        fs::create_dir(&other).unwrap();
        let other_inode = other.metadata().unwrap().ino();
        assert!(delete_confirmed_copy(&rules, &other, ID, other_inode).is_err());
        assert!(delete_confirmed_copy(&rules, &other, "", other_inode).is_err());
        assert!(delete_confirmed_copy(&rules, &folder, ID, other_inode).is_err());
        delete_confirmed_copy(&rules, &folder, ID, inode).unwrap();
        assert!(!folder.exists() && other.exists() && home.join("outside").exists());
    }

    #[test]
    fn a_link_is_replaced_only_if_it_is_ours() {
        let (_temp, home, rules) = home();
        let (path, new) = (home.join("app"), home.join("new"));
        fs::create_dir(&new).unwrap();
        symlink("/ours", &path).unwrap();
        assert!(replace_link(&rules, &path, Path::new("/theirs"), &new).is_err());
        assert!(is_link_to(&path, Path::new("/ours")));
        replace_link(&rules, &path, Path::new("/ours"), &new).unwrap();
        assert!(path.symlink_metadata().unwrap().is_dir() && !new.exists());
        assert!(remove_link(&rules, &path, Path::new("/ours")).is_err());
    }
}
