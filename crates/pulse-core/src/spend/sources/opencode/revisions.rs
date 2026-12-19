use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::Usage;
use crate::spend::sources::SpendAgent;

pub(super) const MAX_ROWS: usize = 50_000;
#[cfg(not(test))]
const MAX_STORES: usize = 4;
// A test executable opens many independent temporary homes concurrently.
#[cfg(test)]
const MAX_STORES: usize = 32;

/// An open file's identity, independent of its modification time and size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Identity(u64, u64, u64);

impl Identity {
    pub(crate) fn at(path: &Path) -> Option<Self> {
        Self::of(&File::open(path).ok()?)
    }

    #[cfg(windows)]
    fn of(file: &File) -> Option<Self> {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;

        #[repr(C)]
        struct FileInformation {
            attributes: u32,
            created: [u32; 2],
            accessed: [u32; 2],
            written: [u32; 2],
            volume: u32,
            size: [u32; 2],
            links: u32,
            index_high: u32,
            index_low: u32,
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn GetFileInformationByHandle(file: *mut c_void, information: *mut FileInformation) -> i32;
        }

        let mut information = std::mem::MaybeUninit::<FileInformation>::uninit();
        // The file owns the handle, and Windows initializes the output on success.
        let information = unsafe {
            (GetFileInformationByHandle(file.as_raw_handle(), information.as_mut_ptr()) != 0)
                .then(|| information.assume_init())?
        };
        let index = (u64::from(information.index_high) << 32) | u64::from(information.index_low);
        let birth = (u64::from(information.created[1]) << 32) | u64::from(information.created[0]);
        (index != 0).then_some(Self(u64::from(information.volume), index, birth))
    }

    #[cfg(unix)]
    fn of(file: &File) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().ok()?;
        Some(Self(meta.dev(), meta.ino(), 0))
    }

    #[cfg(not(any(windows, unix)))]
    fn of(_file: &File) -> Option<Self> {
        None
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Revision {
    pub(super) file: Identity,
    pub(super) modern: bool,
    pub(super) row: i64,
    pub(super) session: String,
    pub(super) created: i64,
    pub(super) updated: i64,
    pub(super) bytes: i64,
}

pub(super) struct Entry {
    pub(super) revision: Revision,
    pub(super) usage: Option<Usage>,
}

#[derive(Default)]
pub(crate) struct Index {
    pub(super) rows: HashMap<String, Entry>,
    pub(crate) source_stamp: Option<String>,
    #[cfg(test)]
    pub(super) body_reads: usize,
}

pub(crate) struct StoreKey<'a> {
    pub(crate) agent: SpendAgent,
    pub(crate) home: &'a Path,
    pub(crate) cache: &'a Path,
}

type Stored = (SpendAgent, PathBuf, PathBuf, Index);

#[derive(Default)]
pub(crate) struct Indexes(Vec<Stored>);

static INDEXES: Mutex<Indexes> = Mutex::new(Indexes(Vec::new()));
static RELEASE: AtomicBool = AtomicBool::new(false);

impl Indexes {
    pub(crate) fn lock() -> MutexGuard<'static, Self> {
        let mut indexes = INDEXES.lock().unwrap_or_else(|error| error.into_inner());
        if RELEASE.swap(false, Ordering::AcqRel) {
            indexes.0.clear();
        }
        indexes
    }

    pub(crate) fn get(&mut self, key: StoreKey<'_>) -> &mut Index {
        let Self(indexes) = self;
        let entry = match indexes.iter().position(|(agent, home, cache, _)| {
            *agent == key.agent && home == key.home && cache == key.cache
        }) {
            Some(position) => indexes.remove(position),
            None => {
                if indexes.len() == MAX_STORES {
                    indexes.remove(0);
                }
                (key.agent, key.home.into(), key.cache.into(), Index::default())
            }
        };
        indexes.push(entry);
        &mut indexes.last_mut().expect("just inserted an index").3
    }

    pub(crate) fn release() {
        RELEASE.store(true, Ordering::Release);
        if let Ok(mut indexes) = INDEXES.try_lock() {
            indexes.0.clear();
        }
    }
}
