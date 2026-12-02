//! On-demand streaming file I/O and virtual Xbox drive mapping for Android HLE.
//!
//! Large console archives (hundreds of gigabytes, such as `.rpf` packages) can
//! never be buffered or copied wholesale into a 16 GB phone's RAM. Every read
//! here goes through positioned `pread` (`FileExt::read_at` on Unix/Android,
//! `FileExt::seek_read` on Windows) into caller-owned or budget-capped buffers
//! aligned to 4 KiB pages.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Error, ErrorKind};
use std::path::{Component, Path, PathBuf};

/// 4 KiB kernel page size enforced across mobile streaming windows.
pub const PAGE_SIZE: u64 = 4096;

/// Explicit I/O ceilings preventing whole-archive loads or handle exhaustion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoBudget {
    /// Maximum bytes allowed in a single on-demand window read.
    pub max_window_bytes: usize,
    /// Maximum simultaneously open guest file handles.
    pub max_open_files: usize,
}

impl IoBudget {
    /// Small ceiling for unit tests and lightweight fixtures.
    pub const fn fixture() -> Self {
        Self {
            max_window_bytes: 1024 * 1024,
            max_open_files: 32,
        }
    }

    /// Mobile ceiling for a 16 GB shared-memory Android device.
    pub const fn phone() -> Self {
        Self {
            max_window_bytes: 16 * 1024 * 1024,
            max_open_files: 256,
        }
    }
}

/// Page-aligned window geometry computed for an arbitrary `(offset, len)` read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowSpec {
    pub aligned_offset: u64,
    pub aligned_len: usize,
    pub prefix_skip: usize,
    pub requested_len: usize,
}

impl WindowSpec {
    /// Computes a 4 KiB page-aligned window covering `offset..offset+len`
    /// while enforcing `budget.max_window_bytes`.
    pub fn aligned(offset: u64, len: usize, budget: &IoBudget) -> io::Result<Self> {
        if len == 0 {
            return Err(Error::new(ErrorKind::InvalidInput, "window length must be non-zero"));
        }
        if len > budget.max_window_bytes {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "window read of {len} bytes exceeds max_window_bytes ({})",
                    budget.max_window_bytes
                ),
            ));
        }
        let aligned_offset = offset & !(PAGE_SIZE - 1);
        let prefix_skip = (offset - aligned_offset) as usize;
        let span = prefix_skip
            .checked_add(len)
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "window span overflow"))?;
        let page = PAGE_SIZE as usize;
        let aligned_len = span
            .checked_add(page - 1)
            .map(|v| v & !(page - 1))
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "aligned window length overflow"))?;
        Ok(Self {
            aligned_offset,
            aligned_len,
            prefix_skip,
            requested_len: len,
        })
    }
}

/// Positioned, read-only streaming file backed by OS `pread` / `seek_read`.
pub struct StreamFile {
    file: File,
    len: u64,
}

impl StreamFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self { file, len })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Reads bytes at `offset` directly into the caller-owned `dst` buffer
    /// without mutating a shared file cursor (thread-safe `pread`).
    pub fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        if dst.is_empty() || offset >= self.len {
            return Ok(0);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file.read_at(dst, offset)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            self.file.seek_read(dst, offset)
        }
    }

    /// Reads up to `len` bytes starting at `offset`, capped by `budget`.
    pub fn read_window(&self, offset: u64, len: usize, budget: &IoBudget) -> io::Result<Vec<u8>> {
        let _ = WindowSpec::aligned(offset, len, budget)?;
        let mut buf = vec![0u8; len];
        let mut filled = 0usize;
        while filled < len {
            let n = self.read_at(offset + filled as u64, &mut buf[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    }
}

/// Maps console virtual drive prefixes (e.g. `G:\`, `T:\`) to host folders
/// while rejecting any path traversal (`..`) outside the mount root.
#[derive(Default, Debug)]
pub struct VirtualMount {
    drives: HashMap<char, PathBuf>,
}

impl VirtualMount {
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds a drive letter (case-insensitive, e.g. `'G'`) to `root`.
    pub fn mount(&mut self, drive: char, root: PathBuf) {
        self.drives.insert(drive.to_ascii_uppercase(), root);
    }

    /// Resolves a console path like `G:\update\anim.rpf` to a safe host path.
    pub fn resolve(&self, console_path: &str) -> io::Result<PathBuf> {
        let mut trimmed = console_path.trim();
        for pfx in ["\\??\\", "\\?\\", "/??/", "/?/"] {
            if let Some(rest) = trimmed.strip_prefix(pfx) {
                trimmed = rest;
                break;
            }
        }
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' {
            let drive = (bytes[0] as char).to_ascii_uppercase();
            let Some(root) = self.drives.get(&drive) else {
                return Err(Error::new(
                    ErrorKind::NotFound,
                    format!("unmounted console drive {drive}:"),
                ));
            };
            return self.join(root, &trimmed[2..], console_path);
        }
        // `platform:/shaders/v2`: a console device alias, not a drive. The title
        // builds the name at runtime, so the folder is made beside the package
        // drive on first use. A bare `name:` with no separator after the colon
        // (`tcpip:`) is a device the title compares, not a path.
        if let Some(colon) = trimmed.find(':') {
            let (name, tail) = (&trimmed[..colon], &trimmed[colon + 1..]);
            let named = name.len() >= 2
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
            if named && (tail.starts_with('\\') || tail.starts_with('/')) {
                let base = self
                    .drives
                    .get(&'G')
                    .or_else(|| self.drives.values().next())
                    .ok_or_else(|| {
                        Error::new(ErrorKind::NotFound, format!("no mount for {name}:"))
                    })?;
                let root = base.join(name);
                let _ = std::fs::create_dir_all(&root);
                return self.join(&root, tail, console_path);
            }
        }
        Err(Error::new(
            ErrorKind::InvalidInput,
            format!("console path lacks drive prefix: {console_path}"),
        ))
    }

    /// `tail` under `root`, with the host's case-insensitive lookup, refusing
    /// anything that would leave the mount.
    fn join(&self, root: &Path, tail: &str, console_path: &str) -> io::Result<PathBuf> {
        let rest = tail.trim_start_matches(['\\', '/']);
        let normalized = rest.replace('\\', "/");
        let mut out = root.to_path_buf();
        for comp in Path::new(&normalized).components() {
            match comp {
                Component::Normal(seg) => {
                    let candidate = out.join(seg);
                    if candidate.exists() {
                        out = candidate;
                    } else if let Some(seg_str) = seg.to_str()
                        && let Ok(rd) = std::fs::read_dir(&out)
                    {
                        let mut matched = None;
                        for ent in rd.flatten() {
                            if let Some(name) = ent.file_name().to_str()
                                && name.eq_ignore_ascii_case(seg_str)
                            {
                                matched = Some(ent.path());
                                break;
                            }
                        }
                        out = matched.unwrap_or(candidate);
                    } else {
                        out = candidate;
                    }
                }
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(Error::new(
                        ErrorKind::PermissionDenied,
                        format!("path traversal rejected in console path: {console_path}"),
                    ));
                }
            }
        }
        Ok(out)
    }
}

