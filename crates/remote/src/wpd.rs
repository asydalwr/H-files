//! [`Portable`] over Windows Portable Devices (#292): the WPD API, Windows' own interface to
//! phones and cameras over MTP. See `mtp.rs` for what this version does and doesn't do.
//!
//! WPD is COM. Everything runs on one thread of its own in the multithreaded apartment: MTP
//! does one thing at a time anyway, and the opened devices and the object ids learnt so far live
//! there. Callers hand it jobs and wait with a timeout ([`STEP_TIMEOUT`]); a file comes back in
//! chunks, each with its own timeout ([`CHUNK_TIMEOUT`]), so a big video isn't cut short and a
//! stuck device doesn't hang the caller.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use hay_core::wide;
use windows::Win32::Devices::PortableDevices::{
    E_WPD_DEVICE_NOT_OPEN, IPortableDevice, IPortableDeviceContent, IPortableDeviceKeyCollection,
    IPortableDeviceManager, IPortableDevicePropVariantCollection, IPortableDeviceProperties,
    IPortableDeviceValues, PORTABLE_DEVICE_DELETE_NO_RECURSION, PortableDeviceFTM,
    PortableDeviceKeyCollection, PortableDeviceManager, PortableDevicePropVariantCollection,
    PortableDeviceValues, WPD_CLIENT_NAME, WPD_CONTENT_TYPE_FOLDER,
    WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT, WPD_CONTENT_TYPE_GENERIC_FILE, WPD_DEVICE_OBJECT_ID,
    WPD_FUNCTIONAL_CATEGORY_STORAGE, WPD_FUNCTIONAL_OBJECT_CATEGORY, WPD_OBJECT_CAN_DELETE,
    WPD_OBJECT_CONTENT_TYPE, WPD_OBJECT_DATE_MODIFIED, WPD_OBJECT_FORMAT,
    WPD_OBJECT_FORMAT_PROPERTIES_ONLY, WPD_OBJECT_FORMAT_UNSPECIFIED, WPD_OBJECT_ID,
    WPD_OBJECT_NAME, WPD_OBJECT_ORIGINAL_FILE_NAME, WPD_OBJECT_PARENT_ID, WPD_OBJECT_SIZE,
    WPD_RESOURCE_DEFAULT, WPD_STORAGE_ACCESS_CAPABILITY,
};
use windows::Win32::Foundation::{E_ACCESSDENIED, FILETIME, PROPERTYKEY, S_OK, SYSTEMTIME};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IStream, STGC_DEFAULT, STGM_READ,
};
use windows::Win32::System::Variant::VT_DATE;
use windows::core::{GUID, HRESULT, Interface as _, PCWSTR, PWSTR};

use crate::error::{RemoteError, RemoteResult};
use crate::hub::TransferSink;
use crate::mtp::{
    Device, DeviceInfo, Object, Portable, Revision, device_key, is_portable, segments, write_target,
};

/// One request to a device (listing a big folder over MTP can take a while).
const STEP_TIMEOUT: Duration = Duration::from_secs(60);
/// One chunk of a file.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(30);
/// Children asked for at a time while listing.
const BATCH: usize = 64;

/// Devices that went away: unplugged, or the phone left "File transfer".
const GONE: [HRESULT; 4] = [
    E_WPD_DEVICE_NOT_OPEN,
    // ERROR_DEVICE_NOT_CONNECTED, ERROR_GEN_FAILURE, ERROR_NOT_FOUND
    HRESULT(0x8007_048F_u32.cast_signed()),
    HRESULT(0x8007_001F_u32.cast_signed()),
    HRESULT(0x8007_0490_u32.cast_signed()),
];

type Job = Box<dyn FnOnce(&mut State) + Send>;

enum Upload {
    Chunk(Vec<u8>),
    Commit,
}

fn upload_ack(rx: &flume::Receiver<RemoteResult<()>>, timeout: Duration) -> RemoteResult<()> {
    rx.recv_timeout(timeout).map_err(|err| match err {
        flume::RecvTimeoutError::Disconnected => RemoteError::DeviceGone,
        flume::RecvTimeoutError::Timeout => RemoteError::Timeout,
    })?
}

fn send_upload(
    tx: &flume::Sender<Upload>,
    ack: &flume::Receiver<RemoteResult<()>>,
    request: Upload,
) -> RemoteResult<()> {
    match tx.send_timeout(request, CHUNK_TIMEOUT) {
        Ok(()) => upload_ack(ack, CHUNK_TIMEOUT),
        Err(flume::SendTimeoutError::Timeout(_)) => Err(RemoteError::Timeout),
        Err(flume::SendTimeoutError::Disconnected(_)) => {
            upload_ack(ack, CHUNK_TIMEOUT)?;
            Err(RemoteError::DeviceGone)
        }
    }
}

