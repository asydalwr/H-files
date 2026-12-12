//! Crash boundary for Windows Portable Devices. The GUI never loads or calls WPD.
//! The same executable starts in a no-window worker mode and talks over private pipes.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt as _;
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::error::{RemoteError, RemoteResult};
use crate::hub::{NoProgress, TransferSink};
use crate::mtp::{Device, Object, Portable, Revision};
use crate::wpd::Wpd;

/// Invoked by H-files before initializing its window, tray, or log file.
pub const HOST_ARG: &str = "--wpd-host";
// Larger than the backend's sixty-second request timeout. A hung process is discarded.
const WAIT: Duration = Duration::from_secs(70);
const CLOSE_WAIT: Duration = Duration::from_secs(2);
const EXIT_WAIT: Duration = Duration::from_secs(1);
const RECOVERY_LIST_WAIT: Duration = Duration::from_secs(20);
const MAX_FRAME: u64 = 64 * 1024 * 1024;
const CHUNK: usize = 256 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Serialize, Deserialize)]
enum Request {
    Devices,
    List(String, String),
    Stat(String, String),
    Revision(String, String),
    Remove(String, String, Revision),
    FinishRemovals(String),
    Mkdir(String, String),
    Read(String, String, u64),
    Write(String, String, u64),
}

#[derive(Debug, Serialize, Deserialize)]
enum Failure {
    NotFound,
    Denied,
    Exists,
    Cancelled,
    ReadOnly,
    PhoneChanged,
    Locked,
    DeviceGone,
    Timeout,
    Server(String),
}

impl From<RemoteError> for Failure {
    fn from(err: RemoteError) -> Self {
        match err {
            RemoteError::NotFound => Self::NotFound,
            RemoteError::Denied => Self::Denied,
            RemoteError::Exists => Self::Exists,
            RemoteError::Cancelled => Self::Cancelled,
            RemoteError::ReadOnly => Self::ReadOnly,
            RemoteError::PhoneChanged => Self::PhoneChanged,
            RemoteError::Locked => Self::Locked,
            RemoteError::DeviceGone => Self::DeviceGone,
            RemoteError::Timeout => Self::Timeout,
            other => Self::Server(other.to_string()),
        }
    }
}

