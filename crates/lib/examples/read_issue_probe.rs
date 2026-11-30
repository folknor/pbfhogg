//! Read-issue throughput probe: how fast can one file be read front to back
//! with one synchronous read at a time against several reads in flight on an
//! io_uring ring, direct and buffered, cold and warm.
//!
//! Usage: read_issue_probe PATH CACHE SPEC...
//!   CACHE: cold (POSIX_FADV_DONTNEED before every spec) or warm (one whole
//!          buffered read first)
//!   SPEC:  MODE:DIRECT:QD:CHUNK_KIB, MODE pread or uring, DIRECT d or b
//!
//! Prints one line per spec: bytes, seconds, GB/s, mean in-flight wait.

#[cfg(all(target_os = "linux", feature = "linux-io-uring"))]
fn main() {
    if let Err(e) = probe::run() {
        eprintln!("read_issue_probe: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(all(target_os = "linux", feature = "linux-io-uring")))]
fn main() {
    eprintln!("read_issue_probe needs linux and the linux-io-uring feature");
    std::process::exit(2);
}

#[cfg(all(target_os = "linux", feature = "linux-io-uring"))]
#[allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::unwrap_in_result,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]
mod probe {
    use std::alloc::{Layout, alloc_zeroed, dealloc};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::time::Instant;

    struct Aligned {
        ptr: *mut u8,
        layout: Layout,
    }
    impl Aligned {
        fn new(len: usize) -> Self {
            let layout = Layout::from_size_align(len, 4096).unwrap();
            // SAFETY: non-zero size, valid alignment.
            let ptr = unsafe { alloc_zeroed(layout) };
            assert!(!ptr.is_null());
            Self { ptr, layout }
        }
    }
    impl Drop for Aligned {
        fn drop(&mut self) {
            // SAFETY: allocated with this layout.
            unsafe { dealloc(self.ptr, self.layout) }
        }
    }

    fn open(path: &str, direct: bool) -> io::Result<File> {
        let mut o = OpenOptions::new();
        o.read(true);
        if direct {
            o.custom_flags(libc::O_DIRECT);
        }
        o.open(path)
    }

    fn evict(path: &str) -> io::Result<()> {
        let f = File::open(path)?;
        // SAFETY: valid fd.
        let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(())
    }

    fn warm(path: &str) -> io::Result<()> {
        let f = open(path, false)?;
        let buf = Aligned::new(1 << 20);
        let mut off = 0i64;
        loop {
            // SAFETY: buffer valid for 1 MiB.
            let n = unsafe { libc::pread(f.as_raw_fd(), buf.ptr.cast(), 1 << 20, off) };
            if n <= 0 {
                break;
            }
            off += n as i64;
        }
        Ok(())
    }

    fn run_pread(f: &File, len: u64, chunk: usize) -> io::Result<u64> {
        let buf = Aligned::new(chunk);
        let mut off: u64 = 0;
        while off < len {
            // SAFETY: buffer valid for `chunk` bytes.
            let n = unsafe { libc::pread(f.as_raw_fd(), buf.ptr.cast(), chunk, off as i64) };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            if n == 0 {
                break;
            }
            off += n as u64;
        }
        Ok(off)
    }

    fn run_uring(f: &File, len: u64, qd: usize, chunk: usize) -> io::Result<u64> {
        use io_uring::{IoUring, opcode, types};
        let mut ring = IoUring::new(qd.next_power_of_two() as u32)?;
        let bufs: Vec<Aligned> = (0..qd).map(|_| Aligned::new(chunk)).collect();
        let fd = types::Fd(f.as_raw_fd());
        let mut next: u64 = 0;
        let mut inflight = 0usize;
        let mut done: u64 = 0;
        let mut free: Vec<usize> = (0..qd).collect();
        loop {
            while let Some(slot) = free.pop() {
                if next >= len {
                    free.push(slot);
                    break;
                }
                let e = opcode::Read::new(fd, bufs[slot].ptr, chunk as u32)
                    .offset(next)
                    .build()
                    .user_data(slot as u64);
                // SAFETY: buffer outlives the ring's use (reaped below).
                unsafe { ring.submission().push(&e).unwrap() };
                next += chunk as u64;
                inflight += 1;
            }
            if inflight == 0 {
                break;
            }
            ring.submit_and_wait(1)?;
            let cqes: Vec<_> = ring.completion().collect();
            for c in cqes {
                inflight -= 1;
                if c.result() < 0 {
                    return Err(io::Error::from_raw_os_error(-c.result()));
                }
                done += c.result() as u64;
                free.push(c.user_data() as usize);
            }
        }
        Ok(done)
    }

    /// `qd` threads each reading every `qd`-th chunk with synchronous preads.
    fn run_threads(path: &str, direct: bool, len: u64, qd: usize, chunk: usize) -> io::Result<u64> {
        let total = std::sync::atomic::AtomicU64::new(0);
        std::thread::scope(|s| {
            for t in 0..qd {
                let total = &total;
                s.spawn(move || {
                    let f = open(path, direct).unwrap();
                    let buf = Aligned::new(chunk);
                    let mut off = (t * chunk) as u64;
                    while off < len {
                        // SAFETY: buffer valid for `chunk` bytes.
                        let n = unsafe {
                            libc::pread(f.as_raw_fd(), buf.ptr.cast(), chunk, off as i64)
                        };
                        assert!(n >= 0);
                        total.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                        off += (qd * chunk) as u64;
                    }
                });
            }
        });
        Ok(total.into_inner())
    }

    pub fn run() -> io::Result<()> {
        let args: Vec<String> = std::env::args().collect();
        let path = &args[1];
        let cache = &args[2];
        let len = std::fs::metadata(path)?.len();
        for spec in &args[3..] {
            let p: Vec<&str> = spec.split(':').collect();
            let direct = p[1] == "d";
            let qd: usize = p[2].parse().unwrap();
            let chunk = p[3].parse::<usize>().unwrap() * 1024;
            if cache == "cold" {
                evict(path)?;
            } else {
                warm(path)?;
            }
            let f = open(path, direct)?;
            let t = Instant::now();
            let n = match p[0] {
                "pread" => run_pread(&f, len, chunk)?,
                "threads" => run_threads(path, direct, len, qd, chunk)?,
                _ => run_uring(&f, len, qd, chunk)?,
            };
            let s = t.elapsed().as_secs_f64();
            println!(
                "{cache} {spec}: {n} bytes {s:.3} s {:.2} GB/s",
                n as f64 / s / 1e9
            );
        }
        Ok(())
    }
}
