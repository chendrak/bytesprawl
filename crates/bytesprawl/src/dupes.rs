//! The duplicate pass that runs after every scan: finding files with identical
//! contents on a background thread, and turning the extra copies into clones
//! when asked. Shared by both apps; the state lives on the report it belongs to.

use sprawl_core::dupes::{self, Group, MIN_SIZE, Outcome, Progress, Stage};
use sprawl_core::{NodeId, Tree, format};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};

#[derive(Default)]
pub enum Dupes {
    /// Not looked for: a sample or saved scan, whose files may have changed.
    #[default]
    Off,
    /// `can_clone`: the file system shares blocks between files, so copies can
    /// become clones; otherwise the user can only remove the ones they don't need.
    Finding {
        progress: Arc<Progress>,
        rx: Receiver<Vec<Group>>,
        can_clone: bool,
    },
    Found {
        groups: Vec<Group>,
        can_clone: bool,
    },
    Replacing {
        progress: Arc<Progress>,
        rx: Receiver<Outcome>,
        copies: usize,
    },
    Done {
        freed: u64,
        replaced: usize,
        failed: Vec<(PathBuf, String)>,
    },
}

/// Something the app may want to tell the user about.
pub enum Event {
    Found {
        copies: usize,
        gain: u64,
    },
    Replaced {
        freed: u64,
        replaced: usize,
        failed: usize,
    },
}

impl Dupes {
    /// Starts looking through a freshly scanned tree.
    pub fn start(tree: &Tree) -> Self {
        if !tree.on_disk {
            return Self::Off;
        }
        let can_clone = dupes::supported(tree.root_path.as_ref());
        let candidates = dupes::candidates(tree, MIN_SIZE);
        let progress = Arc::new(Progress::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let p = progress.clone();
        std::thread::Builder::new()
            .name("duplicates".into())
            .spawn(move || {
                let t = std::time::Instant::now();
                let groups = dupes::find(candidates, MIN_SIZE, &p);
                log::info!(
                    "duplicates: {} groups in {:.1}s",
                    groups.len(),
                    t.elapsed().as_secs_f64()
                );
                let _ = tx.send(groups);
            })
            .expect("spawn duplicate finder");
        Self::Finding {
            progress,
            rx,
            can_clone,
        }
    }

    /// Replaces the copies found (still in the tree) with clones, except in
    /// groups the user unticked (see [`is_off`]).
    pub fn replace(&mut self, tree: &Tree, off: &HashSet<NodeId>) {
        let Self::Found {
            groups,
            can_clone: true,
        } = self
        else {
            return;
        };
        let groups: Vec<Group> = std::mem::take(groups)
            .into_iter()
            .filter(|g| tree.is_attached(g.keep.id) && !is_off(g, off))
            .map(|mut g| {
                g.copies.retain(|c| tree.is_attached(c.id));
                g
            })
            .filter(|g| !g.copies.is_empty())
            .collect();
        let copies = groups.iter().map(|g| g.copies.len()).sum();
        let progress = Arc::new(Progress::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let p = progress.clone();
        std::thread::Builder::new()
            .name("clones".into())
            .spawn(move || {
                let _ = tx.send(dupes::replace(&groups, &p));
            })
            .expect("spawn clone maker");
        *self = Self::Replacing {
            progress,
            rx,
            copies,
        };
    }

    /// Picks up finished work. `shrink` gets each copy now cloned and the
    /// bytes it gave back.
    pub fn poll(&mut self, mut shrink: impl FnMut(NodeId, u64)) -> Option<Event> {
        match self {
            Self::Finding { rx, can_clone, .. } => match rx.try_recv() {
                Ok(groups) => {
                    let copies = groups.iter().map(|g| g.copies.len()).sum();
                    let gain = groups.iter().map(Group::gain).sum();
                    *self = Self::Found {
                        groups,
                        can_clone: *can_clone,
                    };
                    Some(Event::Found { copies, gain })
                }
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    *self = Self::Off;
                    None
                }
            },
            Self::Replacing { rx, copies, .. } => match rx.try_recv() {
                Ok(out) => {
                    for &(id, gain) in &out.replaced {
                        shrink(id, gain);
                    }
                    let (freed, replaced) = (out.freed(), out.replaced.len());
                    let failed = out.failed.len();
                    *self = Self::Done {
                        freed,
                        replaced,
                        failed: out.failed,
                    };
                    Some(Event::Replaced {
                        freed,
                        replaced,
                        failed,
                    })
                }
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    let copies = *copies;
                    let failed = vec![(
                        PathBuf::new(),
                        "the clone maker stopped unexpectedly".to_string(),
                    )];
                    *self = Self::Done {
                        freed: 0,
                        replaced: 0,
                        failed,
                    };
                    Some(Event::Replaced {
                        freed: 0,
                        replaced: 0,
                        failed: copies,
                    })
                }
            },
            _ => None,
        }
    }

