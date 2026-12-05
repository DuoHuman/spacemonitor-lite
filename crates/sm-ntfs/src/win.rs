//! Windows-only layer: raw volume access, `$MFT` streaming, USN journal FSCTLs, file record
//! and file id lookups. Every function here is a thin wrapper; all parsing lives in the
//! platform-independent modules. Requires an elevated process.

use std::ffi::c_void;
use std::io;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use anyhow::{bail, Context};
use sm_core::{FileId, Sizes};
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FileIdType, FileStandardInfo, GetDiskFreeSpaceExW, GetFileInformationByHandleEx, OpenFileById, ReadFile, SetFilePointerEx,
    FILE_BEGIN, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::boot::BootSector;
use crate::mft::{self, MftLayout};
use crate::resolve::RecordFetch;
pub use crate::tail::{is_journal_lost, JournalTail, Poll};

const FSCTL_GET_NTFS_VOLUME_DATA: u32 = 0x0009_0064;
const FSCTL_GET_NTFS_FILE_RECORD: u32 = 0x0009_0068;
const FSCTL_READ_USN_JOURNAL: u32 = 0x0009_00BB;
const FSCTL_CREATE_USN_JOURNAL: u32 = 0x0009_00E7;
const FSCTL_QUERY_USN_JOURNAL: u32 = 0x0009_00F4;
const FSCTL_DELETE_USN_JOURNAL: u32 = 0x0009_00F8;

#[repr(C)]
#[derive(Default)]
struct NtfsVolumeDataBuffer {
    volume_serial_number: i64,
    number_sectors: i64,
    total_clusters: i64,
    free_clusters: i64,
    total_reserved: i64,
    bytes_per_sector: u32,
    bytes_per_cluster: u32,
    bytes_per_file_record_segment: u32,
    clusters_per_file_record_segment: u32,
    mft_valid_data_length: i64,
    mft_start_lcn: i64,
    mft2_start_lcn: i64,
    mft_zone_start: i64,
    mft_zone_end: i64,
}

#[repr(C)]
#[derive(Default)]
struct UsnJournalDataV0 {
    usn_journal_id: u64,
    first_usn: i64,
    next_usn: i64,
    lowest_valid_usn: i64,
    max_usn: i64,
    maximum_size: u64,
    allocation_delta: u64,
}

#[repr(C)]
struct ReadUsnJournalDataV1 {
    start_usn: i64,
    reason_mask: u32,
    return_only_on_close: u32,
    timeout: u64,
    bytes_to_wait_for: u64,
    usn_journal_id: u64,
    min_major_version: u16,
    max_major_version: u16,
}

#[repr(C)]
struct CreateUsnJournalData {
    maximum_size: u64,
    allocation_delta: u64,
}

#[repr(C)]
struct DeleteUsnJournalData {
    usn_journal_id: u64,
    delete_flags: u32,
}

// Layouts must match the Windows SDK, or the FSCTLs fail with ERROR_INVALID_PARAMETER.
const _: () = assert!(size_of::<NtfsVolumeDataBuffer>() == 96);
const _: () = assert!(size_of::<UsnJournalDataV0>() == 56);
const _: () = assert!(size_of::<ReadUsnJournalDataV1>() == 48);
const _: () = assert!(size_of::<CreateUsnJournalData>() == 16);

/// Owned volume handle.
pub struct Volume {
    handle: HANDLE,
    letter: char,
    pub boot: BootSector,
}

// The handle is only used through synchronous calls.
unsafe impl Send for Volume {}