impl From<Failure> for RemoteError {
    fn from(err: Failure) -> Self {
        match err {
            Failure::NotFound => Self::NotFound,
            Failure::Denied => Self::Denied,
            Failure::Exists => Self::Exists,
            Failure::Cancelled => Self::Cancelled,
            Failure::ReadOnly => Self::ReadOnly,
            Failure::PhoneChanged => Self::PhoneChanged,
            Failure::Locked => Self::Locked,
            Failure::DeviceGone => Self::DeviceGone,
            Failure::Timeout => Self::Timeout,
            Failure::Server(text) => Self::Server(text),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    Devices(Vec<Device>),
    List(Vec<Object>),
    Stat(Object),
    Revision(Revision),
    Read(u64),
    Done,
    Data(String),
    Need(usize),
    Error(Failure),
}

fn send(out: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let mut frame = serde_json::to_vec(message)?;
    if frame.len() as u64 >= MAX_FRAME {
        return Err(io::ErrorKind::InvalidData.into());
    }
    frame.push(b'\n');
    out.write_all(&frame)?;
    out.flush()
}

fn receive<T: DeserializeOwned>(input: &mut impl BufRead) -> io::Result<T> {
    let mut frame = Vec::new();
    input.take(MAX_FRAME).read_until(b'\n', &mut frame)?;
    if frame.last() != Some(&b'\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_slice(&frame)?)
}

struct Worker {
    child: Child,
    input: ChildStdin,
    replies: flume::Receiver<Reply>,
    generation: u64,
}

impl Worker {
    fn start(generation: u64) -> RemoteResult<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg(HOST_ARG)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let Some(input) = child.stdin.take() else {
            stop(&mut child);
            return Err(RemoteError::PhoneWorkerStopped);
        };
        let Some(output) = child.stdout.take() else {
            stop(&mut child);
            return Err(RemoteError::PhoneWorkerStopped);
        };
        if let Some(stderr) = child.stderr.take() {
            // Only fixed stage labels, HRESULTs and timings are emitted by the native worker.
            let _ = std::thread::Builder::new()
                .name("wpd-host-trace".into())
                .spawn(move || {
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        if line.starts_with("WPD ") {
                            log::info!("USB worker {generation}: {line}");
                        }
                    }
                });
        }
        let (tx, replies) = flume::bounded(2);
        if let Err(err) = std::thread::Builder::new()
            .name("wpd-host-out".into())
            .spawn(move || {
                let mut output = BufReader::new(output);
                while let Ok(reply) = receive(&mut output) {
                    if tx.send(reply).is_err() {
                        break;
                    }
                }
            })
        {
            stop(&mut child);
            return Err(err.into());
        }
        Ok(Self {
            child,
            input,
            replies,
            generation,
        })
    }

    fn wait_for_exit(&mut self) {
        let start = Instant::now();
        match wait_for_exit(|| self.child.try_wait(), EXIT_WAIT) {
            Ok(Some(status)) => {
                log::info!("USB worker {} exited with {status}", self.generation);
            }
            Ok(None) => {
                log::warn!(
                    "USB worker {} exit timed out after {}ms; forcing shutdown",
                    self.generation,
                    start.elapsed().as_millis()
                );
            }
            Err(err) => {
                log::warn!("USB worker {} exit check failed: {err}", self.generation);
            }
        }
    }

    fn next(&self) -> RemoteResult<Reply> {
        self.next_within(WAIT)
    }

    fn next_within(&self, timeout: Duration) -> RemoteResult<Reply> {
        let reply = self
            .replies
            .recv_timeout(timeout)
            .map_err(|err| match err {
                flume::RecvTimeoutError::Timeout => RemoteError::Timeout,
                flume::RecvTimeoutError::Disconnected => RemoteError::PhoneWorkerStopped,
            })?;
        match reply {
            Reply::Error(err) => Err(err.into()),
            other => Ok(other),
        }
    }
}

fn check_revision(expected: &Revision, generation: u64) -> RemoteResult<()> {
    if expected.worker_generation != generation {
        return Err(RemoteError::PhoneChanged);
    }
    Ok(())
}

fn pipe_failure(err: impl std::fmt::Display) -> RemoteError {
    log::warn!("USB worker delivery failed: {err}");
    RemoteError::PhoneWorkerStopped
}

fn wait_for_exit<T>(
    mut poll: impl FnMut() -> io::Result<Option<T>>,
    timeout: Duration,
) -> io::Result<Option<T>> {
    let start = Instant::now();
    loop {
        let state = poll()?;
        if state.is_some() || start.elapsed() >= timeout {
            return Ok(state);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn stop(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        stop(&mut self.child);
    }
}

/// Single serialized USB connection to a disposable process. A failure never replays a command.
#[derive(Default)]
pub struct PhoneHost {
    worker: Mutex<Option<Worker>>,
    generation: AtomicU64,
    after_removals: AtomicBool,
}

impl PhoneHost {
    /// Does not start the worker until a device request arrives.
    pub fn new() -> Self {
        Self::default()
    }

    fn with_worker<T>(&self, f: impl FnOnce(&mut Worker) -> RemoteResult<T>) -> RemoteResult<T> {
        let mut slot = self.worker.lock();
        if slot.is_none() {
            let generation = self.generation.fetch_add(1, Ordering::Relaxed);
            *slot = Some(Worker::start(generation)?);
        }
        let worker = slot.as_mut().ok_or(RemoteError::PhoneWorkerStopped)?;
        let result = f(worker);
        // Local IO and cancellation can leave a streamed request half way through its protocol.
        // Drop the worker so later reads get fresh state. Never replay a failed request.
        if matches!(
            result,
            Err(RemoteError::PhoneWorkerStopped
                | RemoteError::Timeout
                | RemoteError::DeviceGone
                | RemoteError::Cancelled
                | RemoteError::Local(_))
        ) {
            if let Err(err) = &result {
                log::warn!("USB worker connection discarded: {err}");
            }
            *slot = None;
        }
        result
    }

    fn request(&self, request: Request) -> RemoteResult<Reply> {
        self.with_worker(|w| {
            write_request(w, &request)?;
            w.next()
        })
    }
}

fn write_request(worker: &mut Worker, request: &Request) -> RemoteResult<()> {
    send(&mut worker.input, request).map_err(pipe_failure)
}

fn list_within(
    worker: &mut Worker,
    device: &str,
    path: &str,
    timeout: Duration,
) -> RemoteResult<Vec<Object>> {
    write_request(worker, &Request::List(device.into(), path.into()))?;
    match worker.next_within(timeout)? {
        Reply::List(objects) => Ok(objects),
        _ => Err(RemoteError::PhoneWorkerStopped),
    }
}

const fn retry_listing(result: &RemoteResult<Vec<Object>>, recovering: bool) -> bool {
    matches!(
        result,
        Err(RemoteError::PhoneWorkerStopped | RemoteError::DeviceGone)
    ) || (recovering && matches!(result, Err(RemoteError::Timeout)))
}

fn done(reply: Reply) -> RemoteResult<()> {
    match reply {
        Reply::Done => Ok(()),
        _ => Err(RemoteError::PhoneWorkerStopped),
    }
}

impl Portable for PhoneHost {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        match self.request(Request::Devices)? {
            Reply::Devices(devices) => Ok(devices),
            _ => Err(RemoteError::PhoneWorkerStopped),
        }
    }

    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
        let mut recovering = false;
        let first = self.with_worker(|w| {
            // Serialize this bit with finishing a removal batch, like the worker itself.
            recovering = self.after_removals.swap(false, Ordering::Relaxed);
            let timeout = if recovering { RECOVERY_LIST_WAIT } else { WAIT };
            list_within(w, device, path, timeout)
        });
        // Only an idempotent listing may be retried. Never repeat Remove or an upload.
        if retry_listing(&first, recovering) {
            let timeout = if recovering { RECOVERY_LIST_WAIT } else { WAIT };
            return self.with_worker(|w| list_within(w, device, path, timeout));
        }
        first
    }

    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
        match self.request(Request::Stat(device.into(), path.into()))? {
            Reply::Stat(object) => Ok(object),
            _ => Err(RemoteError::PhoneWorkerStopped),
        }
    }

