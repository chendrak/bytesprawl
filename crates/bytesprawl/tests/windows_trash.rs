//! Moving files to the Recycle Bin on Windows. These use the real Recycle Bin
//! (every item is restored and then deleted from the temp folder), so they're
//! ignored by default: `cargo test -p bytesprawl --test windows_trash -- --ignored`.
#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bytesprawl-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn in_bin(path: &Path) -> Vec<trash::TrashItem> {
    trash::os_limited::list()
        .unwrap()
        .into_iter()
        .filter(|i| i.original_path() == path)
        .collect()
}

#[test]
#[ignore = "uses the real Recycle Bin"]
fn moves_items_to_the_recycle_bin_and_back() {
    let dir = temp_dir("trash-test");
    let file = dir.join("ünïcødé ✓ 日本語, with comma.txt");
    fs::write(&file, b"hello").unwrap();
    let folder = dir.join("folder");
    fs::create_dir_all(folder.join("sub")).unwrap();
    fs::write(folder.join("sub").join("b.bin"), vec![1u8; 5000]).unwrap();
    let readonly = dir.join("readonly.txt");
    fs::write(&readonly, b"x").unwrap();
    let mut perm = fs::metadata(&readonly).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(&readonly, perm).unwrap();

    let items = [&file, &folder, &readonly];
    let paths: Vec<String> = items
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    bytesprawl::platform::move_to_trash(&paths).unwrap();
    for p in items {
        assert!(!p.exists(), "{} still on disk", p.display());
    }
    let binned: Vec<_> = items.iter().flat_map(|p| in_bin(p)).collect();
    assert_eq!(binned.len(), 3, "all three are in the Recycle Bin");
    trash::os_limited::restore_all(binned).unwrap();
    for p in items {
        assert!(p.exists(), "{} restored", p.display());
    }
    assert_eq!(
        fs::read(folder.join("sub").join("b.bin")).unwrap().len(),
        5000
    );
    let mut perm = fs::metadata(&readonly).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    fs::set_permissions(&readonly, perm).unwrap();
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "uses the real Recycle Bin"]
fn a_locked_file_fails_with_a_readable_reason() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = temp_dir("trash-locked");
    let file = dir.join("locked.txt");
    fs::write(&file, b"x").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&file)
        .unwrap();
    let err =
        bytesprawl::platform::move_to_trash(&[file.to_string_lossy().into_owned()]).unwrap_err();
    assert_eq!(
        err,
        "an item is open in another program, or you don't have permission to move it"
    );
    assert!(file.exists());
    drop(held);
    fs::remove_dir_all(&dir).unwrap();
}

/// Windows deletes items it can't recycle (network shares, most removable
/// drives) outright; those are refused before anything is touched. Runs by
/// default: nothing reaches the Recycle Bin.
#[test]
fn refuses_drives_without_a_recycle_bin() {
    let dir = temp_dir("trash-unc");
    let file = dir.join("on-a-share.txt");
    fs::write(&file, b"keep me").unwrap();
    // The same file through the local admin share, a network path.
    let s = file.to_string_lossy();
    let unc = format!(r"\\localhost\{}${}", &s[..1], &s[2..]);
    if !Path::new(&unc).exists() {
        eprintln!("skipped: {unc} isn't reachable here");
        fs::remove_dir_all(&dir).unwrap();
        return;
    }
    let err = bytesprawl::platform::move_to_trash(&[unc]).unwrap_err();
    assert!(err.contains("has no Recycle Bin"), "{err}");
    assert!(file.exists(), "nothing was deleted");
    fs::remove_dir_all(&dir).unwrap();
}
