//! The headless scan the app runs elevated: the real binary, end to end.

use bytesprawl::headless::ScanRequest;

#[test]
fn scan_to_file_writes_a_saved_scan() {
    let dir = std::env::temp_dir().join(format!("bytesprawl-headless-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("folder/sub")).unwrap();
    std::fs::write(dir.join("folder/sub/a.bin"), vec![1u8; 40_000]).unwrap();
    let out = dir.join("out with space.sprawl");
    let req = ScanRequest {
        out: out.display().to_string(),
        root: dir.join("folder").display().to_string(),
        ..Default::default()
    };
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_bytesprawl-rune"))
        .args(req.to_args())
        .status()
        .unwrap();
    assert!(status.success());
    let (tree, meta) = bytesprawl::saved::load(&out).unwrap();
    assert_eq!(tree.node(tree.root()).files, 1);
    assert!(tree.node(tree.root()).size >= 40_000);
    assert_eq!(meta.path, req.root);

    // A symlink already waiting at the temp path is refused, not followed.
    let target = dir.join("victim.txt");
    std::fs::write(&target, b"keep me").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target, format!("{}.part", req.out)).unwrap();
        let status = std::process::Command::new(env!("CARGO_BIN_EXE_bytesprawl-rune"))
            .args(req.to_args())
            .status()
            .unwrap();
        assert!(!status.success());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep me");
    }

    let bad = std::process::Command::new(env!("CARGO_BIN_EXE_bytesprawl-rune"))
        .args(["--scan-to", "x"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("required"));
    std::fs::remove_dir_all(&dir).unwrap();
}
