//! Compressed copies of the files that app packages bring for their windows.
//!
//! Some are large: WordCraft's program is 133 MB of WebAssembly and a quarter
//! of that compressed, on its way through a home's uplink. A version's files
//! never change, so each is compressed once, by one thread at the lowest
//! priority, and kept in
//! `<data_dir>/packages/compressed/<app id>/<version>-<revision>/`. Until its
//! copy is there a file goes out as it is.
//!
//! The brotli copies are made when a version is installed (and when RAST
//! starts, where some are missing); gzip, for pages opened over plain HTTP, when
//! a browser first asks for it. A copy is read back and compared before it
//! gets its name: browsers keep what they are given for a year.

use std::{
    collections::{BTreeSet, VecDeque},
    fs,
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Instant, UNIX_EPOCH},
};

use axum::http::HeaderMap;
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use sha2::{Digest, Sha256};

use super::App;
use crate::{
    config::Config,
    encoding::{accepted, Encoding},
};

/// Smaller files gain nothing.
const WORTH_IT: u64 = 1024;
/// A file from this size on is compressed at a quick level: the best ones
/// take minutes for the last few percent.
const LARGE: u64 = 8 * 1024 * 1024;
/// Most files of one window that are compressed ahead.
const MOST_FILES: usize = 4000;
/// What one read takes.
const CHUNK: usize = 128 * 1024;

/// Makes and finds the copies.
#[derive(Default)]
pub(crate) struct Copies {
    queue: Mutex<Queue>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    /// Every copy asked for since RAST started, also one that could not be
    /// made: it is not tried again and again.
    asked: BTreeSet<PathBuf>,
    working: bool,
}

#[derive(Debug)]
struct Job {
    file: PathBuf,
    copy: PathBuf,
    form: Encoding,
}

/// All copies.
fn all_copies(cfg: &Config) -> PathBuf {
    cfg.packages_dir().join("compressed")
}

/// An app version's copies.
fn copies_of(cfg: &Config, app: &App) -> PathBuf {
    all_copies(cfg)
        .join(&app.app_id)
        .join(format!("{}-{}", app.version, app.revision))
}

/// Text and WebAssembly. Pictures, films and web fonts are compressed already.
fn compressible(file: &Path) -> bool {
    let kind = file.extension().and_then(|kind| kind.to_str());
    kind.is_some_and(|kind| {
        matches!(
            kind.to_ascii_lowercase().as_str(),
            "js" | "mjs"
                | "css"
                | "html"
                | "htm"
                | "wasm"
                | "json"
                | "map"
                | "svg"
                | "txt"
                | "md"
                | "ttf"
                | "otf"
        )
    })
}

/// The copy's name without its form: the file it is of, as it is now.
fn copy_name(file: &Path, meta: &fs::Metadata) -> String {
    let changed = meta
        .modified()
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_nanos());
    let mut hash = Sha256::new();
    hash.update(file.as_os_str().as_encoded_bytes());
    hash.update(format!("\0{}\0{changed}", meta.len()));
    hex::encode(&hash.finalize()[..16])
}

