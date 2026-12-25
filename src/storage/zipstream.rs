//! Folder and multi-item downloads as one zip archive, written while it is
//! sent.
//!
//! [`plan_blocking`] walks the selection first (without following symbolic
//! links, skipping RAST's temporary files and anything that is not a regular
//! file or folder), so permission and "not found" errors still become normal
//! JSON answers. [`write_zip`] then streams the archive through a
//! non-seekable writer: entries use data descriptors, so nothing is buffered
//! on disk and memory stays bounded by the copy buffer.
//!
//! Every file is checked again just before it is opened (no symbolic link on
//! the way, same storage root) and opened with `O_NOFOLLOW`; a file that
//! disappeared in between is left out, and a file that grew is cut at the
//! size it had when the download started.

use std::{
    collections::HashSet,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use zip::{
    write::{SimpleFileOptions, ZipWriter},
    CompressionMethod,
};

use crate::{
    error::{AppError, AppResult},
    storage::{ops, safe_path, TEMP_PREFIX},
};

/// Most entries (files and folders) one download may hold.
pub const MAX_ARCHIVE_ENTRIES: usize = 200_000;

/// One selected item: its name at the top of the archive, where it is on
/// disk, and the canonical storage root it was resolved against.
#[derive(Debug, Clone)]
pub struct ArchiveSource {
    pub name: String,
    pub physical: PathBuf,
    pub root: PathBuf,
}

/// One entry of the archive.
#[derive(Debug, Clone)]
pub struct ArchiveItem {
    /// Path inside the archive (`/`-separated, folders end without `/`).
    pub zip_name: String,
    pub physical: PathBuf,
    pub root: Arc<Path>,
    pub is_dir: bool,
    pub len: u64,
}

/// Everything the archive will hold, decided before the first byte is sent.
#[derive(Debug, Clone, Default)]
pub struct ArchivePlan {
    pub items: Vec<ArchiveItem>,
    pub files: u64,
    pub bytes: u64,
}

/// Give every top-level name a unique spelling (`a`, `a (2)`, …), keeping the
/// extension where there is one, so two selected items never merge.
pub fn unique_names(names: &[String]) -> Vec<String> {
    let mut taken: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let mut candidate = name.clone();
        let mut n = 2;
        while taken.contains(&candidate.to_lowercase()) {
            candidate = numbered(name, n);
            n += 1;
        }
        taken.insert(candidate.to_lowercase());
        out.push(candidate);
    }
    out
}

fn numbered(name: &str, n: usize) -> String {
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{} ({n}){}", &name[..dot], &name[dot..]),
        _ => format!("{name} ({n})"),
    }
}

/// The download's file name: `<folder>.zip` for one folder, `<parent>.zip`
/// for a selection from one folder, else `files.zip`.
pub fn archive_file_name(single_name: Option<&str>, parent_name: Option<&str>) -> String {
    let base = single_name
        .or(parent_name)
        .filter(|name| !name.is_empty())
        .unwrap_or("files");
    format!("{base}.zip")
}

fn skipped_name(name: &str) -> bool {
    name.starts_with(TEMP_PREFIX)
}

/// Walk the selection. Blocking; run it on `spawn_blocking`.
pub fn plan_blocking(sources: &[ArchiveSource]) -> AppResult<ArchivePlan> {
    let mut plan = ArchivePlan::default();
    let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();
    let names = unique_names(&names);
    for (source, top) in sources.iter().zip(names) {
        let root: Arc<Path> = Arc::from(source.root.as_path());
        let meta = std::fs::symlink_metadata(&source.physical)?;
        if meta.file_type().is_symlink() {
            return Err(AppError::Forbidden("symbolic links are not supported"));
        }
        if meta.is_file() {
            push(
                &mut plan,
                ArchiveItem {
                    zip_name: top,
                    physical: source.physical.clone(),
                    root,
                    is_dir: false,
                    len: meta.len(),
                },
            )?;
            continue;
        }
        if !meta.is_dir() {
            return Err(AppError::bad_request(
                "only files and folders can be downloaded",
            ));
        }
        push(
            &mut plan,
            ArchiveItem {
                zip_name: top.clone(),
                physical: source.physical.clone(),
                root: root.clone(),
                is_dir: true,
                len: 0,
            },
        )?;
        let walker = walkdir::WalkDir::new(&source.physical)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|entry| {
                !entry.file_type().is_symlink()
                    && !entry.file_name().to_str().is_some_and(skipped_name)
            });
        for entry in walker {
            let entry = match entry {
                Ok(entry) => entry,
                // An unreadable sub-folder is left out rather than failing
                // the whole download.
                Err(error) => {
                    tracing::debug!(error = %error, "zip download: skipping an entry");
                    continue;
                }
            };
            if entry.depth() == 0 {
                continue;
            }
            let file_type = entry.file_type();
            if !file_type.is_dir() && !file_type.is_file() {
                continue;
            }
            let Ok(relative) = entry.path().strip_prefix(&source.physical) else {
                continue;
            };
            let mut zip_name = top.clone();
            let mut valid = true;
            for part in relative.components() {
                match part.as_os_str().to_str() {
                    Some(text) => {
                        zip_name.push('/');
                        zip_name.push_str(text);
                    }
                    // Names that are not UTF-8 cannot be written portably.
                    None => valid = false,
                }
            }
            if !valid {
                continue;
            }
            let len = if file_type.is_file() {
                entry.metadata().map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };
            push(
                &mut plan,
                ArchiveItem {
                    zip_name,
                    physical: entry.path().to_path_buf(),
                    root: root.clone(),
                    is_dir: file_type.is_dir(),
                    len,
                },
            )?;
        }
    }
    Ok(plan)
}