/// The WPD backend; cheap to share, the work happens on its thread.
pub struct Wpd {
    jobs: flume::Sender<Job>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Wpd {
    /// Starts the WPD thread. Touches no device until asked.
    pub fn new() -> Self {
        let (jobs, rx) = flume::unbounded::<Job>();
        let spawned = std::thread::Builder::new()
            .name("wpd".into())
            .spawn(move || {
                // SAFETY: first COM call on this thread, which stays in the MTA for its life.
                let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if let Err(err) = joined.ok() {
                    log::warn!("portable devices: cannot join the MTA: {err}");
                    return;
                }
                let mut state = State::default();
                for job in rx {
                    job(&mut state);
                }
                drop(state);
                // SAFETY: balances successful initialization on this same COM thread.
                unsafe { CoUninitialize() };
            });
        let thread = match spawned {
            Ok(thread) => Some(thread),
            Err(err) => {
                log::warn!("portable devices: cannot start the thread: {err}");
                None
            }
        };
        Self { jobs, thread }
    }

    /// Release the COM state before the helper exits; the parent enforces an exit deadline.
    pub(crate) fn shutdown(self) -> bool {
        drop(self.jobs);
        self.thread.is_some_and(|thread| thread.join().is_ok())
    }

    /// Close the selected session before acknowledging; a queued close is not a completed one.
    /// The parent bounds this call and can terminate the process if a driver blocks in Close.
    pub(crate) fn close_after_removals(&self, device: String) -> RemoteResult<()> {
        self.run(move |state| match state.open.remove(&device) {
            Some(mut open) => open.close(),
            None => Ok(()),
        })
    }

    /// Runs `job` on the WPD thread and waits for it, [`STEP_TIMEOUT`] at most.
    fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut State) -> RemoteResult<T> + Send + 'static,
    ) -> RemoteResult<T> {
        let (tx, rx) = flume::bounded(1);
        let sent = self.jobs.send(Box::new(move |state| {
            // If the caller timed out while queued, do not run a stale request.
            if !tx.is_disconnected() {
                let _ = tx.send(job(state));
            }
        }));
        if sent.is_err() {
            // The WPD thread couldn't start.
            return Err(RemoteError::DeviceGone);
        }
        rx.recv_timeout(STEP_TIMEOUT).map_err(|err| match err {
            flume::RecvTimeoutError::Disconnected => RemoteError::DeviceGone,
            flume::RecvTimeoutError::Timeout => RemoteError::Timeout,
        })?
    }
}

impl Default for Wpd {
    fn default() -> Self {
        Self::new()
    }
}

impl Portable for Wpd {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        self.run(State::devices)
    }

    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| {
            let read = |open: &mut Open| {
                let parent = open.resolve(&path)?;
                let at_root = segments(&path).is_empty();
                let children = open.children(&parent, &path)?;
                Ok(children
                    .into_iter()
                    // The device root also lists functional objects that hold no files.
                    .filter(|o| !at_root || o.storage)
                    .map(|o| o.object)
                    .collect())
            };
            let result = state.on(&device, read);
            // Retry a read once on a dropped session. Never retry a deletion this way.
            if matches!(result, Err(RemoteError::DeviceGone)) {
                state.on(&device, read)
            } else {
                result
            }
        })
    }

    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| {
            state.on(&device, |open| {
                let names = segments(&path);
                let Some((name, parent)) = names.split_last() else {
                    return Ok(Object {
                        name: String::new(),
                        is_folder: true,
                        size: 0,
                        modified: None,
                    });
                };
                let parent_path = format!("/{}", parent.join("/"));
                let parent_id = open.resolve(&parent_path)?;
                open.children(&parent_id, &parent_path)?
                    .into_iter()
                    .find(|o| o.object.name == *name)
                    .map(|o| o.object)
                    .ok_or(RemoteError::NotFound)
            })
        })
    }

    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        // The WPD thread reads and hands chunks over; dropping the receiver (cancel, timeout)
        // stops it at its next chunk.
        let (tx, rx) = flume::bounded::<RemoteResult<Vec<u8>>>(4);
        let (device, path) = (device.to_owned(), path.to_owned());
        let sent = self.jobs.send(Box::new(move |state| {
            let streamed = state.on(&device, |open| {
                let id = open.resolve(&path)?;
                open.stream(&id, max, &mut |chunk| tx.send(Ok(chunk)).is_ok())
            });
            if let Err(err) = streamed {
                let _ = tx.send(Err(err));
            }
        }));
        if sent.is_err() {
            return Err(RemoteError::DeviceGone);
        }
        let mut copied = 0u64;
        loop {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            match rx.recv_timeout(CHUNK_TIMEOUT) {
                Ok(Ok(chunk)) => {
                    out.write_all(&chunk)?;
                    copied += chunk.len() as u64;
                    sink.add_bytes(chunk.len() as u64);
                }
                Ok(Err(err)) => return Err(err),
                Err(flume::RecvTimeoutError::Disconnected) => return Ok(copied),
                Err(flume::RecvTimeoutError::Timeout) => return Err(RemoteError::Timeout),
            }
        }
    }

    fn revision(&self, device: &str, path: &str) -> RemoteResult<Revision> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| {
            state.on(&device, |open| {
                let item = open.existing(&path)?;
                Ok(open.revision_of(item))
            })
        })
    }

    fn remove(&self, device: &str, path: &str, expected: Option<&Revision>) -> RemoteResult<()> {
        let (device, path, expected) = (device.to_owned(), path.to_owned(), expected.cloned());
        let deadline = Instant::now() + STEP_TIMEOUT;
        self.run(move |state| {
            state.on(&device, |open| {
                open.remove(&path, expected.as_ref(), deadline)
            })
        })
    }

    fn mkdir(&self, device: &str, path: &str) -> RemoteResult<()> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| state.on(&device, |open| open.mkdir(&path)))
    }

    fn write(
        &self,
        device: &str,
        path: &str,
        reader: &mut dyn Read,
        len: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let (tx, commands) = flume::bounded(0);
        let (events, ack) = flume::bounded(1);
        let (device, path) = (device.to_owned(), path.to_owned());
        self.jobs
            .send(Box::new(move |state| {
                let result = state.on(&device, |open| open.upload(&path, len, &commands, &events));
                let _ = events.send(result);
            }))
            .map_err(|_closed| RemoteError::DeviceGone)?;
        upload_ack(&ack, STEP_TIMEOUT)?;
        let mut left = len;
        while left > 0 {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            let size = usize::try_from(left.min(256 * 1024)).unwrap_or_default();
            let mut chunk = vec![0; size];
            reader.read_exact(&mut chunk)?;
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            send_upload(&tx, &ack, Upload::Chunk(chunk))?;
            left -= size as u64;
            sink.add_bytes(size as u64);
        }
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        // No commit command is sent on cancellation, short input, or a failed write.
        send_upload(&tx, &ack, Upload::Commit)
    }
}

