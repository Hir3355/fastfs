//! Read a bounded prefix of sibling directories concurrently. Only the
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
const ACTIVATE: u8 = 16;
const PREFIX: usize = 8;
struct Pending {
    entry: io::Result<DirEntry>,
    opened: Option<mpsc::Receiver<Opened>>,
}

#[derive(Default)]
pub(super) struct Pool {
    tx: Option<mpsc::SyncSender<Job>>,
    workers: Vec<thread::JoinHandle<()>>,
    done: Arc<AtomicBool>,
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
                                let _ = reply.send(fs::read_dir(path).map(Entries::read_ahead));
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
    fn submit(&self, path: PathBuf) -> Option<mpsc::Receiver<Opened>> {
        let (reply, rx) = mpsc::channel();
        self.tx.as_ref()?.try_send((path, reply)).ok()?;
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
    prefix: std::vec::IntoIter<io::Result<DirEntry>>,
    directories: u8,
    buffered: VecDeque<Pending>,
    ahead: bool,
    eof: bool,
}
impl Entries {
    pub(super) fn plain(dir: ReadDir) -> Self {
        Self::from_parts(Some(dir), Vec::new())
    }
    fn from_parts(dir: Option<ReadDir>, prefix: Vec<io::Result<DirEntry>>) -> Self {
        Self {
            dir,
            prefix: prefix.into_iter(),
            directories: 0,
            buffered: VecDeque::new(),
            ahead: false,
            eof: false,
        }
    }
    fn read_ahead(mut dir: ReadDir) -> Self {
        let mut prefix = Vec::new();
        for _ in 0..PREFIX {
            match dir.next() {
                Some(entry) => prefix.push(entry),
                None => return Self::from_parts(None, prefix),
            }
        }
        Self::from_parts(Some(dir), prefix)
    }
    fn next_entry(&mut self) -> Option<io::Result<DirEntry>> {
        self.prefix.next().or_else(|| self.dir.as_mut()?.next())
    }
    pub(super) fn next(
        &mut self,
        pool: &mut Pool,
    ) -> Option<(io::Result<DirEntry>, Option<Opened>)> {
        if !self.ahead {
            let entry = self.next_entry()?;
            if self.directories < ACTIVATE && is_dir(&entry) {
                self.directories += 1;
                if self.directories == ACTIVATE {
                    self.ahead = pool.start();
                }
            }
            return Some((entry, None));
        }
        while !self.eof && self.buffered.len() < WINDOW {
            if let Some(entry) = self.next_entry() {
                let opened = entry
                    .as_ref()
                    .ok()
                    .filter(|_| is_dir(&entry))
                    .and_then(|e| pool.submit(e.path()));
                self.buffered.push_back(Pending { entry, opened });
            } else {
                self.eof = true;
            }
        }
        let next = self.buffered.pop_front()?;
        Some((next.entry, next.opened.and_then(|r| r.recv().ok())))
    }
}
fn is_dir(entry: &io::Result<DirEntry>) -> bool {
    entry
        .as_ref()
        .ok()
        .and_then(|e| e.file_type().ok())
        .is_some_and(|t| t.is_dir() && !t.is_symlink())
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
        }
        fs::remove_dir_all(root).unwrap();
    }
}
