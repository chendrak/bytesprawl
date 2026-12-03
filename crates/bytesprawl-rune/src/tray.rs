//! The tray icon and the quick-scan window it opens.
//!
//! The tray (Linux and Windows; Rune has no macOS tray yet) shows free space in its tooltip
//! and lists the disks in its menu. A click opens a small window with each disk's free space
//! and a Scan button, so a scan starts without the main window in the way. On macOS the same
//! window opens from the Dock menu and the File menu.
//!
//! The two windows have their own state; the quick-scan window asks the main one to scan
//! through a channel (`state::Remote`) and wakes it.

use crate::state::{App, Remote};
use crate::style;
use sprawl_core::format;
use bytesprawl::platform::{self, DiskInfo};
use rune::{
    AppHandle, AppSpec, Cx, El, Key, KeyEvent, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec, Tx,
    col, el, row, text,
};
use rune_kit::{Button, ButtonVariant};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Logical size of the quick-scan window.
pub const MINI_SIZE: (f32, f32) = (340.0, 300.0);

struct Links {
    to_main: Mutex<Sender<Remote>>,
    main: AppHandle<App>,
    mini: AppHandle<Mini>,
}

static LINKS: OnceLock<Links> = OnceLock::new();
static INBOX: Mutex<Option<Receiver<Remote>>> = Mutex::new(None);

/// Connects the windows. Call once, before `run`.
pub fn link(main: AppHandle<App>, mini: AppHandle<Mini>) {
    let (tx, rx) = channel();
    *INBOX.lock().expect("inbox") = Some(rx);
    let _ = LINKS.set(Links {
        to_main: Mutex::new(tx),
        main,
        mini,
    });
}

/// The main window's end of the channel, taken by its `init`.
pub fn inbox() -> Option<Receiver<Remote>> {
    INBOX.lock().ok()?.take()
}

/// Asks the main window to do something, and brings it up.
fn tell_main(ask: Remote) {
    if let Some(l) = LINKS.get() {
        if let Ok(tx) = l.to_main.lock() {
            let _ = tx.send(ask);
        }
        l.main.open();
        l.main.wake();
    }
}

pub fn show_mini(token: Option<String>) {
    if let Some(l) = LINKS.get() {
        match token {
            Some(t) => l.mini.activate(t),
            None => l.mini.open(),
        }
    }
}

fn hide_mini() {
    if let Some(l) = LINKS.get() {
        l.mini.hide();
    }
}

/// For the main window's menus: opens the quick-scan window.
pub fn quick_scan_item(_s: &mut App, _tx: &mut Tx) {
    show_mini(None);
}

// ---------------------------------------------------------------- the tray

/// "61 GB free on Macintosh HD", one line per disk.
fn summary(disks: &[DiskInfo]) -> String {
    if disks.is_empty() {
        return "Bytesprawl".into();
    }
    disks
        .iter()
        .map(|d| format!("{} free on {}", format::bytes(d.available), d.name))
        .collect::<Vec<_>>()
        .join("\n")
}

fn tray_menu(disks: &[DiskInfo]) -> Vec<TrayItem> {
    let mut menu = vec![
        TrayItem::action("quick", "Quick Scan…"),
        TrayItem::action("open", "Open Bytesprawl"),
        TrayItem::Separator,
    ];
    for d in disks {
        menu.push(TrayItem::action(
            format!("scan:{}", d.mount),
            format!("Scan {} ({} free)", d.name, format::bytes(d.available)),
        ));
    }
    menu.push(TrayItem::action("folder", "Scan a Folder…"));
    menu.push(TrayItem::Separator);
    menu.push(TrayItem::action("quit", "Quit Bytesprawl"));
    menu
}

/// A 32×32 icon: Bytesprawl's blue ring with a lighter wedge, drawn here so no file ships.
fn icon() -> TrayIcon {
    const N: u32 = 32;
    let mut px = vec![0u8; (N * N * 4) as usize];
    let c = (N as f32 - 1.0) / 2.0;
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let r = (dx * dx + dy * dy).sqrt();
            let a = dx.atan2(-dy).rem_euclid(std::f32::consts::TAU);
            let (on, rgb) = if r <= 5.5 {
                (true, [0x5b, 0x9b, 0xff])
            } else if (8.0..=15.0).contains(&r) {
                let wedge = a < 2.2;
                (
                    true,
                    if wedge {
                        [0xff, 0xb3, 0x47]
                    } else {
                        [0x5b, 0x9b, 0xff]
                    },
                )
            } else {
                (false, [0, 0, 0])
            };
            if on {
                let i = ((y * N + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
    }
    TrayIcon::rgba(N, N, px)
}

/// Starts the tray on its own thread, refreshing free space every half minute. Returns false
/// where there's no tray (macOS for now).
pub fn start() -> bool {
    let disks = platform::list_disks();
    let spec = TraySpec::new("io.github.chendrak.bytesprawl", "Bytesprawl", icon())
        .tooltip(summary(&disks))
        .menu(tray_menu(&disks));
    let tray = Tray::new(spec, |e| match e {
        TrayEvent::Activate { token } => show_mini(token),
        TrayEvent::Menu(id) => match id.as_str() {
            "quick" => show_mini(None),
            "open" => tell_main(Remote::Home),
            "folder" => tell_main(Remote::ScanFolder),
            "quit" => {
                if let Some(l) = LINKS.get() {
                    l.main.quit();
                }
            }
            other => {
                if let Some(mount) = other.strip_prefix("scan:") {
                    tell_main(Remote::ScanDisk(mount.to_string()));
                }
            }
        },
        _ => {}
    });
    match tray {
        Ok(tray) => {
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(30));
                    let disks = platform::list_disks();
                    tray.set_tooltip(summary(&disks));
                    tray.set_menu(tray_menu(&disks));
                }
            });
            true
        }
        Err(e) => {
            log::info!("no tray icon: {e}");
            false
        }
    }
}