/// Handle-based table of open [`StreamFile`] instances bounded by [`IoBudget`].
pub struct FileTable {
    budget: IoBudget,
    next_handle: u64,
    files: HashMap<u64, StreamFile>,
}

impl FileTable {
    pub fn new(budget: IoBudget) -> Self {
        Self {
            budget,
            next_handle: 1,
            files: HashMap::new(),
        }
    }

    pub fn open_count(&self) -> usize {
        self.files.len()
    }

    pub fn open(&mut self, path: &Path) -> io::Result<u64> {
        if self.files.len() >= self.budget.max_open_files {
            return Err(Error::new(
                ErrorKind::Other,
                format!(
                    "open file limit reached ({})",
                    self.budget.max_open_files
                ),
            ));
        }
        let stream = StreamFile::open(path)?;
        let handle = self.next_handle;
        self.next_handle = self
            .next_handle
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorKind::Other, "file handle space exhausted"))?;
        self.files.insert(handle, stream);
        Ok(handle)
    }

    pub fn file_size(&self, handle: u64) -> io::Result<u64> {
        self.files
            .get(&handle)
            .map(StreamFile::len)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, format!("invalid file handle {handle}")))
    }

    pub fn read_at(&self, handle: u64, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        let file = self
            .files
            .get(&handle)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, format!("invalid file handle {handle}")))?;
        file.read_at(offset, dst)
    }

    pub fn close(&mut self, handle: u64) -> bool {
        self.files.remove(&handle).is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::PathBuf;

    use super::{FileTable, IoBudget, PAGE_SIZE, StreamFile, VirtualMount, WindowSpec};

    #[test]
    fn window_spec_aligns_to_4k_and_rejects_oversized_reads() {
        let budget = IoBudget::fixture();
        let spec = WindowSpec::aligned(5000, 200, &budget).unwrap();
        assert_eq!(spec.aligned_offset, PAGE_SIZE);
        assert_eq!(spec.prefix_skip, 5000 - PAGE_SIZE as usize);
        assert_eq!(spec.aligned_len, PAGE_SIZE as usize);
        assert!(WindowSpec::aligned(0, budget.max_window_bytes + 1, &budget).is_err());
        assert!(WindowSpec::aligned(0, 0, &budget).is_err());
    }

    #[test]
    fn stream_file_reads_positioned_slices_on_demand() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        let payload: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
        tmp.write_all(&payload).unwrap();
        tmp.flush().unwrap();

        let stream = StreamFile::open(tmp.path()).unwrap();
        assert_eq!(stream.len(), 8192);

        let mut buf = [0u8; 64];
        let n = stream.read_at(4096 + 17, &mut buf).unwrap();
        assert_eq!(n, 64);
        assert_eq!(&buf[..], &payload[4113..4177]);

        let win = stream.read_window(8150, 100, &IoBudget::fixture()).unwrap();
        assert_eq!(win.len(), 42);
        assert_eq!(&win[..], &payload[8150..8192]);
    }

    #[test]
    fn virtual_mount_rewrites_xbox_paths_and_blocks_traversal() {
        let mut mount = VirtualMount::new();
        mount.mount('g', PathBuf::from("/data/victory/content"));
        let resolved = mount.resolve(r"G:\update\x64\anim.rpf").unwrap();
        assert_eq!(resolved, PathBuf::from("/data/victory/content/update/x64/anim.rpf"));

        assert!(mount.resolve(r"G:\..\..\etc\passwd").is_err());
        assert!(mount.resolve(r"Z:\missing.bin").is_err());
    }

    #[test]
    fn file_table_enforces_open_limit_and_closes_cleanly() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.write_all(b"hello-vixemu").unwrap();
        tmp.flush().unwrap();

        let budget = IoBudget {
            max_window_bytes: 4096,
            max_open_files: 1,
        };
        let mut table = FileTable::new(budget);
        let h1 = table.open(tmp.path()).unwrap();
        assert_eq!(table.open_count(), 1);
        assert!(table.open(tmp.path()).is_err());

        let mut out = [0u8; 6];
        assert_eq!(table.read_at(h1, 6, &mut out).unwrap(), 6);
        assert_eq!(&out, b"vixemu");
        assert!(table.close(h1));
        assert_eq!(table.open_count(), 0);
    }
}