    fn revision(&self, device: &str, path: &str) -> RemoteResult<Revision> {
        self.with_worker(|w| {
            write_request(w, &Request::Revision(device.into(), path.into()))?;
            let Reply::Revision(mut revision) = w.next()? else {
                return Err(RemoteError::PhoneWorkerStopped);
            };
            revision.worker_generation = w.generation;
            Ok(revision)
        })
    }

    fn remove(&self, device: &str, path: &str, expected: Option<&Revision>) -> RemoteResult<()> {
        self.with_worker(|w| {
            let expected = expected.ok_or(RemoteError::ReadOnly)?;
            check_revision(expected, w.generation)?;
            write_request(
                w,
                &Request::Remove(device.into(), path.into(), expected.clone()),
            )?;
            done(w.next()?)
        })
    }

    fn finish_removals(&self, device: &str) {
        let mut slot = self.worker.lock();
        if let Some(mut worker) = slot.take() {
            // Close normally when possible, but do not make the GUI wait on a wedged Close.
            let close = write_request(&mut worker, &Request::FinishRemovals(device.into()))
                .and_then(|()| done(worker.next_within(CLOSE_WAIT)?));
            if let Err(err) = close {
                log::warn!("USB session did not close cleanly after removals: {err}");
            }
            // Give the helper a chance to release COM normally even if Close returned an error.
            // Drop forces termination only if the process has not already exited.
            worker.wait_for_exit();
            drop(worker);
        }
        self.after_removals.store(true, Ordering::Relaxed);
        drop(slot);
    }

