//! The Windows binaries carry the application manifest (build.rs embeds it
//! into every binary of this package, this test included).
#![cfg(windows)]

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut core::ffi::c_void;
    fn FindResourceW(
        module: *mut core::ffi::c_void,
        name: usize,
        kind: usize,
    ) -> *mut core::ffi::c_void;
    fn LoadResource(
        module: *mut core::ffi::c_void,
        res: *mut core::ffi::c_void,
    ) -> *mut core::ffi::c_void;
    fn SizeofResource(module: *mut core::ffi::c_void, res: *mut core::ffi::c_void) -> u32;
    fn LockResource(data: *mut core::ffi::c_void) -> *const u8;
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn RtlAreLongPathsEnabled() -> u8;
}

#[test]
fn binaries_carry_the_manifest() {
    const RT_MANIFEST: usize = 24;
    // SAFETY: this process's own module; resource 1 of type RT_MANIFEST, read in place.
    let xml = unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let res = FindResourceW(module, 1, RT_MANIFEST);
        assert!(!res.is_null(), "no manifest resource");
        let len = SizeofResource(module, res) as usize;
        let data = LockResource(LoadResource(module, res));
        String::from_utf8_lossy(std::slice::from_raw_parts(data, len)).into_owned()
    };
    assert!(xml.contains("<longPathAware"), "{xml}");
    assert!(xml.contains("PerMonitorV2"));
    assert!(xml.contains(r#"level="asInvoker""#));
    // Whether long paths are on also depends on the system setting (LongPathsEnabled).
    // SAFETY: no arguments; reads process state.
    println!(
        "long paths enabled for this process: {}",
        unsafe { RtlAreLongPathsEnabled() } != 0
    );
}
