//! A fake phone for tests (#292): devices and their files in memory, behind the same
//! [`Portable`] trait the WPD backend implements, so everything above it is tested without a
//! phone.

#![expect(missing_docs, reason = "test support: a failure should stop the test")]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::time::SystemTime;

use parking_lot::Mutex;

use crate::error::{RemoteError, RemoteResult};
use crate::hub::TransferSink;
use crate::mtp::{Device, Object, Portable, Revision, segments, write_target};

/// A file or folder on a fake device.
#[derive(Clone, Debug)]
pub enum Node {
    File(Vec<u8>),
    Folder(BTreeMap<String, Self>),
}

impl Node {
    /// A folder holding `items`.
    pub fn folder<const N: usize>(items: [(&str, Self); N]) -> Self {
        Self::Folder(items.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    }

    /// A file holding `bytes`.
    pub fn file(bytes: &[u8]) -> Self {
        Self::File(bytes.to_vec())
    }

    fn at(&self, path: &str) -> Option<&Self> {
        let mut node = self;
        for name in segments(path) {
            match node {
                Self::Folder(items) => node = items.get(name)?,
                Self::File(_) => return None,
            }
        }
        Some(node)
    }

    fn at_mut(&mut self, path: &str) -> Option<&mut Self> {
        let mut node = self;
        for name in segments(path) {
            match node {
                Self::Folder(items) => node = items.get_mut(name)?,
                Self::File(_) => return None,
            }
        }
        Some(node)
    }

    fn revision(&self, name: &str, path: &str) -> Revision {
        use sha2::Digest as _;
        let id = match self {
            Self::File(bytes) => {
                format!(
                    "{path}:{}",
                    hay_core::format::hex(&sha2::Sha256::digest(bytes))
                )
            }
            Self::Folder(_) => path.to_owned(),
        };
        Revision {
            session: 0,
            #[cfg(windows)]
            worker_generation: 0,
            id,
            object: Self::object(name, self),
        }
    }

    fn object(name: &str, node: &Self) -> Object {
        Object {
            name: name.to_owned(),
            is_folder: matches!(node, Self::Folder(_)),
            size: match node {
                Self::File(bytes) => bytes.len() as u64,
                Self::Folder(_) => 0,
            },
            modified: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)),
        }
    }
}

/// Fake devices: plug them in and out, lock their screens.
#[derive(Default)]
pub struct FakeDevices {
    devices: Mutex<Vec<(Device, Node, bool)>>,
    short: std::sync::atomic::AtomicBool,
    denied_removal: Mutex<Option<String>>,
    finished_removals: std::sync::atomic::AtomicUsize,
}

impl FakeDevices {
    /// Connects a device named `name` with key `key` holding `root` (its storages).
    pub fn plug(&self, key: &str, name: &str, root: Node) {
        self.devices.lock().push((
            Device {
                key: key.to_owned(),
                name: name.to_owned(),
            },
            root,
            false,
        ));
    }