/// What lives on the WPD thread.
#[derive(Default)]
struct State {
    manager: Option<IPortableDeviceManager>,
    /// Device key -> PnP id, from the last device list.
    ids: HashMap<String, String>,
    /// Opened devices by key.
    open: HashMap<String, Open>,
}

impl State {
    fn manager(&mut self) -> RemoteResult<IPortableDeviceManager> {
        if let Some(manager) = &self.manager {
            return Ok(manager.clone());
        }
        // SAFETY: plain COM activation on this MTA thread.
        let manager: IPortableDeviceManager =
            unsafe { CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        self.manager = Some(manager.clone());
        Ok(manager)
    }

    fn devices(&mut self) -> RemoteResult<Vec<Device>> {
        let manager = self.manager()?;
        let mut ids = Vec::new();
        // The two-call pattern: count, then that many ids, each freed after copying.
        // SAFETY: a COM call on the WPD thread.
        unsafe { manager.RefreshDeviceList() }.map_err(wpd_error)?;
        let mut count = 0u32;
        // SAFETY: a null buffer only asks for the count, written to a valid out pointer.
        unsafe { manager.GetDevices(std::ptr::null_mut(), &raw mut count) }.map_err(wpd_error)?;
        let mut raw = vec![PWSTR::null(); count as usize];
        // SAFETY: `raw` has room for `count` ids; the out pointer is valid.
        unsafe { manager.GetDevices(raw.as_mut_ptr(), &raw mut count) }.map_err(wpd_error)?;
        for id in raw.into_iter().take(count as usize) {
            if id.is_null() {
                continue;
            }
            // SAFETY: each non-null id is a NUL-terminated string the call allocated.
            if let Ok(text) = unsafe { id.to_string() } {
                ids.push(text);
            }
            // SAFETY: the id was allocated with CoTaskMemAlloc for this caller and is not used
            // after this.
            unsafe { CoTaskMemFree(Some(id.0.cast_const().cast())) };
        }
        let mut out = Vec::new();
        self.ids.clear();
        for id in ids {
            // Disk volumes WPD also lists are drives, shown under This PC already (#437).
            if !is_portable(&DeviceInfo { pnp_id: id.clone() }) {
                continue;
            }
            let name = friendly_name(&manager, &id).unwrap_or_else(|| id.clone());
            let key = device_key(&name, &id);
            self.ids.insert(key.clone(), id);
            out.push(Device { key, name });
        }
        // Devices gone since are closed.
        self.open.retain(|key, _| out.iter().any(|d| d.key == *key));
        Ok(out)
    }

    /// Runs `f` on the opened device `key`, opening it first; a device that went away is
    /// forgotten so the next request opens it afresh.
    fn on<T>(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut Open) -> RemoteResult<T>,
    ) -> RemoteResult<T> {
        if !self.open.contains_key(key) {
            if !self.ids.contains_key(key) {
                self.devices()?;
            }
            let id = self.ids.get(key).ok_or(RemoteError::DeviceGone)?.clone();
            let opened = Open::new(&id)?;
            self.open.insert(key.to_owned(), opened);
        }
        let open = self.open.get_mut(key).ok_or(RemoteError::DeviceGone)?;
        let result = f(open);
        if matches!(result, Err(RemoteError::DeviceGone | RemoteError::Timeout)) {
            self.open.remove(key);
        }
        result
    }
}

fn friendly_name(manager: &IPortableDeviceManager, id: &str) -> Option<String> {
    let id = wide(id);
    let mut len = 0u32;
    // The two-call pattern: the length, then a buffer of the size asked for.
    // SAFETY: id is NUL-terminated and outlives the call; a null buffer only asks for the length.
    unsafe { manager.GetDeviceFriendlyName(PCWSTR(id.as_ptr()), PWSTR::null(), &raw mut len) }
        .ok()?;
    let mut buf = vec![0u16; len as usize + 1];
    // SAFETY: id is NUL-terminated and outlives the call; buf has room for `len` characters.
    unsafe {
        manager.GetDeviceFriendlyName(PCWSTR(id.as_ptr()), PWSTR(buf.as_mut_ptr()), &raw mut len)
    }
    .ok()?;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let name = String::from_utf16_lossy(&buf[..end]);
    (!name.trim().is_empty()).then(|| name.trim().to_owned())
}

/// A child object as listed.
struct Child {
    id: String,
    parent: Option<String>,
    object: Object,
    /// A storage (what the device root holds).
    storage: bool,
    read_only: bool,
    can_delete: bool,
}

/// An opened device.
struct Open {
    session: u64,
    device: IPortableDevice,
    close_attempted: bool,
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
    keys: IPortableDeviceKeyCollection,
    /// Object ids by path, learnt while listing.
    ids: HashMap<String, String>,
    /// Last enumerated names per parent. A name with multiple objects maps to None.
    listed: HashMap<String, HashMap<String, Option<String>>>,
}