    fn mkdir(&self, device: &str, path: &str) -> RemoteResult<()> {
        done(self.request(Request::Mkdir(device.into(), path.into()))?)
    }

    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        self.with_worker(|w| {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            write_request(w, &Request::Read(device.into(), path.into(), max))?;
            let mut total = 0u64;
            loop {
                if sink.cancelled() {
                    return Err(RemoteError::Cancelled);
                }
                match w.next()? {
                    Reply::Data(text) => {
                        let bytes = decode(&text)?;
                        let len = bytes.len() as u64;
                        if len > max - total {
                            return Err(RemoteError::PhoneWorkerStopped);
                        }
                        out.write_all(&bytes)?;
                        total += len;
                        sink.add_bytes(len);
                    }
                    Reply::Read(n) if n == total => return Ok(n),
                    _ => return Err(RemoteError::PhoneWorkerStopped),
                }
            }
        })
    }

    fn write(
        &self,
        device: &str,
        path: &str,
        reader: &mut dyn Read,
        len: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        self.with_worker(|w| {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            write_request(w, &Request::Write(device.into(), path.into(), len))?;
            let mut left = len;
            loop {
                if sink.cancelled() {
                    return Err(RemoteError::Cancelled);
                }
                match w.next()? {
                    Reply::Need(n) if n > 0 && n <= CHUNK && n as u64 <= left => {
                        let mut input = vec![0; n];
                        reader.read_exact(&mut input)?;
                        if sink.cancelled() {
                            return Err(RemoteError::Cancelled);
                        }
                        send(&mut w.input, &STANDARD.encode(input)).map_err(pipe_failure)?;
                        left -= n as u64;
                        sink.add_bytes(n as u64);
                    }
                    // Require a separate commit authorization after the complete input.
                    Reply::Need(0) if left == 0 => {
                        send(&mut w.input, &String::new()).map_err(pipe_failure)?;
                    }
                    Reply::Done if left == 0 => return Ok(()),
                    _ => return Err(RemoteError::PhoneWorkerStopped),
                }
            }
        })
    }
}

fn decode(value: &str) -> RemoteResult<Vec<u8>> {
    let bytes = STANDARD.decode(value).map_err(pipe_failure)?;
    if bytes.is_empty() || bytes.len() > CHUNK {
        return Err(RemoteError::PhoneWorkerStopped);
    }
    Ok(bytes)
}

struct Download<'a, W>(&'a mut W);

impl<W: Write> Write for Download<'_, W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        for chunk in data.chunks(CHUNK) {
            send(self.0, &Reply::Data(STANDARD.encode(chunk)))?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

struct Upload<'a, R, W> {
    input: &'a mut R,
    output: &'a mut W,
    left: u64,
}

impl<R: BufRead, W: Write> Read for Upload<'_, R, W> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(CHUNK);
        if n == 0 {
            return Ok(0);
        }
        // Wpd reads the advertised number of bytes exactly. For the final chunk,
        // take a separate permit before returning the bytes that let Wpd commit.
        send(self.output, &Reply::Need(n))?;
        let frame: String = receive(self.input)?;
        let bytes = decode(&frame).map_err(io::Error::other)?;
        if bytes.len() != n || n as u64 > self.left {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.left -= n as u64;
        if self.left == 0 {
            permit_commit(self.input, self.output)?;
        }
        buf[..n].copy_from_slice(&bytes);
        Ok(n)
    }
}

