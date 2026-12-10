//! Overlap directory opens on wide, shallow trees. Only the consumer walks
//! the iterators, checks filters, reports errors and emits entries (DFS order).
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

type Opened = io::Result<ReadDir>;
type Job = (PathBuf, mpsc::Sender<Opened>);
const WINDOW: usize = 32;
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
                .min(8);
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
                                let _ = reply.send(fs::read_dir(path));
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
    dir: ReadDir,
    directories: u8,
    buffered: VecDeque<Pending>,
    ahead: bool,
    eof: bool,
}
impl Entries {
    pub(super) fn plain(dir: ReadDir) -> Self {
        Self {
            dir,
            directories: 0,
            buffered: VecDeque::new(),
            ahead: false,
            eof: false,
        }
    }
    pub(super) fn next(
        &mut self,
        pool: &mut Pool,
    ) -> Option<(io::Result<DirEntry>, Option<Opened>)> {
        if !self.ahead {
            let entry = self.dir.next()?;
            if self.directories < 64 && is_dir(&entry) {
                self.directories += 1;
                if self.directories == 64 {
                    self.ahead = pool.start();
                }
            }
            return Some((entry, None));
        }
        while !self.eof && self.buffered.len() < WINDOW {
            if let Some(entry) = self.dir.next() {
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