impl Open {
    fn new(pnp_id: &str) -> RemoteResult<Self> {
        static NEXT_SESSION: AtomicU64 = AtomicU64::new(0);
        let id = wide(pnp_id);
        // SAFETY: plain COM activation on the WPD thread.
        let device: IPortableDevice =
            unsafe { CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        // SAFETY: plain COM activation on the WPD thread.
        let client: IPortableDeviceValues =
            unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        // SAFETY: a COM call on the WPD thread; the key and the string are static.
        unsafe { client.SetStringValue(&WPD_CLIENT_NAME, windows::core::w!("H-files")) }
            .map_err(wpd_error)?;
        // SAFETY: a COM call on the WPD thread; id is NUL-terminated and outlives it.
        trace_wpd("open", || unsafe {
            device.Open(PCWSTR(id.as_ptr()), &client)
        })
        .map_err(wpd_error)?;
        // SAFETY: a COM call on the WPD thread.
        let content = unsafe { device.Content() }.map_err(wpd_error)?;
        // SAFETY: a COM call on the WPD thread.
        let properties = unsafe { content.Properties() }.map_err(wpd_error)?;
        // SAFETY: plain COM activation on the WPD thread.
        let keys: IPortableDeviceKeyCollection =
            unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        for key in [
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_NAME,
            WPD_OBJECT_CAN_DELETE,
            WPD_OBJECT_CONTENT_TYPE,
            WPD_OBJECT_SIZE,
            WPD_OBJECT_DATE_MODIFIED,
            WPD_OBJECT_PARENT_ID,
            WPD_FUNCTIONAL_OBJECT_CATEGORY,
            WPD_STORAGE_ACCESS_CAPABILITY,
        ] {
            // SAFETY: a COM call on the WPD thread; key outlives it.
            unsafe { keys.Add(&raw const key) }.map_err(wpd_error)?;
        }
        // SAFETY: a static NUL-terminated string.
        let root = unsafe { WPD_DEVICE_OBJECT_ID.to_string() }.unwrap_or_default();
        log::info!("portable device opened");
        Ok(Self {
            session: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            device,
            close_attempted: false,
            content,
            properties,
            keys,
            ids: HashMap::from([("/".to_owned(), root)]),
            listed: HashMap::new(),
        })
    }

    /// The object id at `path`, listing the folders above it that weren't listed yet.
    fn resolve(&mut self, path: &str) -> RemoteResult<String> {
        let names = segments(path);
        let mut at = "/".to_owned();
        let mut id = self.ids.get(&at).cloned().ok_or(RemoteError::NotFound)?;
        for name in names {
            let next = if at == "/" {
                format!("/{name}")
            } else {
                format!("{at}/{name}")
            };
            if !self.ids.contains_key(&next) {
                self.children(&id, &at)?;
            }
            id = self.ids.get(&next).cloned().ok_or(RemoteError::NotFound)?;
            at = next;
        }
        Ok(id)
    }

    /// The children of the object `parent` (at `path`), remembering their ids.
    fn children(&mut self, parent: &str, path: &str) -> RemoteResult<Vec<Child>> {
        let parent_w = wide(parent);
        let mut ids = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let deadline = Instant::now() + STEP_TIMEOUT;
        // SAFETY: a COM call on the WPD thread; parent_w is NUL-terminated and outlives it.
        let objects = trace_wpd("enumerator", || unsafe {
            self.content.EnumObjects(0, PCWSTR(parent_w.as_ptr()), None)
        })
        .map_err(wpd_error)?;
        loop {
            let mut batch = [PWSTR::null(); BATCH];
            let mut fetched = 0u32;
            let mut next = || {
                // SAFETY: a COM call on the WPD thread; batch has room for BATCH ids.
                unsafe { objects.Next(&mut batch, &raw mut fetched) }
            };
            let hr = if seen.is_empty() {
                trace_hresult("first batch", next)
            } else {
                next()
            };
            let before = ids.len();
            for id in batch.iter().take(fetched as usize) {
                if id.is_null() {
                    continue;
                }
                // SAFETY: each non-null id is a NUL-terminated string the call allocated.
                let text = unsafe { id.to_string() };
                // SAFETY: the id was allocated with CoTaskMemAlloc for this caller and is not
                // used after this.
                unsafe { CoTaskMemFree(Some(id.0.cast_const().cast())) };
                if let Ok(text) = text
                    && !text.is_empty()
                    && seen.insert(text.clone())
                {
                    ids.push(text);
                }
            }
            hr.ok().map_err(wpd_error)?;
            if ids.len() - before != fetched as usize {
                // Do not walk a corrupt or looping folder list for a destructive operation.
                return Err(RemoteError::DeviceGone);
            }
            if hr != S_OK || (fetched as usize) < BATCH {
                break;
            }
            if Instant::now() >= deadline {
                return Err(RemoteError::Timeout);
            }
        }
        let mut out = Vec::with_capacity(ids.len());
        let mut names = HashMap::new();
        for id in ids {
            if Instant::now() >= deadline {
                return Err(RemoteError::Timeout);
            }
            let Some(child) = self.child(&id)? else {
                continue;
            };
            let full = if path == "/" {
                format!("/{}", child.object.name)
            } else {
                format!("{path}/{}", child.object.name)
            };
            // Two objects of one name (MTP allows it): the first one is the one shown.
            self.ids.entry(full).or_insert_with(|| child.id.clone());
            names
                .entry(child.object.name.clone())
                .and_modify(|id| *id = None)
                .or_insert_with(|| Some(child.id.clone()));
            out.push(child);
        }
        self.listed.insert(parent.to_owned(), names);
        Ok(out)
    }

    /// One object's properties; `None` for what isn't a file, folder or storage.
    fn child(&self, id: &str) -> RemoteResult<Option<Child>> {
        let id_w = wide(id);
        // SAFETY: a COM call on the WPD thread; id_w is NUL-terminated and outlives it.
        let values = unsafe { self.properties.GetValues(PCWSTR(id_w.as_ptr()), &self.keys) }
            .map_err(wpd_error)?;
        let text = |key: &PROPERTYKEY| -> Option<String> {
            // SAFETY: a COM call on the WPD thread.
            let raw = unsafe { values.GetStringValue(key) }.ok()?;
            if raw.is_null() {
                return None;
            }
            // SAFETY: a NUL-terminated string the call allocated.
            let text = unsafe { raw.to_string() }.ok();
            // SAFETY: the string was allocated with CoTaskMemAlloc for this caller and is not
            // used after this.
            unsafe { CoTaskMemFree(Some(raw.0.cast_const().cast())) };
            text.filter(|t| !t.is_empty())
        };
        // SAFETY: a COM call on the WPD thread.
        let kind: GUID =
            unsafe { values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE) }.unwrap_or_default();
        let functional = kind == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT;
        let storage = functional && {
            // SAFETY: a COM call on the WPD thread.
            let category = unsafe { values.GetGuidValue(&WPD_FUNCTIONAL_OBJECT_CATEGORY) };
            category.is_ok_and(|c| c == WPD_FUNCTIONAL_CATEGORY_STORAGE)
        };
        if functional && !storage {
            return Ok(None);
        }
        let Some(name) = text(&WPD_OBJECT_ORIGINAL_FILE_NAME).or_else(|| text(&WPD_OBJECT_NAME))
        else {
            return Ok(None);
        };
        let is_folder = storage || kind == WPD_CONTENT_TYPE_FOLDER;
        let size = if is_folder {
            0
        } else {
            // SAFETY: a COM call on the WPD thread.
            unsafe { values.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE) }.unwrap_or(0)
        };
        // SAFETY: a COM call on the WPD thread.
        let modified = unsafe { values.GetValue(&WPD_OBJECT_DATE_MODIFIED) }
            .ok()
            .and_then(|mut value| {
                // SAFETY: every PROPVARIANT the call returns is the tagged variant.
                let tagged = unsafe { &value.Anonymous.Anonymous };
                let date = (tagged.vt == VT_DATE).then(|| {
                    // SAFETY: a VT_DATE value holds a date.
                    unsafe { tagged.Anonymous.date }
                });
                // Ignored: the date is copied out already, and nothing is left to do.
                // SAFETY: value is the PROPVARIANT the call filled in, cleared once.
                let _ = unsafe { PropVariantClear(&raw mut value) };
                date.and_then(ole_date)
            });
        let access = if storage {
            // SAFETY: reads one property on the WPD thread.
            unsafe { values.GetUnsignedIntegerValue(&WPD_STORAGE_ACCESS_CAPABILITY) }.ok()
        } else {
            None
        };
        let read_only = matches!(access, Some(1 | 2));
        let can_delete = if storage {
            access != Some(1)
        } else {
            // SAFETY: reads one property on the WPD thread.
            let permission = unsafe { values.GetBoolValue(&WPD_OBJECT_CAN_DELETE) };
            !permission.is_ok_and(|value| !value.as_bool())
        };
        Ok(Some(Child {
            id: id.to_owned(),
            parent: text(&WPD_OBJECT_PARENT_ID),
            object: Object {
                name,
                is_folder,
                size,
                modified,
            },
            storage,
            read_only,
            can_delete,
        }))
    }

    /// Resolve a listed identity beneath a storage, checking its live name and parent.
    fn existing(&mut self, path: &str) -> RemoteResult<Child> {
        let (name, parent) = write_target(path)?;
        let mut parent_id = self.resolve("/")?;
        let mut current_path = "/".to_owned();
        for component in segments(&parent) {
            let child = self.unique_child(&parent_id, &current_path, component)?;
            if !child.object.is_folder || (current_path == "/" && !child.storage) {
                return Err(RemoteError::ReadOnly);
            }
            if current_path == "/" && !child.can_delete {
                // An explicitly protected storage must never be mutated.
                return Err(RemoteError::ReadOnly);
            }
            if current_path != "/" {
                current_path.push('/');
            }
            current_path.push_str(component);
            self.ids.insert(current_path.clone(), child.id.clone());
            parent_id = child.id;
        }
        let child = self.unique_child(&parent_id, &current_path, name)?;
        if child.storage || !child.can_delete {
            return Err(RemoteError::ReadOnly);
        }
        self.ids
            .insert(format!("{current_path}/{name}"), child.id.clone());
        Ok(child)
    }

    fn unique_child(&mut self, parent: &str, path: &str, name: &str) -> RemoteResult<Child> {
        if let Some(listed) = self.listed.get(parent).and_then(|names| names.get(name)) {
            let id = listed.as_ref().ok_or(RemoteError::Exists)?;
            let item = self.child(id)?.ok_or(RemoteError::PhoneChanged)?;
            if item.object.name != name || item.parent.as_deref().is_some_and(|id| id != parent) {
                return Err(RemoteError::PhoneChanged);
            }
            if item.parent.is_some() {
                return Ok(item);
            }
            // If the driver omits the parent property, verify membership by listing it.
        }
        let children = self.children(parent, path)?;
        let mut matching = children.into_iter().filter(|item| item.object.name == name);
        let item = matching.next().ok_or(RemoteError::NotFound)?;
        if matching.next().is_some() {
            return Err(RemoteError::Exists);
        }
        Ok(item)
    }

    fn revision_of(&self, child: Child) -> Revision {
        Revision {
            session: self.session,
            worker_generation: 0,
            id: child.id,
            object: child.object,
        }
    }

    fn remove(
        &mut self,
        path: &str,
        expected: Option<&Revision>,
        deadline: Instant,
    ) -> RemoteResult<()> {
        let mut child = self.existing(path)?;
        let parent = child.parent.take();
        let current = self.revision_of(child);
        if expected.is_some_and(|revision| !revision.matches(&current)) {
            return Err(RemoteError::PhoneChanged);
        }
        let ids = delete_ids(&current.id)?;
        if Instant::now() >= deadline {
            return Err(RemoteError::Timeout);
        }
        // One object per call: the HRESULT alone distinguishes successful removal from
        // partial failure. Do not request an optional output collection from the driver.
        // SAFETY: both interfaces live for the synchronous call on the WPD thread.
        // The final pointer is documented as optional. NO_RECURSION protects new children.
        let result = trace_hresult("delete", || unsafe {
            (self.content.vtable().Delete)(
                self.content.as_raw(),
                PORTABLE_DEVICE_DELETE_NO_RECURSION.0.cast_unsigned(),
                ids.as_raw(),
                std::ptr::null_mut(),
            )
        });
        delete_status(result)?;
        if let Some(parent) = parent.as_ref()
            && let Some(names) = self.listed.get_mut(parent)
        {
            names.remove(&current.object.name);
        }
        self.listed.remove(&current.id);
        let key = format!("/{}", segments(path).join("/"));
        let prefix = format!("{key}/");
        self.ids
            .retain(|cached, _| cached != &key && !cached.starts_with(&prefix));
        Ok(())
    }

    /// Resolve the destination from current device listings, not previously cached ids.
    fn write_values(
        &mut self,
        path: &str,
        size: Option<u64>,
    ) -> RemoteResult<IPortableDeviceValues> {
        let (name, parent_path) = write_target(path)?;
        let mut id = self.resolve("/")?;
        let mut at = "/".to_owned();
        for segment in segments(&parent_path) {
            let child = self
                .children(&id, &at)?
                .into_iter()
                .find(|child| {
                    child.object.is_folder
                        && child.object.name == segment
                        && (at != "/" || child.storage)
                })
                .ok_or(RemoteError::NotFound)?;
            if child.read_only {
                return Err(RemoteError::ReadOnly);
            }
            id = child.id;
            if at != "/" {
                at.push('/');
            }
            at.push_str(segment);
        }

        let name_folded = name.to_lowercase();
        if self
            .children(&id, &at)?
            .iter()
            .any(|child| child.object.name.to_lowercase() == name_folded)
        {
            return Err(RemoteError::Exists);
        }
        let id = wide(&id);
        let name = wide(name);
        // SAFETY: plain COM activation on the WPD thread.
        let values: IPortableDeviceValues =
            unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        // SAFETY: COM call on the WPD thread; id is NUL-terminated and outlives it.
        unsafe { values.SetStringValue(&WPD_OBJECT_PARENT_ID, PCWSTR(id.as_ptr())) }
            .map_err(wpd_error)?;
        for key in [WPD_OBJECT_NAME, WPD_OBJECT_ORIGINAL_FILE_NAME] {
            // SAFETY: key and the NUL-terminated name outlive the COM call.
            unsafe { values.SetStringValue(&raw const key, PCWSTR(name.as_ptr())) }
                .map_err(wpd_error)?;
        }
        let (format, kind) = if size.is_some() {
            (WPD_OBJECT_FORMAT_UNSPECIFIED, WPD_CONTENT_TYPE_GENERIC_FILE)
        } else {
            (WPD_OBJECT_FORMAT_PROPERTIES_ONLY, WPD_CONTENT_TYPE_FOLDER)
        };
        // SAFETY: both references outlive the COM call on the WPD thread.
        unsafe { values.SetGuidValue(&WPD_OBJECT_FORMAT, &raw const format) }.map_err(wpd_error)?;
        // SAFETY: both references outlive the COM call on the WPD thread.
        unsafe { values.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &raw const kind) }
            .map_err(wpd_error)?;
        if let Some(size) = size {
            // SAFETY: the static key outlives the COM call on the WPD thread.
            unsafe { values.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size) }
                .map_err(wpd_error)?;
        }
        Ok(values)
    }

    fn mkdir(&mut self, path: &str) -> RemoteResult<()> {
        let values = self.write_values(path, None)?;
        let mut id = PWSTR::null();
        // SAFETY: the values and the object-id out pointer live through the WPD call.
        unsafe {
            self.content
                .CreateObjectWithPropertiesOnly(&values, &raw mut id)
        }
        .map_err(wpd_error)?;
        // SAFETY: WPD allocated this string for the caller; it need not be retained.
        unsafe { CoTaskMemFree(Some(id.0.cast_const().cast())) };
        Ok(())
    }

    fn upload(
        &mut self,
        path: &str,
        len: u64,
        commands: &flume::Receiver<Upload>,
        events: &flume::Sender<RemoteResult<()>>,
    ) -> RemoteResult<()> {
        let values = self.write_values(path, Some(len))?;
        let mut stream = None;
        let mut optimal = 0;
        // SAFETY: valid out pointers on the WPD thread; the optional cookie is not needed.
        unsafe {
            self.content.CreateObjectWithPropertiesAndData(
                &values,
                &raw mut stream,
                &raw mut optimal,
                std::ptr::null_mut(),
            )
        }
        .map_err(wpd_error)?;
        let stream = stream.ok_or(RemoteError::DeviceGone)?;
        let result = (|| {
            events
                .send(Ok(()))
                .map_err(|_closed| RemoteError::Cancelled)?;
            loop {
                match commands.recv_timeout(CHUNK_TIMEOUT) {
                    Ok(Upload::Chunk(chunk)) => {
                        write_all(&stream, &chunk, optimal)?;
                        events
                            .send(Ok(()))
                            .map_err(|_closed| RemoteError::Cancelled)?;
                    }
                    Ok(Upload::Commit) => {
                        // SAFETY: commits the stream on the WPD thread only after all bytes.
                        return unsafe { stream.Commit(STGC_DEFAULT) }.map_err(wpd_error);
                    }
                    Err(flume::RecvTimeoutError::Disconnected) => {
                        return Err(RemoteError::Cancelled);
                    }
                    Err(flume::RecvTimeoutError::Timeout) => return Err(RemoteError::Timeout),
                }
            }
        })();
        if result.is_err() {
            // SAFETY: best-effort rollback on the WPD thread; then the stream is dropped.
            let _ = unsafe { stream.Revert() };
        }
        result
    }

    /// Reads the object `id` and hands it to `chunk` piece by piece, at most `max` bytes; stops
    /// when `chunk` returns `false`.
    fn stream(
        &self,
        id: &str,
        max: u64,
        chunk: &mut dyn FnMut(Vec<u8>) -> bool,
    ) -> RemoteResult<()> {
        let id_w = wide(id);
        // SAFETY: a COM call on the WPD thread.
        let resources = unsafe { self.content.Transfer() }.map_err(wpd_error)?;
        let mut optimal = 0u32;
        let mut stream: Option<IStream> = None;
        // SAFETY: a COM call on the WPD thread; id_w is NUL-terminated and outlives it, and the
        // out pointers are valid.
        unsafe {
            resources.GetStream(
                PCWSTR(id_w.as_ptr()),
                &WPD_RESOURCE_DEFAULT,
                STGM_READ.0,
                &raw mut optimal,
                &raw mut stream,
            )
        }
        .map_err(wpd_error)?;
        let stream = stream.ok_or(RemoteError::NotFound)?;
        let size = (optimal as usize).clamp(64 * 1024, 1024 * 1024);
        let mut left = max;
        while left > 0 {
            let mut buf = vec![0u8; size.min(usize::try_from(left).unwrap_or(size))];
            let mut read = 0u32;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: a COM call on the WPD thread into a buffer of `len` bytes.
            unsafe { stream.Read(buf.as_mut_ptr().cast(), len, Some(&raw mut read)) }
                .ok()
                .map_err(wpd_error)?;
            if read == 0 {
                break;
            }
            buf.truncate(read as usize);
            left -= u64::from(read);
            if !chunk(buf) {
                return Err(RemoteError::Cancelled);
            }
        }
        Ok(())
    }
}

