//! Read a bounded prefix of sibling subtrees concurrently. Only the
//! consumer checks filters, reports errors and emits entries, in DFS order.
use std::{
    collections::VecDeque,
    fs::{self, DirEntry, ReadDir},
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

type Opened = io::Result<Entries>;
type Job = (PathBuf, mpsc::Sender<Opened>);
const WINDOW: usize = 64;
// Frames higher up the DFS stack can hold completed replies while we descend.
// Bound all such jobs together, not just jobs still in the worker queue.
const MAX_PENDING: usize = 2 * WINDOW;
const ACTIVATE: u8 = 16;
const PREFIX: usize = 8;
// Shared by all descendants of ONE job, not multiplied at each level.
const SUBTREE_BUDGET: usize = 12;

enum Prefetch {
    Waiting(mpsc::Receiver<Opened>),
    Ready(Box<Opened>),
}
struct Pending {
    entry: io::Result<DirEntry>,
    opened: Option<Prefetch>,
}

#[derive(Default)]
pub(super) struct Pool {
    tx: Option<mpsc::SyncSender<Job>>,
    workers: Vec<thread::JoinHandle<()>>,
    done: Arc<AtomicBool>,
    pending: usize,
}
impl Pool {
    fn start(&mut self) -> bool {
        if self.tx.is_none() {
            let (tx, rx) = mpsc::sync_channel::<Job>(WINDOW);
            self.tx = Some(tx);
            let rx = Arc::new(Mutex::new(rx));
            let n = thread::available_parallelism()
                .map_or(1, usize::from)
                .min(16);
            if n > 1 {
                for _ in 0..n {
                    let rx = rx.clone();
                    let stop = self.done.clone();
                    let worker = thread::Builder::new()
                        .name("fastfs-find-open".into())
                        .spawn(move || {
                            loop {
                                let job = rx.lock().unwrap().recv();
                                if stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                let Ok((path, reply)) = job else {
                                    break;
                                };
                                let mut budget = SUBTREE_BUDGET;
                                let _ = reply.send(
                                    fs::read_dir(path)
                                        .map(|dir| Entries::read_ahead(dir, &mut budget, &stop)),
                                );
                            }
                        });
                    if let Ok(worker) = worker {
                        self.workers.push(worker)
                    } else {
                        break;
                    }
                }
            }
        }
        !self.workers.is_empty()
    }
    fn submit(&mut self, path: PathBuf) -> Option<mpsc::Receiver<Opened>> {
        debug_assert!(self.pending < MAX_PENDING);
        let (reply, rx) = mpsc::channel();
        self.tx.as_ref()?.try_send((path, reply)).ok()?;
        self.pending += 1;
        Some(rx)
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        self.tx.take();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

pub(super) struct Entries {
    dir: Option<ReadDir>,
    directories: u8,
    buffered: VecDeque<Pending>,
    ahead: bool,
}
impl Entries {
    pub(super) fn plain(dir: ReadDir) -> Self {
        Self {
            dir: Some(dir),
            directories: 0,
            buffered: VecDeque::new(),
            ahead: false,
        }
    }
    fn read_ahead(mut dir: ReadDir, budget: &mut usize, stop: &AtomicBool) -> Self {
        let mut buffered = VecDeque::new();
        for _ in 0..PREFIX {
            let Some(entry) = dir.next() else {
                return Self {
                    dir: None,
                    directories: 0,
                    buffered,
                    ahead: false,
                };
            };
            let mut opened = None;
            if *budget > 0
                && !stop.load(Ordering::Relaxed)
                && let Some(path) = directory_path(&entry)
            {
                *budget -= 1;
                let child = fs::read_dir(path).map(|dir| Self::read_ahead(dir, budget, stop));
                opened = Some(Prefetch::Ready(Box::new(child)));
            }
            buffered.push_back(Pending { entry, opened });
        }
        Self {
            buffered,
            ..Self::plain(dir)
        }
    }
    pub(super) fn next(
        &mut self,
        pool: &mut Pool,
    ) -> Option<(io::Result<DirEntry>, Option<Opened>)> {
        while self.ahead && self.buffered.len() < WINDOW && pool.pending < MAX_PENDING {
            let Some(dir) = self.dir.as_mut() else { break };
            if let Some(entry) = dir.next() {
                let opened = directory_path(&entry)
                    .and_then(|path| pool.submit(path))
                    .map(Prefetch::Waiting);
                self.buffered.push_back(Pending { entry, opened });
            } else {
                self.dir = None;
            }
        }
        let next = match self.buffered.pop_front() {
            Some(p) => p,
            None => Pending {
                entry: self.dir.as_mut()?.next()?,
                opened: None,
            },
        };
        if !self.ahead
            && self.dir.is_some()
            && self.directories < ACTIVATE
            && directory(&next.entry).is_some()
        {
            self.directories += 1;
            if self.directories == ACTIVATE || (self.directories == 2 && !pool.workers.is_empty()) {
                self.ahead = pool.start();
            }
        }
        let opened = match next.opened {
            Some(Prefetch::Waiting(rx)) => {
                pool.pending -= 1;
                rx.recv().ok()
            }
            Some(Prefetch::Ready(entries)) => Some(*entries),
            None => None,
        };
        Some((next.entry, opened))
    }
}
fn directory_path(entry: &io::Result<DirEntry>) -> Option<PathBuf> {
    directory(entry).map(DirEntry::path)
}
fn directory(entry: &io::Result<DirEntry>) -> Option<&DirEntry> {
    let entry = entry.as_ref().ok()?;
    let kind = entry.file_type().ok()?;
    (kind.is_dir() && !kind.is_symlink()).then_some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn ordered(path: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            out.push(entry.path());
            if entry.file_type().unwrap().is_dir() {
                ordered(&entry.path(), out);
            }
        }
    }

    fn prefetched(dir: &mut Entries, pool: &mut Pool, out: &mut Vec<PathBuf>, limit: usize) {
        while out.len() < limit {
            let Some((entry, opened)) = dir.next(pool) else {
                break;
            };
            let entry = entry.unwrap();
            out.push(entry.path());
            if out.len() < limit && entry.file_type().unwrap().is_dir() {
                let mut child = opened
                    .unwrap_or_else(|| fs::read_dir(entry.path()).map(Entries::plain))
                    .unwrap();
                prefetched(&mut child, pool, out, limit);
            }
        }
    }

    #[test]
    fn subtree_budget_and_cancellation_leave_the_rest_for_the_consumer() {
        let root = std::env::temp_dir().join(format!("fastfs-find-depth-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut leaf = root.clone();
        for _ in 0..SUBTREE_BUDGET + 3 {
            leaf.push("a");
            fs::create_dir(&leaf).unwrap();
        }
        let mut expected = Vec::new();
        ordered(&root, &mut expected);
        for stopped in [false, true] {
            let mut budget = SUBTREE_BUDGET;
            let mut entries = Entries::read_ahead(
                fs::read_dir(&root).unwrap(),
                &mut budget,
                &AtomicBool::new(stopped),
            );
            assert_eq!(budget, if stopped { SUBTREE_BUDGET } else { 0 });
            let mut out = Vec::new();
            prefetched(&mut entries, &mut Pool::default(), &mut out, usize::MAX);
            assert_eq!(out, expected);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nested_read_ahead_keeps_dfs_order_and_can_stop_mid_window() {
        let root = std::env::temp_dir().join(format!("fastfs-find-prefix-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        for i in 0..WINDOW + 5 {
            let child = root.join(format!("dir-{i:02}"));
            fs::create_dir(&child).unwrap();
            for j in 0..(i % (2 * PREFIX + 1)) {
                fs::write(child.join(format!("entry-{j}")), b"").unwrap();
            }
            if i % 16 == 0 {
                for j in 0..usize::from(ACTIVATE) + 4 {
                    fs::create_dir(child.join(format!("nested-{j}"))).unwrap();
                }
            }
        }
        let mut expected = Vec::new();
        ordered(&root, &mut expected);
        for limit in [1, expected.len() / 2, expected.len() + 1] {
            let mut out = Vec::new();
            let mut pool = Pool::default();
            prefetched(
                &mut Entries::plain(fs::read_dir(&root).unwrap()),
                &mut pool,
                &mut out,
                limit,
            );
            assert_eq!(out, expected[..limit.min(expected.len())]);
            if limit > expected.len() {
                assert_eq!(pool.pending, 0);
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
}