fn push(plan: &mut ArchivePlan, item: ArchiveItem) -> AppResult<()> {
    if !item.is_dir {
        plan.files += 1;
        plan.bytes = plan.bytes.saturating_add(item.len);
    }
    plan.items.push(item);
    if plan.items.len() > MAX_ARCHIVE_ENTRIES {
        return Err(AppError::bad_request(
            "too many files for one download; pick fewer folders",
        ));
    }
    Ok(())
}

/// Files that are already compressed are stored as they are: deflating them
/// again costs CPU and gains nothing.
fn compression_for(name: &str) -> CompressionMethod {
    match ops::classify_file(name) {
        "images" | "videos" | "audio" | "archives" => CompressionMethod::Stored,
        _ => {
            let lower = name.to_ascii_lowercase();
            let packed = [
                ".docx", ".xlsx", ".pptx", ".odt", ".ods", ".odp", ".epub", ".jar", ".apk",
            ];
            if packed.iter().any(|ext| lower.ends_with(ext)) {
                CompressionMethod::Stored
            } else {
                CompressionMethod::Deflated
            }
        }
    }
}

fn zip_error(error: zip::result::ZipError) -> io::Error {
    match error {
        zip::result::ZipError::Io(io) => io,
        other => io::Error::other(other.to_string()),
    }
}

/// Write `plan` as a zip archive to `out`. Blocking. `cancelled` is polled
/// between files and while copying, so a download the browser abandoned
/// stops reading the disk (the writer also fails once nobody reads it).
pub fn write_zip<W: Write>(
    plan: &ArchivePlan,
    out: W,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<()> {
    write_zip_counted(plan, out, cancelled, &AtomicU64::new(0))
}

/// [`write_zip`], adding up in `done` how much of the files it has read.
pub fn write_zip_counted<W: Write>(
    plan: &ArchivePlan,
    out: W,
    cancelled: &dyn Fn() -> bool,
    done: &AtomicU64,
) -> io::Result<()> {
    let mut zip = ZipWriter::new_stream(out);
    let mut buffer = vec![0u8; 64 * 1024];
    for item in &plan.items {
        if cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "download cancelled",
            ));
        }
        if item.is_dir {
            let options = SimpleFileOptions::default().unix_permissions(0o755);
            zip.add_directory(format!("{}/", item.zip_name), options)
                .map_err(zip_error)?;
            continue;
        }
        // Check the path again right before opening it: a folder on the way
        // may have been swapped for a link since the plan was made.
        if safe_path::verify_no_symlinks(&item.root, &item.physical).ok() != Some(true) {
            continue;
        }
        let file = match safe_path::open_read_no_follow(&item.physical) {
            Ok(file) => file,
            Err(error) => {
                tracing::debug!(error = %error, "zip download: file left out");
                continue;
            }
        };
        let options = SimpleFileOptions::default()
            .compression_method(compression_for(&item.zip_name))
            .unix_permissions(0o644)
            .large_file(item.len >= u64::from(u32::MAX));
        zip.start_file(item.zip_name.as_str(), options)
            .map_err(zip_error)?;
        let mut reader = file.take(item.len);
        loop {
            if cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "download cancelled",
                ));
            }
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            zip.write_all(&buffer[..n])?;
            done.fetch_add(n as u64, Ordering::Relaxed);
        }
    }
    zip.finish().map_err(zip_error)?;
    Ok(())
}

/// A blocking writer that hands fixed-size chunks to an async receiver (the
/// HTTP response body). Fails once the receiver is gone.
pub struct ChannelWriter {
    tx: tokio::sync::mpsc::Sender<io::Result<axum::body::Bytes>>,
    buffer: Vec<u8>,
}

const CHUNK: usize = 64 * 1024;

impl ChannelWriter {
    pub fn new(tx: tokio::sync::mpsc::Sender<io::Result<axum::body::Bytes>>) -> Self {
        Self {
            tx,
            buffer: Vec::with_capacity(CHUNK),
        }
    }