    /// Makes file reads end early despite the advertised size.
    pub fn shorten_reads(&self) {
        self.short.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Refuses deletion of the given path without affecting file reads.
    pub fn deny_removal_at(&self, path: &str) {
        *self.denied_removal.lock() = Some(path.to_owned());
    }

    /// Number of completed removal batches, including ones with an error.
    pub fn finished_removals(&self) -> usize {
        self.finished_removals
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Disconnects the device `key`.
    pub fn unplug(&self, key: &str) {
        self.devices.lock().retain(|(d, _, _)| d.key != key);
    }

    /// Locks or unlocks the device's screen (locked devices refuse access).
    pub fn set_locked(&self, key: &str, locked: bool) {
        for (d, _, l) in self.devices.lock().iter_mut() {
            if d.key == key {
                *l = locked;
            }
        }
    }

    fn store(&self, key: &str, path: &str, node: Node) -> RemoteResult<()> {
        let (name, parent) = write_target(path)?;
        let mut devices = self.devices.lock();
        let (_, root, locked) = devices
            .iter_mut()
            .find(|(d, _, _)| d.key == key)
            .ok_or(RemoteError::DeviceGone)?;
        if *locked {
            return Err(RemoteError::Locked);
        }
        let Some(Node::Folder(items)) = root.at_mut(&parent) else {
            return Err(RemoteError::NotFound);
        };
        if items
            .keys()
            .any(|key| key.to_lowercase() == name.to_lowercase())
        {
            return Err(RemoteError::Exists);
        }
        items.insert(name.to_owned(), node);
        drop(devices);
        Ok(())
    }

    fn with<T>(&self, key: &str, f: impl FnOnce(&Node) -> RemoteResult<T>) -> RemoteResult<T> {
        let (root, locked) = self
            .devices
            .lock()
            .iter()
            .find(|(d, _, _)| d.key == key)
            .map(|(_, root, locked)| (root.clone(), *locked))
            .ok_or(RemoteError::DeviceGone)?;
        if locked {
            return Err(RemoteError::Locked);
        }
        f(&root)
    }
}

impl Portable for FakeDevices {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        Ok(self
            .devices
            .lock()
            .iter()
            .map(|(d, _, _)| d.clone())
            .collect())
    }

    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
        self.with(device, |root| match root.at(path) {
            Some(Node::Folder(items)) => {
                Ok(items.iter().map(|(k, v)| Node::object(k, v)).collect())
            }
            Some(Node::File(_)) => Err(RemoteError::Server("not a folder".into())),
            None => Err(RemoteError::NotFound),
        })
    }

    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
        self.with(device, |root| {
            let node = root.at(path).ok_or(RemoteError::NotFound)?;
            let name = segments(path).last().copied().unwrap_or_default();
            Ok(Node::object(name, node))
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
        let bytes = self.with(device, |root| match root.at(path) {
            Some(Node::File(bytes)) => Ok(bytes.clone()),
            Some(Node::Folder(_)) => Err(RemoteError::Server("not a file".into())),
            None => Err(RemoteError::NotFound),
        })?;
        let n = if self.short.load(std::sync::atomic::Ordering::Relaxed) {
            bytes.len().saturating_sub(1)
        } else {
            bytes.len()
        }
        .min(usize::try_from(max).unwrap_or(usize::MAX));
        for chunk in bytes[..n].chunks(4) {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            out.write_all(chunk)?;
            sink.add_bytes(chunk.len() as u64);
        }
        Ok(n as u64)
    }

    fn revision(&self, device: &str, path: &str) -> RemoteResult<Revision> {
        let (name, _) = write_target(path)?;
        self.with(device, |root| {
            let node = root.at(path).ok_or(RemoteError::NotFound)?;
            Ok(node.revision(name, path))
        })
    }

    fn remove(&self, device: &str, path: &str, expected: Option<&Revision>) -> RemoteResult<()> {
        let (name, parent) = write_target(path)?;
        let mut devices = self.devices.lock();
        let (_, root, locked) = devices
            .iter_mut()
            .find(|(d, _, _)| d.key == device)
            .ok_or(RemoteError::DeviceGone)?;
        if *locked {
            return Err(RemoteError::Locked);
        }
        let Some(Node::Folder(items)) = root.at_mut(&parent) else {
            return Err(RemoteError::NotFound);
        };
        let node = items.get(name).ok_or(RemoteError::NotFound)?;
        if expected.is_some_and(|r| !r.matches(&node.revision(name, path))) {
            return Err(RemoteError::PhoneChanged);
        }
        if matches!(node, Node::Folder(children) if !children.is_empty()) {
            return Err(RemoteError::Denied);
        }
        if self.denied_removal.lock().as_deref() == Some(path) {
            return Err(RemoteError::Denied);
        }
        let _removed = items.remove(name);
        drop(devices);
        Ok(())
    }

    fn finish_removals(&self, _: &str) {
        self.finished_removals
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn mkdir(&self, device: &str, path: &str) -> RemoteResult<()> {
        self.store(device, path, Node::Folder(BTreeMap::new()))
    }

    fn write(
        &self,
        device: &str,
        path: &str,
        reader: &mut dyn Read,
        len: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        let mut bytes = Vec::new();
        let got = reader.take(len).read_to_end(&mut bytes)? as u64;
        if got != len {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
        }
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        self.store(device, path, Node::File(bytes))?;
        sink.add_bytes(got);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use hay_core::fs::Fs as _;
    use hay_core::remote::RemoteUrl;

    use super::*;
    use crate::hub::{NoProgress, Remotes, RemotesConfig};

    struct NoHttp;

    impl crate::dav::Transport for NoHttp {
        fn send(
            &self,
            _: crate::dav::Request<'_>,
            _: &mut dyn Write,
            _: crate::dav::Progress<'_>,
        ) -> RemoteResult<u16> {
            Err(RemoteError::Server("no http".into()))
        }
    }

    fn phone() -> (Arc<FakeDevices>, Arc<Remotes>) {
        let devices = Arc::new(FakeDevices::default());
        devices.plug(
            "pixel-7-3fa2c1",
            "Pixel 7",
            Node::folder([(
                "Internal shared storage",
                Node::folder([(
                    "DCIM",
                    Node::folder([("IMG_0001.jpg", Node::file(b"jpeg bytes"))]),
                )]),
            )]),
        );
        let remotes = Remotes::new(RemotesConfig {
            known_hosts: None,
            cache_dir: std::env::temp_dir().join(format!("hay-mtp-test-{}", std::process::id())),
            secrets: Arc::new(crate::creds::NoSecrets),
            transport: Arc::new(NoHttp),
            portable: Arc::clone(&devices) as Arc<dyn Portable>,
        });
        (devices, remotes)
    }

    fn url(s: &str) -> RemoteUrl {
        RemoteUrl::from_path(Path::new(s)).unwrap()
    }

    /// Browsing and copying off the phone go through the same calls as any remote location.
    #[test]
    fn a_phone_is_browsed_and_read_like_a_remote_folder() {
        let (_, remotes) = phone();
        assert_eq!(remotes.portable_devices().unwrap()[0].name, "Pixel 7");
        let fs = crate::RoutingFs::new(Arc::new(hay_core::RealFs), Arc::clone(&remotes));
        let root: Vec<String> = fs
            .read_dir(Path::new("mtp://pixel-7-3fa2c1"))
            .unwrap()
            .map(|e| e.unwrap().name.to_string())
            .collect();
        assert_eq!(root, ["Internal shared storage"]);
        let photo = url("mtp://pixel-7-3fa2c1/Internal shared storage/DCIM/IMG_0001.jpg");
        let entry = remotes.stat(&photo).unwrap();
        assert_eq!((entry.size, entry.is_dir_like()), (10, false));
        assert_eq!(remotes.read_head(&photo, 4).unwrap(), b"jpeg");
        let tmp_dir = tempfile::tempdir().unwrap();
        let dest = tmp_dir.path().join("copy.jpg");
        remotes.download_file(&photo, &dest, &NoProgress).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"jpeg bytes");
    }

    #[test]
    fn phone_copies_allow_new_files_and_folders_without_replacing_existing_files() {
        let (_, remotes) = phone();
        let dcim = url("mtp://pixel-7-3fa2c1/Internal shared storage/DCIM");
        let photo = dcim.join("IMG_0001.jpg");
        let new_folder = dcim.join("نسخ جديدة");
        remotes.mkdir(&new_folder).unwrap();
        let copied = new_folder.join("صورة.jpg");
        let data = b"new photo";
        remotes
            .upload_file(
                Path::new("new.jpg"),
                &copied,
                &mut data.as_slice(),
                data.len() as u64,
                &NoProgress,
            )
            .unwrap();
        assert_eq!(remotes.read_head(&copied, 32).unwrap(), data);
        assert_eq!(remotes.read_head(&photo, 32).unwrap(), b"jpeg bytes");
        assert!(matches!(
            remotes.rename(&photo, &dcim.join("b.jpg")),
            Err(RemoteError::ReadOnly)
        ));
        assert!(matches!(
            remotes.upload_file(
                Path::new("a"),
                &dcim.join("img_0001.JPG"),
                &mut std::io::empty(),
                0,
                &NoProgress
            ),
            Err(RemoteError::Exists)
        ));
        let short = new_folder.join("short.txt");
        assert!(
            remotes
                .upload_file(
                    Path::new("short.txt"),
                    &short,
                    &mut b"a".as_slice(),
                    2,
                    &NoProgress
                )
                .is_err()
        );
        assert!(matches!(remotes.stat(&short), Err(RemoteError::NotFound)));
        let root = url("mtp://pixel-7-3fa2c1");
        assert!(matches!(
            remotes.mkdir(&root.join("new")),
            Err(RemoteError::ReadOnly)
        ));
        assert!(matches!(
            remotes.create_empty(&dcim.join("a")),
            Err(RemoteError::ReadOnly)
        ));
    }

    #[test]
    fn phone_deletes_files_and_folders_but_not_storages_or_a_replacement() {
        let (devices, remotes) = phone();
        let root = url("mtp://pixel-7-3fa2c1");
        let storage = root.join("Internal shared storage");
        let dcim = storage.join("DCIM");
        let file = dcim.join("IMG_0001.jpg");
        assert!(matches!(
            remotes.delete(&storage, &NoProgress),
            Err(RemoteError::ReadOnly)
        ));
        let stamp = remotes.phone_revision(&file).unwrap();
        devices.set_locked(&root.host, true);
        assert!(matches!(
            remotes.delete(&file, &NoProgress),
            Err(RemoteError::Locked)
        ));
        devices.set_locked(&root.host, false);
        remotes.delete(&file, &NoProgress).unwrap();
        let data = b"other photo";
        remotes
            .upload_file(
                Path::new("photo"),
                &file,
                &mut data.as_slice(),
                data.len() as u64,
                &NoProgress,
            )
            .unwrap();
        assert!(matches!(
            remotes.remove_phone_item(&file, &stamp, &NoProgress),
            Err(RemoteError::PhoneChanged)
        ));
        assert_eq!(remotes.read_head(&file, 32).unwrap(), data);
        remotes.delete(&dcim, &NoProgress).unwrap();
        assert!(remotes.list(&storage).unwrap().is_empty());
        assert_eq!(remotes.list(&root).unwrap().len(), 1);
        assert_eq!(devices.finished_removals(), 2);
    }

    #[test]
    fn deeply_nested_phone_paths_are_refused_before_removal() {
        let (_devices, remotes) = phone();
        let path = format!(
            "mtp://pixel-7-3fa2c1/Internal shared storage/DCIM{}",
            "/nested".repeat(80)
        );
        let deep = url(&path);
        assert!(matches!(
            remotes.delete(&deep, &NoProgress),
            Err(RemoteError::PhoneTreeTooDeep)
        ));
        let photo = url("mtp://pixel-7-3fa2c1/Internal shared storage/DCIM/IMG_0001.jpg");
        assert_eq!(remotes.read_head(&photo, 32).unwrap(), b"jpeg bytes");
    }

    /// A locked phone and a pulled cable say what happened.
    #[test]
    fn a_locked_or_unplugged_phone_says_so() {
        let (devices, remotes) = phone();
        let root = url("mtp://pixel-7-3fa2c1");
        devices.set_locked("pixel-7-3fa2c1", true);
        assert!(matches!(remotes.list(&root), Err(RemoteError::Locked)));
        devices.set_locked("pixel-7-3fa2c1", false);
        assert!(remotes.list(&root).is_ok());
        devices.unplug("pixel-7-3fa2c1");
        assert!(matches!(remotes.list(&root), Err(RemoteError::DeviceGone)));
        assert!(remotes.portable_devices().unwrap().is_empty());
    }
}