impl Drop for Volume {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle) };
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalInfo {
    pub id: u64,
    pub first_usn: i64,
    pub next_usn: i64,
    pub max_size: u64,
    pub allocation_delta: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct VolumeData {
    pub total_clusters: u64,
    pub free_clusters: u64,
    pub bytes_per_cluster: u32,
    pub record_size: u32,
    pub mft_valid_data_length: u64,
}

impl Volume {
    /// Opens `\\.\X:` for reading. Needs administrator rights.
    pub fn open(letter: char) -> anyhow::Result<Self> {
        Self::open_with(letter, GENERIC_READ)
    }

    /// Opens with write access too; only needed for `FSCTL_CREATE_USN_JOURNAL`.
    pub fn open_rw(letter: char) -> anyhow::Result<Self> {
        Self::open_with(letter, GENERIC_READ | GENERIC_WRITE)
    }

    fn open_with(letter: char, access: u32) -> anyhow::Result<Self> {
        let letter = letter.to_ascii_uppercase();
        let path = wide(&format!(r"\\.\{letter}:"));
        let handle = unsafe {
            CreateFileW(path.as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null(), OPEN_EXISTING, 0, null_mut())
        };
        if handle == INVALID_HANDLE_VALUE {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(5) {
                bail!("access denied opening volume {letter}: (run from an elevated terminal)");
            }
            return Err(e).with_context(|| format!("opening volume {letter}:"));
        }
        let mut v = Self { handle, letter, boot: unsafe { zeroed() } };
        let mut sector = vec![0u8; 4096];
        v.read_at(0, &mut sector).context("reading boot sector")?;
        v.boot = BootSector::parse(&sector).with_context(|| format!("{letter}: is not an NTFS volume"))?;
        Ok(v)
    }

    pub fn letter(&self) -> char {
        self.letter
    }

    /// Reads `buf.len()` bytes at `offset`. Offset and length must be sector multiples.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let ok = unsafe { SetFilePointerEx(self.handle, offset as i64, null_mut(), FILE_BEGIN) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut done = 0usize;
        while done < buf.len() {
            let want = (buf.len() - done).min(1 << 30) as u32;
            let mut got = 0u32;
            let ok = unsafe { ReadFile(self.handle, buf[done..].as_mut_ptr(), want, &mut got, null_mut()) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            if got == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short volume read"));
            }
            done += got as usize;
        }
        Ok(())
    }

    fn ioctl(&self, code: u32, input: *const c_void, in_len: usize, out: *mut c_void, out_len: usize) -> io::Result<usize> {
        let mut returned = 0u32;
        let ok = unsafe { DeviceIoControl(self.handle, code, input, in_len as u32, out, out_len as u32, &mut returned, null_mut()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(returned as usize)
    }

    pub fn volume_data(&self) -> io::Result<VolumeData> {
        let mut d = NtfsVolumeDataBuffer::default();
        self.ioctl(FSCTL_GET_NTFS_VOLUME_DATA, null(), 0, &mut d as *mut _ as *mut c_void, size_of::<NtfsVolumeDataBuffer>())?;
        Ok(VolumeData {
            total_clusters: d.total_clusters as u64,
            free_clusters: d.free_clusters as u64,
            bytes_per_cluster: d.bytes_per_cluster,
            record_size: d.bytes_per_file_record_segment,
            mft_valid_data_length: d.mft_valid_data_length as u64,
        })
    }

    pub fn query_journal(&self) -> io::Result<JournalInfo> {
        let mut d = UsnJournalDataV0::default();
        self.ioctl(FSCTL_QUERY_USN_JOURNAL, null(), 0, &mut d as *mut _ as *mut c_void, size_of::<UsnJournalDataV0>())?;
        Ok(JournalInfo {
            id: d.usn_journal_id,
            first_usn: d.first_usn,
            next_usn: d.next_usn,
            max_size: d.maximum_size,
            allocation_delta: d.allocation_delta,
        })
    }

    /// Creates the journal or changes its size. Changes system state: only call on an
    /// explicit user request. Needs a handle from [`Volume::open_rw`].
    pub fn create_journal(&self, max_size: u64, allocation_delta: u64) -> io::Result<()> {
        let d = CreateUsnJournalData { maximum_size: max_size, allocation_delta };
        self.ioctl(FSCTL_CREATE_USN_JOURNAL, &d as *const _ as *const c_void, size_of::<CreateUsnJournalData>(), null_mut(), 0)?;
        Ok(())
    }

    /// Deletes the journal and waits until Windows finished (`USN_DELETE_FLAG_DELETE |
    /// NOTIFY`). Changes system state: other software reading the journal loses its place.
    /// Only on an explicit user request. Needs a handle from [`Volume::open_rw`].
    pub fn delete_journal(&self, journal_id: u64) -> io::Result<()> {
        let d = DeleteUsnJournalData { usn_journal_id: journal_id, delete_flags: 1 | 2 };
        self.ioctl(FSCTL_DELETE_USN_JOURNAL, &d as *const _ as *const c_void, size_of::<DeleteUsnJournalData>(), null_mut(), 0)?;
        Ok(())
    }

    /// One non-blocking journal read starting at `start_usn`. Returns bytes written to `buf`.
    pub fn read_journal(&self, journal_id: u64, start_usn: i64, buf: &mut [u8]) -> io::Result<usize> {
        let input = ReadUsnJournalDataV1 {
            start_usn,
            reason_mask: 0xFFFF_FFFF,
            return_only_on_close: 0,
            timeout: 0,
            bytes_to_wait_for: 0,
            usn_journal_id: journal_id,
            min_major_version: 2,
            max_major_version: 3,
        };
        self.ioctl(
            FSCTL_READ_USN_JOURNAL,
            &input as *const _ as *const c_void,
            size_of::<ReadUsnJournalDataV1>(),
            buf.as_mut_ptr() as *mut c_void,
            buf.len(),
        )
    }

    /// `FSCTL_GET_NTFS_FILE_RECORD`: the nearest in-use record at or below `record_no`.
    pub fn file_record(&self, record_no: u64) -> io::Result<Option<(u64, Vec<u8>)>> {
        let input = record_no as i64;
        let mut out = vec![0u8; 12 + self.boot.record_size as usize];
        match self.ioctl(FSCTL_GET_NTFS_FILE_RECORD, &input as *const _ as *const c_void, 8, out.as_mut_ptr() as *mut c_void, out.len()) {
            Ok(n) if n >= 12 => {
                let returned = u64::from_le_bytes(out[0..8].try_into().expect("8 bytes")) & 0x0000_FFFF_FFFF_FFFF;
                let len = u32::from_le_bytes(out[8..12].try_into().expect("4 bytes")) as usize;
                let len = len.min(n - 12);
                Ok(Some((returned, out[12..12 + len].to_vec())))
            }
            Ok(_) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Sizes via `OpenFileById` + `FileStandardInfo`; `None` if the id no longer exists.
    pub fn standard_info(&self, id: FileId) -> io::Result<Option<Sizes>> {
        let desc = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id.to_ntfs_ref() as i64 },
        };
        let h = unsafe {
            OpenFileById(
                self.handle,
                &desc,
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                FILE_FLAG_BACKUP_SEMANTICS,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            let e = io::Error::last_os_error();
            // ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER: the id is gone.
            return if matches!(e.raw_os_error(), Some(2 | 87)) { Ok(None) } else { Err(e) };
        }
        let mut info: FILE_STANDARD_INFO = unsafe { zeroed() };
        let ok = unsafe {
            GetFileInformationByHandleEx(h, FileStandardInfo, &mut info as *mut _ as *mut c_void, size_of::<FILE_STANDARD_INFO>() as u32)
        };
        let err = io::Error::last_os_error();
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(err);
        }
        Ok(Some(Sizes::new(info.EndOfFile as u64, info.AllocationSize as u64)))
    }
}

/// Total and free bytes of the volume mounted at `X:\`.
pub fn disk_space(letter: char) -> io::Result<(u64, u64)> {
    let root = wide(&format!("{}:\\", letter.to_ascii_uppercase()));
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((total, free))
}

/// Resident set size of this process.
pub fn process_rss() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c: PROCESS_MEMORY_COUNTERS = unsafe { zeroed() };
    c.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (ok != 0).then_some(c.WorkingSetSize as u64)
}

// ----- $MFT streaming and journal (logic in `mft` / `tail`) ------------------------------

/// Locates `$MFT` on the volume.
pub fn mft_layout(vol: &Volume) -> anyhow::Result<MftLayout> {
    let vd = vol.volume_data().context("FSCTL_GET_NTFS_VOLUME_DATA")?;
    mft::layout(&mut |o, b| vol.read_at(o, b), &vol.boot, vd.mft_valid_data_length)
}

/// Streams all initialized `$MFT` records in 16 MB reads.
pub fn read_mft(vol: &Volume, layout: &MftLayout, f: impl FnMut(u64, &mut [u8])) -> anyhow::Result<u64> {
    let chunk = (16u64 << 20) / layout.cluster as u64 * layout.cluster as u64;
    mft::stream(&mut |o, b| vol.read_at(o, b), layout, chunk.max(layout.cluster as u64), f)
}

/// One poll of the journal on a live volume.
pub fn poll_journal(tail: &mut JournalTail, vol: &Volume) -> anyhow::Result<Poll> {
    tail.poll(&mut |id, start, buf| vol.read_journal(id, start, buf))
}

/// [`RecordFetch`] over a live volume.
pub struct LiveRecords<'a>(pub &'a Volume);

impl RecordFetch for LiveRecords<'_> {
    fn fetch(&mut self, record_no: u64) -> anyhow::Result<Option<(u64, Vec<u8>)>> {
        Ok(self.0.file_record(record_no)?)
    }

    fn sizes_by_id(&mut self, id: FileId) -> anyhow::Result<Option<Sizes>> {
        Ok(self.0.standard_info(id)?)
    }
}