impl Open {
    fn close(&mut self) -> RemoteResult<()> {
        // A returned failure must not cause a second native Close during Drop.
        self.close_attempted = true;
        trace_hresult("close", || {
            // SAFETY: the live interface is used on the COM thread that opened it.
            unsafe { (self.device.vtable().Close)(self.device.as_raw()) }
        })
        .ok()
        .map_err(wpd_error)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        if !self.close_attempted {
            let _ = self.close();
        }
    }
}

fn trace_hresult(stage: &str, step: impl FnOnce() -> HRESULT) -> HRESULT {
    let start = Instant::now();
    let _ = writeln!(std::io::stderr(), "WPD {stage} start");
    let result = step();
    let _ = writeln!(
        std::io::stderr(),
        "WPD {stage} done 0x{:08x} {}ms",
        result.0,
        start.elapsed().as_millis()
    );
    result
}

fn trace_wpd<T>(
    stage: &str,
    step: impl FnOnce() -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    let start = Instant::now();
    let _ = writeln!(std::io::stderr(), "WPD {stage} start");
    let result = step();
    let code = result
        .as_ref()
        .map_or_else(windows::core::Error::code, |_| S_OK);
    let _ = writeln!(
        std::io::stderr(),
        "WPD {stage} done 0x{:08x} {}ms",
        code.0,
        start.elapsed().as_millis()
    );
    result
}

