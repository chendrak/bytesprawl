//! Times the phases of reading one huge folder: names only vs per-file stats.
//! Unix only (uses `fstatat`).

#[cfg(not(unix))]
fn main() {
    eprintln!("bigdir is a Unix-only measurement tool");
}

#[cfg(unix)]
fn main() {
    use rayon::prelude::*;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::time::Instant;

    let dir = std::env::args().nth(1).expect("folder");
    let t = Instant::now();
    let names: Vec<std::ffi::OsString> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    println!(
        "readdir names only: {} entries in {:.2} s",
        names.len(),
        t.elapsed().as_secs_f64()
    );

    let c = CString::new(dir.as_bytes()).unwrap();
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
    for threads in [1usize, 8, 32, 64] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let t = Instant::now();
        let total: u64 = pool.install(|| {
            names
                .par_iter()
                .map(|n| {
                    let cn = CString::new(n.as_bytes()).unwrap();
                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                    if unsafe { libc::fstatat(fd, cn.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) }
                        == 0
                    {
                        st.st_blocks as u64 * 512
                    } else {
                        0
                    }
                })
                .sum()
        });
        println!(
            "fstatat x{} with {threads:>2} threads: {:.2} s ({} MB)",
            names.len(),
            t.elapsed().as_secs_f64(),
            total / 1_000_000
        );
    }
}