fn permit_commit(input: &mut impl BufRead, out: &mut impl Write) -> io::Result<()> {
    send(out, &Reply::Need(0))?;
    if receive::<String>(input)?.is_empty() {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

fn handle(
    request: Request,
    wpd: &Wpd,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> RemoteResult<Reply> {
    match request {
        Request::Devices => wpd.devices().map(Reply::Devices),
        Request::List(device, path) => wpd.list(&device, &path).map(Reply::List),
        Request::Stat(device, path) => wpd.stat(&device, &path).map(Reply::Stat),
        Request::Revision(device, path) => wpd.revision(&device, &path).map(Reply::Revision),
        Request::Remove(device, path, expected) => wpd
            .remove(&device, &path, Some(&expected))
            .map(|()| Reply::Done),
        Request::FinishRemovals(device) => wpd.close_after_removals(device).map(|()| Reply::Done),
        Request::Mkdir(device, path) => wpd.mkdir(&device, &path).map(|()| Reply::Done),
        Request::Read(device, path, max) => wpd
            .read(&device, &path, &mut Download(out), max, &NoProgress)
            .map(Reply::Read),
        Request::Write(device, path, len) => {
            if len == 0 {
                permit_commit(input, out)?;
            }
            let mut upload = Upload {
                input,
                output: out,
                left: len,
            };
            wpd.write(&device, &path, &mut upload, len, &NoProgress)
                .map(|()| Reply::Done)
        }
    }
}

/// Runs the no-window process. Broken pipes terminate it without launching the app.
pub fn serve() -> ExitCode {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    let wpd = Wpd::new();
    while let Ok(request) = receive(&mut input) {
        let closing = matches!(&request, Request::FinishRemovals(_));
        let reply = handle(request, &wpd, &mut input, &mut out)
            .unwrap_or_else(|err| Reply::Error(err.into()));
        if send(&mut out, &reply).is_err() {
            return ExitCode::FAILURE;
        }
        if closing {
            break;
        }
    }
    // No more requests can arrive. Unlock the streams before dropping the WPD worker.
    drop(input);
    drop(out);
    let _ = writeln!(io::stderr(), "WPD shutdown start");
    if wpd.shutdown() {
        let _ = writeln!(io::stderr(), "WPD shutdown done");
        ExitCode::SUCCESS
    } else {
        let _ = writeln!(io::stderr(), "WPD shutdown failed");
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarted_worker_rejects_a_removal_from_the_previous_generation() {
        let revision = Revision {
            session: 0,
            worker_generation: 13,
            id: "object".to_owned(),
            object: Object {
                name: "file.txt".to_owned(),
                is_folder: false,
                size: 0,
                modified: None,
            },
        };
        assert!(check_revision(&revision, 13).is_ok());
        assert!(matches!(
            check_revision(&revision, 14),
            Err(RemoteError::PhoneChanged)
        ));
    }

    #[test]
    fn orderly_exit_is_detected_without_waiting_for_the_deadline() {
        let mut polls = 0;
        let exit = wait_for_exit(
            || {
                polls += 1;
                Ok((polls >= 2).then_some(0))
            },
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(exit, Some(0));
        assert_eq!(polls, 2);
    }

    #[test]
    fn a_stuck_exit_and_poll_error_are_distinct() {
        let exit = wait_for_exit::<()>(|| Ok(None), Duration::ZERO).unwrap();
        assert!(exit.is_none());
        let err = wait_for_exit::<()>(|| Err(io::ErrorKind::BrokenPipe.into()), Duration::ZERO)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn a_post_delete_listing_can_recover_but_does_not_mask_other_errors() {
        assert!(retry_listing(&Err(RemoteError::PhoneWorkerStopped), true));
        assert!(retry_listing(&Err(RemoteError::DeviceGone), true));
        assert!(retry_listing(&Err(RemoteError::Timeout), true));
        assert!(!retry_listing(&Err(RemoteError::Timeout), false));
        assert!(!retry_listing(&Err(RemoteError::Locked), true));
        assert!(!retry_listing(&Ok(Vec::new()), true));
    }

    #[test]
    fn a_batch_without_a_live_worker_does_not_launch_one_to_close_it() {
        let phone = PhoneHost::new();
        phone.finish_removals("test-device");
        assert_eq!(phone.generation.load(Ordering::Relaxed), 0);
        assert!(phone.worker.lock().is_none());
        assert!(phone.after_removals.load(Ordering::Relaxed));
    }

    #[test]
    fn framing_rejects_a_worker_exit_mid_reply() {
        let mut input = &b"\"Done\""[..];
        assert_eq!(
            receive::<Reply>(&mut input).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn a_final_upload_chunk_requires_a_separate_commit_permit() {
        let mut out = Vec::new();
        let mut bad = &b"\"YWJj\"\n"[..];
        let mut data = [0; 3];
        assert!(
            Upload {
                input: &mut bad,
                output: &mut out,
                left: 3
            }
            .read(&mut data)
            .is_err()
        );
        assert_eq!(data, [0; 3]);

        let mut good = &b"\"YWJj\"\n\"\"\n"[..];
        let mut out = Vec::new();
        assert_eq!(
            Upload {
                input: &mut good,
                output: &mut out,
                left: 3
            }
            .read(&mut data)
            .unwrap(),
            3
        );
        assert_eq!(&data, b"abc");
        assert_eq!(&out, b"{\"Need\":3}\n{\"Need\":0}\n");
    }
}