/// A driver may accept fewer bytes than requested in one COM write. Honour that count.
fn write_all(stream: &IStream, mut bytes: &[u8], optimal: u32) -> RemoteResult<()> {
    let max = if optimal == 0 {
        64 * 1024
    } else {
        optimal as usize
    };
    while !bytes.is_empty() {
        let len = u32::try_from(bytes.len().min(max)).unwrap_or(u32::MAX);
        let mut written = 0;
        // SAFETY: bytes has at least len bytes and written is a valid out pointer.
        unsafe { stream.Write(bytes.as_ptr().cast(), len, Some(&raw mut written)) }
            .ok()
            .map_err(wpd_error)?;
        if written == 0 || written > len {
            return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into());
        }
        bytes = &bytes[written as usize..];
    }
    Ok(())
}

/// A WPD failure as what the user should know.
/// Builds the object-ID collection using COM-owned strings rather than raw union input.
fn delete_ids(id: &str) -> RemoteResult<IPortableDevicePropVariantCollection> {
    // SAFETY: the caller has initialized COM on this thread.
    let ids: IPortableDevicePropVariantCollection = unsafe {
        CoCreateInstance(
            &PortableDevicePropVariantCollection,
            None,
            CLSCTX_INPROC_SERVER,
        )
    }
    .map_err(wpd_error)?;
    // SAFETY: activation in the caller's COM apartment.
    let values: IPortableDeviceValues =
        unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
            .map_err(wpd_error)?;
    let wide_id = wide(id);
    // SAFETY: the validated NUL-terminated buffer lives until COM copies it.
    unsafe { values.SetStringValue(&WPD_OBJECT_ID, PCWSTR(wide_id.as_ptr())) }
        .map_err(wpd_error)?;
    // SAFETY: retrieves an independent COM-owned PROPVARIANT.
    let mut value = unsafe { values.GetValue(&WPD_OBJECT_ID) }.map_err(wpd_error)?;
    // SAFETY: Add copies the value before return, even though COM owns its string.
    let added = unsafe { ids.Add(&raw const value) }.map_err(wpd_error);
    // SAFETY: clear this output exactly once whether or not Add succeeded.
    let cleared = unsafe { PropVariantClear(&raw mut value) }.map_err(wpd_error);
    added.and(cleared)?;
    Ok(ids)
}

