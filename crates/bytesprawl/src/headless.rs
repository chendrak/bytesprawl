//! `bytesprawl --scan-to FILE --root PATH [...]`: scans without a window and
//! writes the result as a saved scan. The app runs this with administrator
//! rights (macOS: through `osascript`), so the elevated part is only a scan.

use sprawl_core::scan::{Progress, ScanOptions, scan};

/// What to scan and how, as command-line arguments (after the program name).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanRequest {
    pub out: String,
    pub root: String,
    /// Set for a whole-disk scan: bytes the OS reports as used.
    pub used: Option<u64>,
    pub purgeable: Option<u64>,
    pub capacity: Option<u64>,
    pub free: Option<(u64, u64)>,
    pub label: Option<String>,
}

impl ScanRequest {
    pub fn to_args(&self) -> Vec<String> {
        let mut a = vec![
            "--scan-to".into(),
            self.out.clone(),
            "--root".into(),
            self.root.clone(),
        ];
        let mut num = |flag: &str, v: Option<u64>| {
            if let Some(v) = v {
                a.push(flag.into());
                a.push(v.to_string());
            }
        };
        num("--used", self.used);
        num("--purgeable", self.purgeable);
        num("--capacity", self.capacity);
        if let Some((f0, f1)) = self.free {
            a.push("--free".into());
            a.push(format!("{f0},{f1}"));
        }
        if let Some(l) = &self.label {
            a.push("--label".into());
            a.push(l.clone());
        }
        a
    }

    /// Parses arguments as written by [`ScanRequest::to_args`].
    pub fn parse(args: &[String]) -> Result<ScanRequest, String> {
        let mut r = ScanRequest::default();
        let mut it = args.iter();
        while let Some(flag) = it.next() {
            let mut value = || it.next().cloned().ok_or(format!("{flag} needs a value"));
            let number = |v: String| {
                v.parse::<u64>()
                    .map_err(|_| format!("{flag}: not a number: {v}"))
            };
            match flag.as_str() {
                "--scan-to" => r.out = value()?,
                "--root" => r.root = value()?,
                "--used" => r.used = Some(number(value()?)?),
                "--purgeable" => r.purgeable = Some(number(value()?)?),
                "--capacity" => r.capacity = Some(number(value()?)?),
                "--free" => {
                    let v = value()?;
                    let (a, b) = v
                        .split_once(',')
                        .ok_or("--free takes strict,with-purgeable")?;
                    r.free = Some((number(a.into())?, number(b.into())?));
                }
                "--label" => r.label = Some(value()?),
                other => return Err(format!("unknown argument {other}")),
            }
        }
        if r.out.is_empty() || r.root.is_empty() {
            return Err("--scan-to and --root are required".into());
        }
        Ok(r)
    }
}

/// Runs the scan and writes the saved scan to `req.out` (via a temp file).
pub fn scan_to_file(req: &ScanRequest) -> Result<(), String> {
    let mut opts = match req.used {
        Some(used) => ScanOptions::volume(&req.root, used),
        None => ScanOptions::folder(&req.root),
    };
    opts.purgeable = req.purgeable;
    if let Some(l) = &req.label {
        opts = opts.labeled(l);
    }
    let progress = Progress::default();
    let done = std::sync::atomic::AtomicBool::new(false);
    let tree = std::thread::scope(|s| {
        s.spawn(|| report_progress(&req.out, &progress, &done));
        let tree = scan(&opts, &progress);
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        tree
    })
    .map_err(|e| e.to_string())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let bytes = crate::saved::encode(&tree, now, req.capacity, req.free);
    // This may run as root, writing into the user's temp folder: create the
    // file exclusively, so nothing already there (say, a symlink) is followed.
    // The rename then replaces whatever is at `out` without following it.
    let tmp = format!("{}.part", req.out);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("{tmp}: {e}"))?;
    std::io::Write::write_all(&mut f, &bytes).map_err(|e| e.to_string())?;
    drop(f);
    std::fs::rename(&tmp, &req.out).map_err(|e| e.to_string())
}

/// Where the scan's live counts go while it runs: the app that started the
/// elevated scan reads them (see [`read_progress`]).
pub fn progress_path(out: &str) -> String {
    format!("{out}.progress")
}

/// Rewrites "files folders bytes" in `<out>.progress` twice a second until
/// `done`, then removes it. Created exclusively, like the result file.
fn report_progress(out: &str, progress: &Progress, done: &std::sync::atomic::AtomicBool) {
    use std::io::{Seek, Write};
    use std::sync::atomic::Ordering::Relaxed;
    let path = progress_path(out);
    let Ok(mut f) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    else {
        return;
    };
    while !done.load(Relaxed) {
        let line = format!(
            "{} {} {}\n",
            progress.files.load(Relaxed),
            progress.dirs.load(Relaxed),
            progress.bytes.load(Relaxed)
        );
        let _ = f
            .seek(std::io::SeekFrom::Start(0))
            .and_then(|_| f.write_all(line.as_bytes()))
            .and_then(|_| f.set_len(line.len() as u64));
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    drop(f);
    let _ = std::fs::remove_file(&path);
}

/// The latest counts an elevated scan wrote for `out`: (files, folders, bytes).
pub fn read_progress(out: &str) -> Option<(u64, u64, u64)> {
    let text = std::fs::read_to_string(progress_path(out)).ok()?;
    let mut n = text.split_whitespace().map(|v| v.parse::<u64>().ok());
    Some((n.next()??, n.next()??, n.next()??))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_through_arguments() {
        let r = ScanRequest {
            out: "/tmp/x y.sprawl".into(),
            root: "/".into(),
            used: Some(400),
            purgeable: Some(7),
            capacity: Some(500),
            free: Some((90, 100)),
            label: Some("Macintosh HD".into()),
        };
        assert_eq!(ScanRequest::parse(&r.to_args()), Ok(r));
        assert!(ScanRequest::parse(&["--root".into(), "/".into()]).is_err());
        assert!(ScanRequest::parse(&["--scan-to".into()]).is_err());
    }

    #[test]
    fn a_scan_to_file_reports_progress_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!("bytesprawl-headless-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("in")).unwrap();
        std::fs::write(dir.join("in/a.bin"), vec![1u8; 50_000]).unwrap();
        let out = dir.join("scan.sprawl").display().to_string();
        let req = ScanRequest {
            out: out.clone(),
            root: dir.join("in").display().to_string(),
            ..Default::default()
        };
        scan_to_file(&req).unwrap();
        assert!(std::path::Path::new(&out).exists());
        assert!(
            !std::path::Path::new(&progress_path(&out)).exists(),
            "progress file is removed when done"
        );
        std::fs::write(progress_path(&out), "12 3 45678\n").unwrap();
        assert_eq!(read_progress(&out), Some((12, 3, 45678)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