impl Copies {
    /// `file` in the smallest form that a browser with these `headers` takes,
    /// and its size, if that copy is there. One that is not is made for
    /// whoever asks next.
    pub(super) async fn open(
        self: &Arc<Self>,
        cfg: &Config,
        app: &App,
        file: &Path,
        meta: &fs::Metadata,
        headers: &HeaderMap,
    ) -> Option<(Encoding, tokio::fs::File, u64)> {
        if !compressible(file) || meta.len() < WORTH_IT {
            return None;
        }
        let folder = copies_of(cfg, app);
        let name = copy_name(file, meta);
        for (turn, form) in accepted(headers).into_iter().enumerate() {
            let copy = folder.join(format!("{name}.{}", form.extension()));
            match tokio::fs::File::open(&copy).await {
                Ok(opened) => {
                    let size = opened.metadata().await.ok()?.len();
                    // An empty one: this file does not get smaller.
                    if size > 0 {
                        return Some((form, opened, size));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound && turn == 0 => {
                    let file = file.to_path_buf();
                    self.ask(Job { file, copy, form });
                }
                Err(_) => {}
            }
        }
        None
    }

    /// Make what is missing of the brotli copies for `apps`, and remove the
    /// copies of versions that are not among them. Reads folders: not for an
    /// async thread.
    pub(super) fn prepare(self: &Arc<Self>, cfg: &Config, apps: &[Arc<App>]) {
        let keep: BTreeSet<PathBuf> = apps.iter().map(|app| copies_of(cfg, app)).collect();
        self.remove_others(&all_copies(cfg), &keep);
        for app in apps {
            let entry = Path::new(&app.spec.window.entry);
            let window = app.root.join(entry.parent().unwrap_or(Path::new("")));
            // The names the pages' requests come to (`proxy::files`).
            let Ok(window) = fs::canonicalize(window) else {
                continue;
            };
            let mut files: Vec<(u64, PathBuf, fs::Metadata)> = walkdir::WalkDir::new(window)
                .into_iter()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_file() && compressible(entry.path()))
                .filter_map(|entry| Some((entry.metadata().ok()?, entry.into_path())))
                .filter(|(meta, _)| meta.len() >= WORTH_IT)
                .take(MOST_FILES)
                .map(|(meta, path)| (meta.len(), path, meta))
                .collect();
            // Small ones first: most of a window is there soon.
            files.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
            for (_, file, meta) in files {
                let form = Encoding::Brotli;
                let name = format!("{}.{}", copy_name(&file, &meta), form.extension());
                let copy = copies_of(cfg, app).join(name);
                if !copy.exists() {
                    self.ask(Job { file, copy, form });
                }
            }
        }
    }

    fn remove_others(&self, all: &Path, keep: &BTreeSet<PathBuf>) {
        let folders = |of: &Path| -> Vec<PathBuf> {
            let entries = fs::read_dir(of).into_iter().flatten().flatten();
            entries.map(|entry| entry.path()).collect()
        };
        for app in folders(all) {
            for version in folders(&app) {
                if !keep.contains(&version) {
                    let _ = fs::remove_dir_all(&version);
                    continue;
                }
                // Left by a RAST that stopped in the middle of one.
                let own = part_ending();
                for file in folders(&version) {
                    let name = file.file_name().and_then(|name| name.to_str());
                    if name.is_some_and(|name| name.ends_with(".part") && !name.ends_with(&own)) {
                        let _ = fs::remove_file(&file);
                    }
                }
            }
            // Only an empty one goes.
            let _ = fs::remove_dir(&app);
        }
        let mut queue = self.lock();
        let kept = |copy: &Path| copy.parent().is_some_and(|folder| keep.contains(folder));
        queue.asked.retain(|copy| kept(copy));
        queue.jobs.retain(|job| kept(&job.copy));
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ask(self: &Arc<Self>, job: Job) {
        let mut queue = self.lock();
        if !queue.asked.insert(job.copy.clone()) {
            return;
        }
        queue.jobs.push_back(job);
        if !queue.working {
            let copies = self.clone();
            let thread = std::thread::Builder::new().name("rast-compress".into());
            queue.working = thread.spawn(move || copies.work()).is_ok();
        }
    }

    /// The thread: one file after the other until none waits.
    fn work(&self) {
        give_way();
        loop {
            let job = {
                let mut queue = self.lock();
                let Some(job) = queue.jobs.pop_front() else {
                    queue.working = false;
                    return;
                };
                job
            };
            let begun = Instant::now();
            match make(&job) {
                Ok(()) => tracing::debug!(
                    file = %job.file.display(),
                    form = job.form.token(),
                    took_ms = begun.elapsed().as_millis() as u64,
                    "an app's file is compressed"
                ),
                Err(error) => tracing::warn!(
                    file = %job.file.display(),
                    %error,
                    "cannot compress an app's file; it goes out as it is"
                ),
            }
        }
    }
}

/// This thread gets the processor's time that nobody else wants.
fn give_way() {
    #[cfg(target_os = "linux")]
    // SAFETY: setpriority changes this thread's own priority and no memory.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
    }
}

/// How the names of this process's unfinished copies end.
fn part_ending() -> String {
    format!(".{}.part", std::process::id())
}

/// Make one copy: whole and checked under its name, or not at all. For a file
/// that does not get smaller it is empty.
fn make(job: &Job) -> io::Result<()> {
    if let Some(folder) = job.copy.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut part = job.copy.clone().into_os_string();
    part.push(part_ending());
    let part = PathBuf::from(part);
    let made = compress(&job.file, &part, job.form)
        .and_then(|()| match is_copy_of(&job.file, &part, job.form)? {
            true => Ok(()),
            false => Err(io::Error::other("the copy reads differently")),
        })
        .and_then(|()| {
            if fs::metadata(&part)?.len() >= fs::metadata(&job.file)?.len() {
                fs::File::create(&part)?;
            }
            fs::rename(&part, &job.copy)
        });
    if made.is_err() {
        let _ = fs::remove_file(&part);
    }
    made
}

fn compress(file: &Path, to: &Path, form: Encoding) -> io::Result<()> {
    let from = fs::File::open(file)?;
    let size = from.metadata()?.len();
    let mut from = BufReader::with_capacity(CHUNK, from);
    let to = BufWriter::with_capacity(CHUNK, fs::File::create(to)?);
    match form {
        Encoding::Brotli => {
            let quality = if size >= LARGE { 5 } else { 9 };
            let mut out = brotli::CompressorWriter::new(to, CHUNK, quality, 22);
            io::copy(&mut from, &mut out)?;
            out.into_inner().flush()
        }
        Encoding::Gzip => {
            let mut out = GzEncoder::new(to, Compression::new(6));
            io::copy(&mut from, &mut out)?;
            out.finish()?.flush()
        }
    }
}

/// Whether `copy` in `form` reads as `file` does, from start to end.
fn is_copy_of(file: &Path, copy: &Path, form: Encoding) -> io::Result<bool> {
    let copy = BufReader::with_capacity(CHUNK, fs::File::open(copy)?);
    let mut back: Box<dyn Read> = match form {
        Encoding::Brotli => Box::new(brotli::Decompressor::new(copy, CHUNK)),
        Encoding::Gzip => Box::new(GzDecoder::new(copy)),
    };
    let mut file = fs::File::open(file)?;
    let (mut wanted, mut got) = (vec![0; CHUNK], vec![0; CHUNK]);
    loop {
        let read = file.read(&mut wanted)?;
        if read == 0 {
            return Ok(back.read(&mut got[..1])? == 0);
        }
        match back.read_exact(&mut got[..read]) {
            Ok(()) if wanted[..read] == got[..read] => {}
            Ok(()) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::http::header;
    use serde_json::json;
    use tokio::io::AsyncReadExt;

    use super::*;
    use crate::config::FileConfig;

    struct Rig {
        dir: tempfile::TempDir,
        cfg: Config,
        copies: Arc<Copies>,
    }

    impl Rig {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let file = FileConfig {
                data_dir: Some(dir.path().join("data")),
                storage_dir: Some(dir.path().join("storage")),
                ..Default::default()
            };
            let cfg = Config::from_parts(None, file, |_| None).unwrap();
            let copies = Arc::new(Copies::default());
            Self { dir, cfg, copies }
        }

        /// An installed version whose window is `ui/`.
        fn app(&self, version: &str) -> Arc<App> {
            let window = json!({"id": "probe", "window": {"entry": "ui/app.js", "sdk": 1}});
            let root = fs::canonicalize(self.dir.path()).unwrap().join(version);
            fs::create_dir_all(root.join("ui")).unwrap();
            let helper = crate::terminal::TerminalClient::new("/nonexistent");
            let spec = serde_json::from_value(window).unwrap();
            let mut app = App::blank("probe", "probe-pkg", spec, PathBuf::new(), helper);
            app.version = version.into();
            app.root = root;
            Arc::new(app)
        }

        async fn open(&self, app: &App, name: &str, takes: &str) -> Option<(Encoding, Vec<u8>)> {
            let mut headers = HeaderMap::new();
            headers.insert(header::ACCEPT_ENCODING, takes.parse().unwrap());
            let file = app.root.join("ui").join(name);
            let meta = fs::metadata(&file).unwrap();
            let found = self.copies.open(&self.cfg, app, &file, &meta, &headers);
            let (form, mut copy, size) = found.await?;
            let mut bytes = Vec::new();
            copy.read_to_end(&mut bytes).await.unwrap();
            assert_eq!(bytes.len() as u64, size);
            Some((form, bytes))
        }

        /// Until no copy is waiting or being made.
        async fn made(&self) {
            for _ in 0..500 {
                if !self.copies.lock().working {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("still compressing");
        }

        fn kept(&self) -> usize {
            let files = walkdir::WalkDir::new(all_copies(&self.cfg)).into_iter();
            let files = files.filter_map(Result::ok);
            files.filter(|entry| entry.file_type().is_file()).count()
        }
    }

    fn code() -> Vec<u8> {
        let line = |n: usize| format!("export function part{n}(a) {{ return a + {n}; }}\n");
        (0..4000).flat_map(|n| line(n).into_bytes()).collect()
    }

    #[tokio::test]
    async fn a_windows_files_are_compressed_ahead() {
        let rig = Rig::new();
        let app = rig.app("1.0.0");
        fs::write(app.root.join("ui/app.js"), code()).unwrap();
        fs::write(app.root.join("ui/small.js"), "export default 1;").unwrap();
        fs::write(app.root.join("ui/photo.png"), code()).unwrap();
        // Beside the window: no page asks for it.
        fs::write(app.root.join("server.js"), code()).unwrap();
        rig.copies.prepare(&rig.cfg, std::slice::from_ref(&app));
        rig.made().await;
        assert_eq!(rig.kept(), 1);

        let (form, bytes) = rig.open(&app, "app.js", "gzip, br").await.unwrap();
        assert_eq!(form, Encoding::Brotli);
        assert!(bytes.len() * 5 < code().len());
        let mut back = Vec::new();
        let mut reader = brotli::Decompressor::new(&bytes[..], CHUNK);
        reader.read_to_end(&mut back).unwrap();
        assert_eq!(back, code());
        assert!(rig.open(&app, "small.js", "gzip, br").await.is_none());
        assert!(rig.open(&app, "photo.png", "gzip, br").await.is_none());
        assert!(rig.open(&app, "app.js", "identity").await.is_none());
    }

    #[tokio::test]
    async fn gzip_is_made_when_a_browser_first_asks_for_it() {
        let rig = Rig::new();
        let app = rig.app("1.0.0");
        fs::write(app.root.join("ui/app.js"), code()).unwrap();
        assert!(rig.open(&app, "app.js", "gzip").await.is_none(), "not yet");
        rig.made().await;
        let (form, bytes) = rig.open(&app, "app.js", "gzip").await.unwrap();
        assert_eq!(form, Encoding::Gzip);
        let mut back = Vec::new();
        GzDecoder::new(&bytes[..]).read_to_end(&mut back).unwrap();
        assert_eq!(back, code());
        // Who takes brotli too gets this one until that copy is made.
        assert_eq!(
            rig.open(&app, "app.js", "gzip, br").await.unwrap().0,
            Encoding::Gzip
        );
        rig.made().await;
        assert_eq!(
            rig.open(&app, "app.js", "gzip, br").await.unwrap().0,
            Encoding::Brotli
        );
    }

    #[tokio::test]
    async fn a_file_that_does_not_get_smaller_goes_out_as_it_is() {
        use rand::RngCore;
        let rig = Rig::new();
        let app = rig.app("1.0.0");
        let mut noise = vec![0; 9000];
        rand::rng().fill_bytes(&mut noise);
        fs::write(app.root.join("ui/noise.wasm"), &noise).unwrap();
        rig.copies.prepare(&rig.cfg, std::slice::from_ref(&app));
        rig.made().await;
        assert_eq!(rig.kept(), 1, "an empty copy says so");
        assert!(rig.open(&app, "noise.wasm", "br").await.is_none());
        assert!(!rig.copies.lock().working, "and it is not tried again");
    }

    #[tokio::test]
    async fn the_copies_of_a_version_leave_with_it() {
        let rig = Rig::new();
        let (old, new) = (rig.app("1.0.0"), rig.app("1.1.0"));
        for app in [&old, &new] {
            fs::write(app.root.join("ui/app.js"), code()).unwrap();
        }
        rig.copies.prepare(&rig.cfg, std::slice::from_ref(&old));
        rig.made().await;
        // An update; and what a RAST that was killed left behind.
        let left = copies_of(&rig.cfg, &new);
        fs::create_dir_all(&left).unwrap();
        fs::write(left.join("0123.br.1.part"), "half of it").unwrap();
        rig.copies.prepare(&rig.cfg, std::slice::from_ref(&new));
        rig.made().await;
        assert_eq!(rig.kept(), 1);
        assert!(!copies_of(&rig.cfg, &old).exists());
        assert!(rig.open(&new, "app.js", "br").await.is_some());
        // Back to the earlier version: its copies are made again.
        rig.copies.prepare(&rig.cfg, std::slice::from_ref(&old));
        rig.made().await;
        assert!(rig.open(&old, "app.js", "br").await.is_some());
        // Uninstalled: nothing stays.
        rig.copies.prepare(&rig.cfg, &[]);
        assert_eq!(rig.kept(), 0);
    }

    #[test]
    fn a_damaged_copy_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.js");
        fs::write(&file, code()).unwrap();
        for form in [Encoding::Brotli, Encoding::Gzip] {
            let copy = dir.path().join(form.extension());
            compress(&file, &copy, form).unwrap();
            assert!(is_copy_of(&file, &copy, form).unwrap());
            // Cut short, as by a full disk.
            let whole = fs::read(&copy).unwrap();
            fs::write(&copy, &whole[..whole.len() / 2]).unwrap();
            assert!(!is_copy_of(&file, &copy, form).unwrap_or(false));
            // Of another file.
            fs::write(&copy, &whole).unwrap();
            let other = dir.path().join("b.js");
            fs::write(&other, [&code()[..], b"//"].concat()).unwrap();
            assert!(!is_copy_of(&other, &copy, form).unwrap());
        }
    }
}
