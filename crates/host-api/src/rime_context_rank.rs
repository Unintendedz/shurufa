//! librime 首屏的本机 Chime 打分。每个请求有自己的应答通道，超时的分数不能进入之后的视图。

use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "../../../shared/chime/readings.rs"]
mod reading_table;
use reading_table::Readings;

/// 与整句评测一样考察前十二条，实际只打分其中至少两个完整全拼候选。
pub(crate) const DEPTH: usize = 12;
const WARM_WAIT: Duration = Duration::from_millis(32);
const RETRY: Duration = Duration::from_secs(5);

struct Request {
    bytes: Vec<u8>,
    expires: Instant,
    reply: mpsc::Sender<Option<usize>>,
}

enum Job {
    Warm,
    Score(Request),
}

struct Process {
    child: Child,
    socket: UnixStream,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Process {
    fn start(contents: &Path) -> io::Result<Self> {
        let (socket, child_socket) = UnixStream::pair()?;
        socket.set_write_timeout(Some(Duration::from_secs(1)))?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        let child = Command::new(contents.join("Helpers/ShurufaChime"))
            .arg(contents.join("Resources/Chime"))
            .arg("--rank")
            .stdin(Stdio::from(OwnedFd::from(child_socket.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(child_socket)))
            .stderr(Stdio::null())
            .spawn()?;
        let mut process = Self { child, socket };
        let mut ready = [0];
        process.socket.read_exact(&mut ready)?;
        if ready != *b"R" {
            return Err(io::Error::other("Chime ranker did not start"));
        }
        process
            .socket
            .set_read_timeout(Some(Duration::from_secs(1)))?;
        Ok(process)
    }

    fn score(&mut self, bytes: &[u8]) -> io::Result<Option<usize>> {
        let len = u16::try_from(bytes.len()).map_err(io::Error::other)?;
        self.socket.write_all(&len.to_le_bytes())?;
        self.socket.write_all(bytes)?;
        let mut winner = [u8::MAX];
        self.socket.read_exact(&mut winner)?;
        Ok((winner[0] != u8::MAX).then(|| usize::from(winner[0])))
    }
}

pub(crate) struct Ranker {
    requests: SyncSender<Job>,
    ready: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    pub(crate) readings: Readings,
}

impl Ranker {
    /// IMK 的多个客户会话只开一个打分服务。整句生成有自己的慢队列，不会堵在同一个管道里。
    pub(crate) fn shared(contents: &Path) -> Option<Arc<Self>> {
        static SERVICE: Mutex<Option<(PathBuf, Arc<Ranker>)>> = Mutex::new(None);
        let mut service = SERVICE.lock().ok()?;
        if let Some((path, ranker)) = service.as_ref() {
            if path == contents {
                return Some(Arc::clone(ranker));
            }
        }
        let (requests, receiver) = mpsc::sync_channel(1);
        let ready = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let ranker = Arc::new(Self {
            requests,
            ready: Arc::clone(&ready),
            busy: Arc::clone(&busy),
            readings: Readings::load(&contents.join("Resources/Chime/readings.tsv")).ok()?,
        });
        let worker_path = contents.to_owned();
        std::thread::Builder::new()
            .name("chime-rank".into())
            .spawn(move || Self::serve(&worker_path, receiver, &ready, &busy))
            .ok()?;
        *service = Some((contents.to_owned(), Arc::clone(&ranker)));
        Some(ranker)
    }

    fn serve(contents: &Path, requests: Receiver<Job>, ready: &AtomicBool, busy: &AtomicBool) {
        let mut process = Process::start(contents).ok();
        let mut next_attempt = Instant::now() + RETRY;
        ready.store(process.is_some(), Ordering::Release);
        for job in requests {
            if process.is_none() && Instant::now() >= next_attempt {
                process = Process::start(contents).ok();
                next_attempt = Instant::now() + RETRY;
                ready.store(process.is_some(), Ordering::Release);
            }
            let Job::Score(req) = job else {
                continue;
            };
            let winner = match process
                .as_mut()
                .filter(|_| Instant::now() < req.expires)
                .map(|p| p.score(&req.bytes))
            {
                Some(Ok(winner)) => winner,
                Some(Err(_)) => {
                    process = None;
                    ready.store(false, Ordering::Release);
                    next_attempt = Instant::now() + RETRY;
                    None
                }
                None => None,
            };
            busy.store(false, Ordering::Release);
            let _ = req.reply.send(winner);
        }
    }

    pub(crate) fn choose(&self, left: &str, keys: &str, words: &[&str]) -> Option<usize> {
        if !self.ready.load(Ordering::Acquire) {
            let _ = self.requests.try_send(Job::Warm);
            return None;
        }
        // 长度前缀包住原始 UTF-8，换行与制表符可以原样传递。Rime 的原始候选是以 NUL 结尾的 C 字符串。
        let mut bytes = left.replace('\0', " ").into_bytes();
        for field in std::iter::once(keys).chain(words.iter().copied()) {
            bytes.push(0);
            bytes.extend_from_slice(field.as_bytes());
        }
        if bytes.len() > usize::from(u16::MAX) {
            return None;
        }
        if self.busy.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (reply, rx) = mpsc::channel();
        if self
            .requests
            .try_send(Job::Score(Request {
                bytes,
                expires: Instant::now() + WARM_WAIT,
                reply,
            }))
            .is_err()
        {
            self.busy.store(false, Ordering::Release);
            return None;
        }
        rx.recv_timeout(WARM_WAIT)
            .ok()
            .flatten()
            .filter(|&i| i < words.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_winner_cannot_be_used_for_the_next_request() {
        let (requests, receiver) = mpsc::sync_channel::<Job>(1);
        let ranker = Ranker {
            requests,
            ready: Arc::new(AtomicBool::new(true)),
            busy: Arc::new(AtomicBool::new(false)),
            readings: Readings::from_text(""),
        };
        let busy = Arc::clone(&ranker.busy);
        let (release, proceed) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let Job::Score(first) = receiver.recv().unwrap() else {
                    panic!("应收到排名请求")
                };
                proceed.recv().unwrap();
                assert!(first.reply.send(Some(1)).is_err());
                busy.store(false, Ordering::Release);
                done.send(()).unwrap();
                let Job::Score(second) = receiver.recv().unwrap() else {
                    panic!("应收到下一次排名请求")
                };
                second.reply.send(Some(0)).unwrap();
            });
            assert_eq!(ranker.choose("合成前文", "yisi", &["一丝", "意思"]), None);
            assert_eq!(ranker.choose("忙时", "yisi", &["一丝", "意思"]), None);
            release.send(()).unwrap();
            completed.recv().unwrap();
            assert_eq!(
                ranker.choose("另一前文", "yisi", &["一丝", "意思"]),
                Some(0)
            );
        });
    }
}
