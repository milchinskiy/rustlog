use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    num::{NonZeroU64, NonZeroUsize},
    path::{Path, PathBuf},
};

/// Persistent size-based rotation in a single-owner directory and prefix.
///
/// Managed paths are regular files named `<prefix>-<20 decimal digits>.log`.
/// Startup opens the highest sequence for reading and appending, initializes
/// its size from disk, and applies retention across runs. Other entries, including symlinks,
/// are ignored. Reserve all names in this namespace for Rustlog. Use only
/// one live writer per namespace across all threads and processes, and avoid
/// replacing managed files or the directory while it is open.
///
/// Rotation creates the next sequence exclusively. A failed open leaves the
/// previous file active. If the last record is incomplete, the next write
/// starts a new file. An oversized record can exceed the limit in an empty
/// file. Retention includes the active file. A deletion error prevents
/// further writes until pruning succeeds.
#[derive(Clone, Debug)]
pub struct RollingFile {
    directory: PathBuf,
    prefix: String,
    max_bytes: NonZeroU64,
    retain: NonZeroUsize,
}

impl RollingFile {
    /// Configures size and retention limits with the prefix `rustlog`.
    /// Building the destination creates missing directories, including
    /// parents. A symlink cannot be used as the final directory.
    /// Relative paths are resolved when the destination is built.
    #[must_use]
    pub fn new(directory: impl Into<PathBuf>, max_bytes: NonZeroU64, retain: NonZeroUsize) -> Self {
        Self {
            directory: directory.into(),
            prefix: "rustlog".into(),
            max_bytes,
            retain,
        }
    }

    /// Sets the file prefix. It must be 1 to 64 ASCII letters, digits,
    /// underscores or hyphens, starting with a letter or digit. Use a
    /// distinct prefix per owner, accounting for filesystem case rules.
    ///
    /// # Errors
    ///
    /// Returns `InvalidInput` for an invalid prefix.
    pub fn prefix(mut self, prefix: impl Into<String>) -> io::Result<Self> {
        let prefix = prefix.into();
        if prefix.len() > 64
            || !prefix
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !prefix
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid rolling prefix",
            ));
        }
        self.prefix = prefix;
        Ok(self)
    }

    fn path(&self, sequence: u64) -> PathBuf {
        self.directory
            .join(format!("{}-{sequence:020}.log", self.prefix))
    }

    fn sequence(&self, name: &str) -> Option<u64> {
        let digits = name
            .strip_prefix(&self.prefix)?
            .strip_prefix('-')?
            .strip_suffix(".log")?;
        if digits.len() == 20 && digits.bytes().all(|byte| byte.is_ascii_digit()) {
            digits.parse().ok()
        } else {
            None
        }
    }

    pub(crate) fn open(mut self) -> io::Result<RollingWriter> {
        // Rotation and retention must keep using the original directory even
        // if the application changes its process-wide working directory.
        let absolute = std::path::absolute(&self.directory)
            .map_err(|error| context(&self.directory, "resolving", error))?;
        self.directory = absolute.components().collect();
        let directory = &self.directory;
        fs::create_dir_all(directory).map_err(|error| context(directory, "creating", error))?;
        if !fs::symlink_metadata(directory)
            .map_err(|error| context(directory, "inspecting", error))?
            .is_dir()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "rolling path is not a directory",
            ));
        }
        let mut sequences = Vec::new();
        for entry in
            fs::read_dir(directory).map_err(|error| context(directory, "listing", error))?
        {
            let entry = entry.map_err(|error| context(directory, "reading entry in", error))?;
            if let Some(sequence) = entry
                .file_name()
                .to_str()
                .and_then(|name| self.sequence(name))
                && entry
                    .file_type()
                    .map_err(|error| context(&entry.path(), "inspecting", error))?
                    .is_file()
            {
                sequences.push(sequence);
            }
        }
        sequences.sort_unstable();
        let (sequence, current, written, incomplete) = if let Some(sequence) = sequences.pop() {
            let path = self.path(sequence);
            let resume = || -> io::Result<_> {
                let mut file = OpenOptions::new().read(true).append(true).open(&path)?;
                let written = file.metadata()?.len();
                let mut incomplete = false;
                if written > 0 {
                    file.seek(SeekFrom::End(-1))?;
                    let mut last = [0];
                    file.read_exact(&mut last)?;
                    incomplete = last[0] != b'\n';
                }
                Ok((sequence, file, written, incomplete))
            };
            resume().map_err(|error| context(&path, "resuming", error))?
        } else {
            (0, create(&self.path(0))?, 0, false)
        };
        let mut writer = RollingWriter {
            options: self,
            current,
            sequence,
            oldest: sequences.into(),
            written,
            incomplete,
        };
        writer.prune()?;
        Ok(writer)
    }
}

pub(crate) struct RollingWriter {
    options: RollingFile,
    current: File,
    sequence: u64,
    oldest: VecDeque<u64>,
    written: u64,
    incomplete: bool,
}

fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .append(true)
        .create_new(true)
        .open(path)
        .map_err(|error| context(path, "creating", error))
}

fn context(path: &Path, operation: &str, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("{operation} {}: {error}", path.display()),
    )
}

impl RollingWriter {
    fn prune(&mut self) -> io::Result<()> {
        while self.oldest.len() >= self.options.retain.get() {
            let path = self.options.path(self.oldest[0]);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() => {}
                Ok(_) => {
                    return Err(context(
                        &path,
                        "pruning",
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "managed file replaced with an unexpected entry",
                        ),
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    self.oldest.pop_front();
                    continue;
                }
                Err(error) => return Err(context(&path, "inspecting", error)),
            }
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(context(&path, "removing", error)),
            }
            self.oldest.pop_front();
        }
        Ok(())
    }

    pub(crate) fn write_record(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        self.prune()?;
        if self.incomplete
            || (self.written > 0
                && self.written.saturating_add(bytes.len() as u64) > self.options.max_bytes.get())
        {
            let next = self
                .sequence
                .checked_add(1)
                .ok_or_else(|| io::Error::other("rolling sequence exhausted"))?;
            self.current.flush()?;
            self.current = create(&self.options.path(next))?;
            self.oldest.push_back(self.sequence);
            self.sequence = next;
            self.written = 0;
            self.incomplete = false;
            self.prune()?;
        }
        while !bytes.is_empty() {
            match self.current.write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => {
                    self.written = self.written.saturating_add(count as u64);
                    self.incomplete = true;
                    bytes = &bytes[count..];
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        self.incomplete = false;
        Ok(())
    }

    pub(crate) fn flush(&mut self) -> io::Result<()> {
        self.current.flush()
    }
}