// ---------------------------------------------------------------- the quick-scan window

pub struct Mini {
    pub disks: Vec<DiskInfo>,
    checked_at: f64,
    rx: Option<Receiver<Vec<DiskInfo>>>,
    clock: f64,
}

fn mini_init() -> Mini {
    Mini {
        disks: platform::list_disks(),
        checked_at: 0.0,
        rx: None,
        clock: 0.0,
    }
}

fn mini_poll(s: &mut Mini, clock: f64, tx: &mut Tx) -> bool {
    s.clock = clock;
    if let Some(rx) = &s.rx {
        return match rx.try_recv() {
            Ok(d) => {
                s.rx = None;
                s.disks = d;
                true
            }
            Err(_) => {
                tx.wake_after(Duration::from_millis(200));
                false
            }
        };
    }
    if s.clock - s.checked_at >= 4.0 {
        s.checked_at = s.clock;
        let (t, rx) = channel();
        std::thread::spawn(move || {
            let _ = t.send(platform::list_disks());
        });
        s.rx = Some(rx);
    }
    tx.wake_after(Duration::from_secs(4));
    false
}

fn mini_key(_s: &mut Mini, e: &KeyEvent, _tx: &mut Tx) -> bool {
    if e.key == Key::Escape {
        hide_mini();
        return true;
    }
    false
}

/// Hides when it loses focus, as a tray popover does.
pub fn mini_focus(_s: &mut Mini, focused: bool, _tx: &mut Tx) {
    if !focused {
        hide_mini();
    }
}

fn mini_view(s: &Mini, _cx: &mut Cx<Mini>) -> El {
    let k = style::kit();
    let mut list = col().key("disks").w_full().gap(12.0);
    for d in &s.disks {
        let frac = d.used() as f32 / d.total.max(1) as f32;
        let mount = d.mount.clone();
        list = list.child(
            row()
                .key(format!("disk-{}", d.mount))
                .w_full()
                .gap(10.0)
                .center_y()
                .child(
                    col()
                        .key("info")
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            row()
                                .key("line")
                                .gap(6.0)
                                .child(
                                    text(d.name.clone())
                                        .key("name")
                                        .font(style::STRONG)
                                        .color(style::text())
                                        .truncate()
                                        .grow(1.0)
                                        .min_w(0.0),
                                )
                                .child(
                                    text(format!("{} free", format::bytes(d.available)))
                                        .key("free")
                                        .font(style::SMALL)
                                        .color(style::muted()),
                                ),
                        )
                        .child(style::bar("bar", frac, 6.0, style::usage(frac))),
                )
                .child(
                    Button::new("Scan")
                        .variant(ButtonVariant::Submit)
                        .on_press(move |_: &mut Mini| {
                            hide_mini();
                            tell_main(Remote::ScanDisk(mount.clone()));
                        })
                        .build(&k),
                ),
        );
    }
    let page = col()
        .key("mini")
        .w_full()
        .h_full()
        .padding(16.0)
        .gap(14.0)
        .fill(style::panel())
        .child(
            text("Bytesprawl")
                .key("title")
                .font(style::LARGE)
                .color(style::text()),
        )
        .child(
            list.scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .grow(1.0)
            .min_h(0.0),
        )
        .child(
            row()
                .key("actions")
                .w_full()
                .gap(8.0)
                .child(
                    Button::new("Scan a Folder…")
                        .variant(ButtonVariant::Outline)
                        .on_press(|_: &mut Mini| {
                            hide_mini();
                            tell_main(Remote::ScanFolder);
                        })
                        .build(&k),
                )
                .child(el().key("gap").grow(1.0))
                .child(
                    Button::new("Open Bytesprawl")
                        .variant(ButtonVariant::Ghost)
                        .on_press(|_: &mut Mini| {
                            hide_mini();
                            tell_main(Remote::Home);
                        })
                        .build(&k),
                ),
        );
    rune_kit::root(page, Vec::new())
}

pub fn mini_spec() -> AppSpec<Mini> {
    AppSpec {
        poll: Some(mini_poll),
        on_key: Some(mini_key),
        ..AppSpec::new("Bytesprawl Quick Scan", MINI_SIZE, mini_init, mini_view)
    }
}