    fn send_buffer(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let chunk = std::mem::replace(&mut self.buffer, Vec::with_capacity(CHUNK));
        self.tx
            .blocking_send(Ok(axum::body::Bytes::from(chunk)))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "download closed"))
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() >= CHUNK {
            self.send_buffer()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send_buffer()
    }
}

impl Drop for ChannelWriter {
    fn drop(&mut self) {
        let _ = self.send_buffer();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(root: &Path, name: &str) -> ArchiveSource {
        ArchiveSource {
            name: name.to_string(),
            physical: root.join(name),
            root: root.to_path_buf(),
        }
    }

    fn read_back(bytes: Vec<u8>) -> Vec<(String, Vec<u8>)> {
        let mut archive = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();
        let mut out = Vec::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();
            out.push((entry.name().unwrap().to_string(), data));
        }
        out
    }

    #[test]
    fn unique_names_keep_extensions() {
        let names = vec![
            "a.txt".to_string(),
            "A.txt".to_string(),
            "a.txt".to_string(),
            "docs".to_string(),
            "docs".to_string(),
        ];
        assert_eq!(
            unique_names(&names),
            vec!["a.txt", "A (2).txt", "a (3).txt", "docs", "docs (2)"]
        );
    }

    #[test]
    fn file_name_prefers_the_single_folder() {
        assert_eq!(
            archive_file_name(Some("Photos"), Some("Home")),
            "Photos.zip"
        );
        assert_eq!(archive_file_name(None, Some("Work")), "Work.zip");
        assert_eq!(archive_file_name(None, None), "files.zip");
        assert_eq!(archive_file_name(None, Some("")), "files.zip");
    }

    #[test]
    fn zips_a_folder_tree_without_links_or_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("photos/2026")).unwrap();
        std::fs::write(root.join("photos/a.txt"), b"hello").unwrap();
        std::fs::write(root.join("photos/2026/b.jpg"), vec![7u8; 1000]).unwrap();
        std::fs::write(root.join(format!("photos/{TEMP_PREFIX}x")), b"partial").unwrap();
        std::fs::write(root.join("secret.txt"), b"outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("secret.txt"), root.join("photos/link.txt")).unwrap();
        std::fs::write(root.join("notes.md"), b"# notes").unwrap();

        let plan = plan_blocking(&[source(&root, "photos"), source(&root, "notes.md")]).unwrap();
        assert_eq!(plan.files, 3);
        assert_eq!(plan.bytes, 5 + 1000 + 7);

        let mut out = Vec::new();
        write_zip(&plan, &mut out, &|| false).unwrap();
        let entries = read_back(out);
        let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"photos/"));
        assert!(names.contains(&"photos/2026/"));
        assert!(names.contains(&"photos/a.txt"));
        assert!(names.contains(&"photos/2026/b.jpg"));
        assert!(names.contains(&"notes.md"));
        assert!(!names
            .iter()
            .any(|n| n.contains("link") || n.contains(TEMP_PREFIX)));
        let a = entries.iter().find(|(n, _)| n == "photos/a.txt").unwrap();
        assert_eq!(a.1, b"hello");
    }

    #[test]
    fn a_selected_symlink_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("real.txt"), b"x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("real.txt"), root.join("link.txt")).unwrap();
            assert!(plan_blocking(&[source(&root, "link.txt")]).is_err());
        }
    }

    #[test]
    fn a_file_that_grew_is_cut_at_its_planned_size() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("log.txt"), b"12345").unwrap();
        let plan = plan_blocking(&[source(&root, "log.txt")]).unwrap();
        std::fs::write(root.join("log.txt"), b"1234567890").unwrap();
        let mut out = Vec::new();
        write_zip(&plan, &mut out, &|| false).unwrap();
        assert_eq!(read_back(out)[0].1, b"12345");
    }

    #[test]
    fn cancelling_stops_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.txt"), b"x").unwrap();
        let plan = plan_blocking(&[source(&root, "a.txt")]).unwrap();
        let mut out = Vec::new();
        assert!(write_zip(&plan, &mut out, &|| true).is_err());
    }

    #[test]
    fn channel_writer_sends_everything_and_notices_a_closed_reader() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let handle = std::thread::spawn(move || {
            let mut writer = ChannelWriter::new(tx);
            writer.write_all(&vec![1u8; CHUNK + 10]).unwrap();
            writer.flush().unwrap();
        });
        let mut total = 0;
        while let Some(chunk) = rx.blocking_recv() {
            total += chunk.unwrap().len();
        }
        handle.join().unwrap();
        assert_eq!(total, CHUNK + 10);

        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(rx);
        let mut writer = ChannelWriter::new(tx);
        assert!(writer.write_all(&vec![0u8; CHUNK]).is_err());
    }
}