    /// Forgets files no longer in the tree (moved to the Trash, rescanned).
    /// A group whose kept file went keeps one of its copies instead.
    pub fn prune(&mut self, tree: &Tree) {
        let Self::Found { groups, .. } = self else {
            return;
        };
        for g in groups.iter_mut() {
            g.copies.retain(|c| tree.is_attached(c.id));
            if !tree.is_attached(g.keep.id) && !g.copies.is_empty() {
                g.keep = g.copies.remove(0);
            }
        }
        groups.retain(|g| tree.is_attached(g.keep.id) && !g.copies.is_empty());
    }

    /// Every copy (not the kept file of each group) in the ticked groups, for the collector.
    pub fn copy_ids(&self, off: &HashSet<NodeId>) -> Vec<NodeId> {
        match self {
            Self::Found { groups, .. } => groups
                .iter()
                .filter(|g| !is_off(g, off))
                .flat_map(|g| g.copies.iter().map(|c| c.id))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn busy(&self) -> bool {
        matches!(self, Self::Finding { .. } | Self::Replacing { .. })
    }

    pub fn replacing(&self) -> bool {
        matches!(self, Self::Replacing { .. })
    }

    /// Stops looking (finding stops at once; replacing after the current files).
    pub fn cancel(&self) {
        if let Self::Finding { progress, .. } | Self::Replacing { progress, .. } = self {
            progress
                .cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// What's happening, for a progress line, and 0–1 done.
    pub fn status(&self) -> Option<(&'static str, f32)> {
        match self {
            Self::Finding { progress, .. } => {
                let what = match progress.stage() {
                    Stage::Sizes => "Looking for duplicate files…",
                    Stage::Heads => "Comparing the starts of same-size files…",
                    _ => "Comparing duplicate candidates byte by byte…",
                };
                // The three stages as one bar: stats are quick, contents slow.
                let f = progress.fraction();
                let overall = match progress.stage() {
                    Stage::Sizes => f * 0.1,
                    Stage::Heads => 0.1 + f * 0.2,
                    _ => 0.3 + f * 0.7,
                };
                Some((what, overall))
            }
            Self::Replacing { progress, .. } => {
                Some(("Turning copies into clones…", progress.fraction()))
            }
            _ => None,
        }
    }
}

impl Drop for Dupes {
    fn drop(&mut self) {
        // A closed report needn't keep reading files.
        if let Self::Finding { .. } = self {
            self.cancel();
        }
    }
}

/// Whether the user unticked a group. `off` holds files of unticked groups; any
/// one counts, so a group stays unticked when its kept file changes.
pub fn is_off(g: &Group, off: &HashSet<NodeId>) -> bool {
    !off.is_empty() && (off.contains(&g.keep.id) || g.copies.iter().any(|c| off.contains(&c.id)))
}

/// Ticks or unticks a group.
pub fn set_off(g: &Group, off: &mut HashSet<NodeId>, value: bool) {
    if value {
        off.insert(g.keep.id);
    } else {
        off.remove(&g.keep.id);
        for c in &g.copies {
            off.remove(&c.id);
        }
    }
}

/// "12 copies" / "1 copy".
pub fn copies(n: usize) -> String {
    format!(
        "{} cop{}",
        format::count(n as u64),
        if n == 1 { "y" } else { "ies" }
    )
}

/// Plain words for what replacing does, for the Cleanup card.
pub const WHY: &str = "These files are exact copies of others. Turning each copy into a clone gives its space back: \
    every file stays where it is with the same contents, dates and permissions, and changing one later leaves the others alone.";

/// The same, for disks that can't share blocks (NTFS, ext4, HFS+, exFAT…).
pub const WHY_NO_CLONES: &str = "These files are exact copies of others. This disk can't share blocks between files \
    (that takes APFS, Btrfs, XFS or ReFS), so the space only comes back by removing copies you don't need. \
    Collecting them keeps one of each; nothing moves until you review it.";