fn delete_status(code: HRESULT) -> RemoteResult<()> {
    if code == S_OK {
        Ok(())
    } else if code.is_ok() {
        Err(RemoteError::Denied)
    } else {
        Err(wpd_error(windows::core::Error::from(code)))
    }
}

fn wpd_error(err: windows::core::Error) -> RemoteError {
    let code = err.code();
    if code == E_ACCESSDENIED {
        RemoteError::Locked
    } else if GONE.contains(&code) {
        RemoteError::DeviceGone
    } else {
        RemoteError::Server(err.message())
    }
}

/// An OLE date (days since 1899-12-30, local time, as WPD gives dates) as a point in time.
fn ole_date(days: f64) -> Option<SystemTime> {
    if !days.is_finite() || days < 1.0 {
        return None;
    }
    let local = ole_to_systemtime(days)?;
    let mut utc = SYSTEMTIME::default();
    let mut file = FILETIME::default();
    // SAFETY: a plain conversion between stack values.
    unsafe {
        windows::Win32::System::Time::TzSpecificLocalTimeToSystemTime(
            None,
            &raw const local,
            &raw mut utc,
        )
    }
    .ok()?;
    // SAFETY: a plain conversion between stack values.
    unsafe { windows::Win32::System::Time::SystemTimeToFileTime(&raw const utc, &raw mut file) }
        .ok()?;
    let ticks = (u64::from(file.dwHighDateTime) << 32) | u64::from(file.dwLowDateTime);
    // Before 1970 counts as unknown, as it always did.
    hay_core::time::system_time_from_filetime(ticks).filter(|t| *t >= SystemTime::UNIX_EPOCH)
}

