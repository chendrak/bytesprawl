//! Ejecting refuses everything that isn't a removable drive, before any
//! device is touched. (No removable drive is needed, or used, here.)
#![cfg(windows)]

use bytesprawl::platform::eject;

#[test]
fn refuses_the_system_drive() {
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let err = eject(&format!("{system}\\")).unwrap_err();
    assert!(err.contains("system drive"), "{err}");
}

#[test]
fn refuses_fixed_disks() {
    let system = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".into())
        .to_ascii_uppercase();
    for d in bytesprawl::platform::list_disks()
        .iter()
        .filter(|d| !d.removable && !d.mount.to_ascii_uppercase().starts_with(&system))
    {
        let err = eject(&d.mount).unwrap_err();
        assert!(
            err.contains("fixed disk") || err.contains("same disk as the system drive"),
            "{}: {err}",
            d.mount
        );
    }
}

#[test]
fn refuses_what_isnt_a_drive() {
    assert!(
        eject(r"\\server\share")
            .unwrap_err()
            .contains("isn't a drive")
    );
    assert!(eject(r"C:\Users").unwrap_err().contains("isn't a drive"));
    // A letter nothing is mounted on.
    if let Some(free) = ('D'..='Z')
        .rev()
        .find(|l| !std::path::Path::new(&format!("{l}:\\")).exists())
    {
        let err = eject(&format!("{free}:\\")).unwrap_err();
        assert!(
            err.contains("can't be found") || err.contains("isn't a disk"),
            "{free}: {err}"
        );
    }
}
