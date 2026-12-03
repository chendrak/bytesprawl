//! Moving files to the Trash on Linux. These use a private home Trash
//! (`XDG_DATA_HOME` points into the temp folder), so nothing reaches yours.
//! Every move must be a rename: the same inode in the Trash, never a copy.
#![cfg(target_os = "linux")]

use bytesprawl::platform::move_to_trash;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Once;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bytesprawl-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The home Trash for this test process.
fn home_trash() -> PathBuf {
    static INIT: Once = Once::new();
    let data = std::env::temp_dir().join(format!("bytesprawl-xdg-{}", std::process::id()));
    INIT.call_once(|| {
        let _ = fs::remove_dir_all(&data);
        fs::create_dir_all(&data).unwrap();
        // SAFETY: every test sets the same value, once, before reading it.
        unsafe { std::env::set_var("XDG_DATA_HOME", &data) };
    });
    data.join("Trash")
}

fn ino(p: &Path) -> u64 {
    fs::symlink_metadata(p).unwrap().ino()
}

fn paths(items: &[&Path]) -> Vec<String> {
    items
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

fn mkfifo(p: &Path) {
    let status = std::process::Command::new("mkfifo")
        .arg(p)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn moves_items_on_the_home_disk_to_the_home_trash() {
    let trash = home_trash();
    let dir = temp_dir("trash-home");
    let file = dir.join("ünïcødé, with comma.txt");
    fs::write(&file, b"hello").unwrap();
    // A named pipe would make a copy wait forever; a rename doesn't open it.
    let folder = dir.join("project");
    fs::create_dir_all(folder.join("sub")).unwrap();
    fs::write(folder.join("sub/b.bin"), vec![1u8; 5000]).unwrap();
    mkfifo(&folder.join("pipe"));
    let inodes = (ino(&file), ino(&folder));

    move_to_trash(&paths(&[&file, &folder])).unwrap();
    assert!(!file.exists() && !folder.exists());
    let files = trash.join("files");
    assert_eq!(
        ino(&files.join("ünïcødé, with comma.txt")),
        inodes.0,
        "renamed, not copied"
    );
    assert_eq!(ino(&files.join("project")), inodes.1, "renamed, not copied");
    assert!(trash.join("info/project.trashinfo").is_file());
    fs::remove_dir_all(&dir).unwrap();
}

/// /dev/shm is a file system of its own whose root anyone can write to, so
/// items there go to `/dev/shm/.Trash-$uid`, renamed within that disk.
#[test]
fn moves_items_on_another_disk_to_that_disks_trash() {
    let home = home_trash();
    let shm = Path::new("/dev/shm");
    let same_fs = fs::metadata(shm).map(|m| m.dev()).ok()
        == fs::metadata(std::env::temp_dir()).map(|m| m.dev()).ok();
    if !shm.is_dir() || same_fs {
        eprintln!("skipped: no /dev/shm on its own file system");
        return;
    }
    let name = format!("bytesprawl-trash-shm-{}", std::process::id());
    let item = shm.join(&name);
    fs::create_dir(&item).unwrap();
    fs::write(item.join("a.txt"), b"x").unwrap();
    let before = ino(&item);
    // SAFETY: getuid has no preconditions and can't fail.
    let trash = shm.join(format!(".Trash-{}", unsafe { libc::getuid() }));
    let made_trash = !trash.exists();

    move_to_trash(&paths(&[&item])).unwrap();
    let trashed = trash.join("files").join(&name);
    let found = trashed.exists().then(|| ino(&trashed));
    if made_trash {
        let _ = fs::remove_dir_all(&trash);
    } else {
        let _ = fs::remove_dir_all(&trashed);
        let _ = fs::remove_file(trash.join("info").join(format!("{name}.trashinfo")));
    }
    assert!(!item.exists());
    assert_eq!(found, Some(before), "renamed into the disk's own Trash");
    assert!(
        !home.join("files").join(&name).exists(),
        "nothing was copied home"
    );
}

/// Needs a folder this user can write to, on a disk whose root it can't
/// (a second disk mounted by root, say). As root, for example:
///
/// ```text
/// mkdir /mnt/t && mount -t tmpfs tmpfs /mnt/t && mkdir /mnt/t/me && chown nobody /mnt/t/me
/// runuser -u nobody -- env BYTESPRAWL_NO_TRASH_DIR=/mnt/t/me HOME=/tmp \
///     target/release/deps/linux_trash-… --ignored --exact refuses_a_disk_without_a_trash_it_can_use
/// ```
#[test]
#[ignore = "needs a disk whose root this user can't write to"]
fn refuses_a_disk_without_a_trash_it_can_use() {
    let home = home_trash();
    let dir = PathBuf::from(
        std::env::var_os("BYTESPRAWL_NO_TRASH_DIR").expect("set BYTESPRAWL_NO_TRASH_DIR"),
    );
    let folder = dir.join(format!("bytesprawl-no-trash-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    mkfifo(&folder.join("pipe"));
    let file = dir.join(format!("bytesprawl-no-trash-{}.bin", std::process::id()));
    fs::write(&file, vec![0u8; 100_000]).unwrap();

    let err = move_to_trash(&paths(&[&file, &folder])).unwrap_err();
    let kept = (file.exists(), folder.join("pipe").exists());
    let copied = [&file, &folder].map(|p| home.join("files").join(p.file_name().unwrap()).exists());
    let _ = fs::remove_file(&file);
    let _ = fs::remove_dir_all(&folder);
    assert!(err.contains("has no Trash you can use"), "{err}");
    assert_eq!(kept, (true, true), "nothing was moved");
    assert_eq!(copied, [false, false], "nothing was copied home");
}