/// The calendar date and time an OLE date stands for.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "days and seconds are checked to be positive and in range"
)]
fn ole_to_systemtime(days: f64) -> Option<SYSTEMTIME> {
    let whole = days.floor();
    let seconds = ((days - whole) * 86_400.0).round() as u32;
    // OLE day 0 is 1899-12-30.
    let date = jiff::civil::date(1899, 12, 30)
        .checked_add(jiff::Span::new().try_days(whole as i64).ok()?)
        .ok()?;
    Some(SYSTEMTIME {
        wYear: u16::try_from(date.year()).ok()?,
        wMonth: u16::from(date.month().cast_unsigned()),
        wDay: u16::from(date.day().cast_unsigned()),
        wHour: u16::try_from((seconds / 3600).min(23)).ok()?,
        wMinute: u16::try_from((seconds / 60) % 60).ok()?,
        wSecond: u16::try_from(seconds % 60).ok()?,
        ..SYSTEMTIME::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ole_dates_become_calendar_dates() {
        // 2026-11-23 12:00 local.
        let t = ole_to_systemtime(46_349.5).unwrap();
        assert_eq!(
            (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute),
            (2026, 11, 23, 12, 0)
        );
        let t = ole_to_systemtime(25_569.0).unwrap();
        assert_eq!((t.wYear, t.wMonth, t.wDay), (1970, 1, 1));
        assert!(ole_date(0.0).is_none());
        assert!(ole_date(f64::NAN).is_none());
    }

    #[test]
    fn a_locked_phone_and_a_pulled_cable_say_so() {
        assert!(matches!(
            wpd_error(windows::core::Error::from(E_ACCESSDENIED)),
            RemoteError::Locked
        ));
        assert!(matches!(
            wpd_error(windows::core::Error::from(E_WPD_DEVICE_NOT_OPEN)),
            RemoteError::DeviceGone
        ));
    }

    #[test]
    fn single_delete_does_not_treat_partial_success_as_removed() {
        assert!(delete_status(S_OK).is_ok());
        assert!(matches!(
            delete_status(windows::Win32::Foundation::S_FALSE),
            Err(RemoteError::Denied)
        ));
        assert!(matches!(
            delete_status(E_WPD_DEVICE_NOT_OPEN),
            Err(RemoteError::DeviceGone)
        ));
    }

    #[test]
    fn delete_ids_round_trip_through_native_wpd_collection() {
        let wpd = Wpd::new();
        wpd.run(|_| {
            let source = "عنصر-42";
            let ids = delete_ids(source)?;
            let mut count = 0;
            // SAFETY: the WPD COM apartment is initialized and count is writable.
            unsafe { ids.GetCount(&raw mut count) }.map_err(wpd_error)?;
            assert_eq!(count, 1);
            let mut out = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::default();
            // SAFETY: COM fills the initialized output for the one item.
            unsafe { ids.GetAt(0, &raw mut out) }.map_err(wpd_error)?;
            // SAFETY: GetAt initialized a tagged PROPVARIANT.
            let tagged = unsafe { &out.Anonymous.Anonymous };
            let text = if tagged.vt == windows::Win32::System::Variant::VT_LPWSTR {
                // SAFETY: the string is live until the variant is cleared.
                let raw = unsafe { tagged.Anonymous.pwszVal };
                if raw.is_null() {
                    None
                } else {
                    // SAFETY: a non-null COM-owned LPWSTR stays valid until cleared.
                    unsafe { raw.to_string() }.ok()
                }
            } else {
                None
            };
            // SAFETY: clear the independent result once.
            unsafe { PropVariantClear(&raw mut out) }.map_err(wpd_error)?;
            assert_eq!(text.as_deref(), Some(source));
            Ok(())
        })
        .unwrap();
    }

    /// Lists whatever devices this PC has (none on CI); only checks the calls don't fail.
    #[test]
    fn lists_the_devices_on_this_pc() {
        let wpd = Wpd::new();
        let devices = wpd.devices().unwrap();
        for d in &devices {
            assert!(!d.key.is_empty() && !d.name.is_empty());
        }
    }
}
