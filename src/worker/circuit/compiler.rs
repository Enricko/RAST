//! Compile is independent of a live simulator. Only a reviewed, operator-loaded
//! image gets source, and only an immutable package template is opened as ZIP.
use super::*;
use serde::Serialize;
use std::{collections::HashSet, io::Cursor};
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

pub(super) const MAX_SOURCE: usize = 64 * 1024;
/// The files of a project, as the JSON the compiler reads.
pub(super) const MAX_FILES: usize = 1024 * 1024;
pub(super) const FLASH: usize = 4 * 1024 * 1024;
/// How long a container waits for the next compile.
const WAIT: Duration = Duration::from_secs(10 * 60);
/// Accounts whose last build is kept.
const KEPT: usize = 8;
const MAX_STDERR: usize = 64 * 1024;
const FAILED: &str = "RAST Circuit Studio compilation failed";
const BUSY: &str = "RAST Circuit Studio compiler is busy";
const UNAVAILABLE: &str = "RAST Circuit Studio compiler is not installed";
const SLOW: &str = "RAST Circuit Studio compiler timed out";
const LIMIT: Duration = Duration::from_secs(135);
const IMAGE_PIN: Option<&str> = option_env!("RAST_CIRCUIT_COMPILER_IMAGE");

fn image(pin: Option<&str>) -> Result<&str> {
    pin.filter(|s| s.strip_prefix("sha256:").is_some_and(is_id))
        .ok_or(UNAVAILABLE)
}

impl Board {
    fn target(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::C3 => "c3",
            Self::P4 => "p4",
        }
    }
    fn template_hash(self) -> &'static str {
        match self {
            Self::Classic => "0ab068ab78f38579d1829740a3dbd0a0046b19bd34c839114ab48e164b3cceb6",
            Self::C3 => "31913bd2c43b449e4dbdb030a8221f49405e269aefe734d87ee7f296a4fadff2",
            Self::P4 => "",
        }
    }
    fn lab(self) -> &'static str {
        match self {
            Self::Classic => "ESP32_DevKitC",
            Self::C3 => "ESP32_C3_DevKitC_02",
            Self::P4 => "",
        }
    }
    fn chip(self) -> &'static str {
        match self {
            Self::Classic => "ESP32",
            Self::C3 => "ESP32-C3",
            Self::P4 => "",
        }
    }
    fn dump(self) -> String {
        format!(
            "picsimlab_workspace/mdump_{}_{}.bin",
            self.lab(),
            self.chip()
        )
    }
}

// ESP image header, target chip ID and the XOR checksum over segment data.
// Merging can patch the bootloader SPI settings; those are outside the checksum.
fn valid_image(data: &[u8], chip: u16) -> bool {
    if data.len() < 24
        || data[0] != 0xe9
        || !(1..=16).contains(&data[1])
        || data[12..14] != chip.to_le_bytes()
    {
        return false;
    }
    let mut offset = 24;
    let mut checksum = 0xef;
    for _ in 0..data[1] {
        let Some(header) = data.get(offset..offset + 8) else {
            return false;
        };
        let size = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        offset += 8;
        let Some(segment) = data[offset..].get(..size) else {
            return false;
        };
        for byte in segment {
            checksum ^= *byte;
        }
        offset += size;
    }
    // The checksum itself occupies the last byte of a padded 16-byte block.
    data.get(offset | 15) == Some(&checksum)
}

pub(super) fn valid_flash(board: Board, flash: &[u8]) -> bool {
    let (boot, chip): (usize, u16) = match board {
        Board::Classic => (0x1000, 0),
        Board::C3 => (0, 5),
        Board::P4 => (0x2000, 18),
    };
    if flash.len() != FLASH || !valid_image(&flash[boot..0x8000], chip) {
        return false;
    }
    flash[0x8000..0x9000]
        .as_chunks::<32>()
        .0
        .iter()
        .take_while(|entry| entry.starts_with(&[0xaa, 0x50]))
        .find(|entry| entry[2] == 0 && entry[4..8] == 0x10000u32.to_le_bytes())
        .is_some_and(|entry| {
            let size = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            flash[0x10000..]
                .get(..size)
                .is_some_and(|app| valid_image(app, chip))
        })
}

struct Template {
    board: Board,
    files: Vec<(String, Vec<u8>)>,
}

impl Template {
    fn open(root: &Path, version: &str, board: Board) -> Result<Self> {
        let package = Package::open(root, version).map_err(|_| PACKAGE)?;
        package.pin().map_err(|_| PACKAGE)?;
        let bytes = package
            .bytes(board.fixture(), 1024 * 1024)
            .map_err(|_| PACKAGE)?;
        Self::verified(board, bytes)
    }

    fn verified(board: Board, bytes: Vec<u8>) -> Result<Self> {
        if hex::encode(Sha256::digest(&bytes)) != board.template_hash() {
            return Err(PACKAGE);
        }
        let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| PACKAGE)?;
        if zip.by_name(&board.dump()).map_err(|_| PACKAGE)?.size() != FLASH as u64 {
            return Err(PACKAGE);
        }
        // Keep the circuit, not the example PlatformIO source, tools or paths.
        let mut files = Vec::new();
        for name in [
            "picsimlab.ini".into(),
            format!("parts_{}.pcf", board.lab()),
            format!("palias_{}.ppa", board.lab()),
        ] {
            let path = format!("picsimlab_workspace/{name}");
            let mut file = zip.by_name(&path).map_err(|_| PACKAGE)?;
            let mut data = Vec::new();
            file.read_to_end(&mut data).map_err(|_| PACKAGE)?;
            if name == "picsimlab.ini" {
                let ini = std::str::from_utf8(&data).map_err(|_| PACKAGE)?;
                // Some C3 fixtures omit the _02 suffix from the processor
                // key. Check the one processor value independently of lab ID.
                let settings = ini.lines().filter_map(|line| {
                    let (key, value) = line.split_once('=')?;
                    Some((key.trim(), value.trim().trim_matches('"')))
                });
                if !settings
                    .clone()
                    .any(|pair| pair == ("picsimlab_lab", board.lab()))
                    || !settings
                        .filter_map(|(key, value)| key.ends_with("_proc").then_some(value))
                        .eq([board.chip()])
                {
                    return Err(PACKAGE);
                }
                data = ini
                    .split_inclusive('\n')
                    .filter(|s| !s.contains("_PWActivePrj") && !s.contains("_PWPrjType"))
                    .collect::<String>()
                    .into_bytes();
            }
            files.push((path, data));
        }
        Ok(Self { board, files })
    }

    fn assemble(mut self, flash: Vec<u8>) -> Result<Vec<u8>> {
        if !valid_flash(self.board, &flash) {
            return Err(FAILED);
        }
        self.files.push((self.board.dump(), flash));
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (path, data) in self.files {
            zip.start_file(
                path,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
            )
            .map_err(|_| FAILED)?;
            zip.write_all(&data).map_err(|_| FAILED)?;
        }
        let bytes = zip.finish().map_err(|_| FAILED)?.into_inner();
        if bytes.len() > MAX_PZW {
            return Err(FAILED);
        }
        Ok(bytes)
    }
}

/// What a person has to correct, by file and line.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
pub(super) struct Mistakes {
    errors: Vec<Mistake>,
    text: String,
}
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
struct Mistake {
    file: String,
    line: u32,
    column: u32,
    message: String,
    /// The missing file, when that is the mistake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    header: Option<String>,
}
impl Mistakes {
    /// The compiler ran a stranger's text: keep what it says short and plain.
    fn read(stderr: &[u8]) -> Option<Self> {
        let mut found: Self = serde_json::from_slice(stderr).ok()?;
        found.errors.truncate(30);
        for error in &mut found.errors {
            error.file = plain(&error.file, 64);
            error.message = plain(&error.message, 400);
            error.header = error.header.take().map(|h| plain(&h, 100));
        }
        found.text = plain(&found.text, 6000);
        Some(found)
    }
}

fn plain(text: &str, most: usize) -> String {
    let hidden = |c: char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars()
        .filter(|c| (!c.is_control() || *c == '\n') && !hidden(*c))
        .take(most)
        .collect()
}

type Jobs = Arc<StdMutex<HashSet<String>>>;
/// A container of ours, until Docker has removed it.
struct Job {
    jobs: Jobs,
    nonce: String,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.jobs.lock().unwrap().remove(&self.nonce);
    }
}

/// A compiler that has everything ready and reads its input.
struct Waiting {
    child: Child,
    job: Job,
    since: Instant,
}
impl Waiting {
    /// The end of its input ends it, and Docker removes the container.
    fn dismiss(mut self) {
        drop(self.child.stdin.take());
        tokio::spawn(async move {
            let _ = timeout(QUICK, self.child.wait()).await;
            drop(self.job);
        });
    }
}

struct Kept {
    owner: i64,
    build: [u8; 32],
    flash: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Builds {
    owners: StdMutex<HashSet<i64>>,
    jobs: Jobs,
    waiting: StdMutex<Option<Waiting>>,
    kept: StdMutex<Vec<Kept>>,
    preparing: AtomicBool,
    sweeping: Mutex<()>,
}
/// An account's place among the builds of this moment.
struct Turn<'a> {
    builds: &'a Builds,
    owner: i64,
}
impl Builds {
    fn reserve(&self, owner: i64) -> Result<Turn<'_>> {
        let mut owners = self.owners.lock().unwrap();
        if owners.len() >= 2 || !owners.insert(owner) {
            return Err(BUSY);
        }
        Ok(Turn {
            builds: self,
            owner,
        })
    }

    fn job(&self) -> Job {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        self.jobs.lock().unwrap().insert(nonce.clone());
        Job {
            jobs: self.jobs.clone(),
            nonce,
        }
    }

    fn kept(&self, owner: i64, build: &[u8; 32]) -> Option<Vec<u8>> {
        let kept = self.kept.lock().unwrap();
        let same = |k: &&Kept| k.owner == owner && k.build == *build;
        kept.iter().find(same).map(|k| k.flash.clone())
    }

    fn keep(&self, owner: i64, build: [u8; 32], flash: Vec<u8>) {
        let mut kept = self.kept.lock().unwrap();
        kept.retain(|k| k.owner != owner);
        if kept.len() >= KEPT {
            kept.remove(0);
        }
        kept.push(Kept {
            owner,
            build,
            flash,
        });
    }
}
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.builds.owners.lock().unwrap().remove(&self.owner);
    }
}

impl Broker {
    // Different label namespace from simulator inventory. Register before
    // launching, compare nonces *after* listing, remove only by immutable ID.
    pub(super) async fn reap_builds(&self) -> Result<()> {
        let _guard = self.builds.sweeping.lock().await;
        let filter = format!("label=rast.circuit.compiler={}", self.scope);
        let list = self
            .docker(
                &[
                    "ps",
                    "-a",
                    "--no-trunc",
                    "--filter",
                    &filter,
                    "--format",
                    "{{.ID}}\t{{.Label \"rast.circuit.job\"}}",
                ],
                QUICK,
            )
            .await?;
        for line in list.lines() {
            let (id, nonce) = line.split_once('\t').ok_or(DOCKER)?;
            if !is_id(id) {
                return Err(DOCKER);
            }
            let ours = self.builds.jobs.lock().unwrap().contains(nonce);
            if !ours && self.docker(&["rm", "-f", id], QUICK).await.is_err() {
                // Docker may just be removing it by itself.
                let left = self.docker(&["ps", "-aq", "--no-trunc"], QUICK).await?;
                if left.lines().any(|line| line == id) {
                    return Err(DOCKER);
                }
            }
        }
        Ok(())
    }

    fn compiler(&self, image: &str, job: &Job, target: &str) -> tokio::process::Command {
        let mut cmd = docker_command(&self.options);
        cmd.args([
            "run",
            "--rm",
            "-i",
            "--pull=never",
            "--network",
            "none",
            "--read-only",
            "--user",
            "1000:1000",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--tmpfs",
            "/tmp:rw,nosuid,nodev,size=512m,mode=1777",
            "--memory",
            "2g",
            "--cpus",
            "2",
            "--pids-limit",
            "256",
            "--log-driver",
            "none",
            "--label",
            &format!("rast.circuit.compiler={}", self.scope),
            "--label",
            &format!("rast.circuit.job={}", job.nonce),
            image,
            target,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        cmd
    }

    /// Starts the next build's container ahead of time.
    pub(super) async fn ready_compiler(&self) {
        let Ok(image) = image(IMAGE_PIN) else { return };
        if self.builds.preparing.swap(true, Ordering::AcqRel) {
            return;
        }
        let there = {
            let mut waiting = self.builds.waiting.lock().unwrap();
            let there = waiting
                .as_mut()
                .is_some_and(|w| matches!(w.child.try_wait(), Ok(None)));
            if let Some(waiting) = waiting.as_mut().filter(|_| there) {
                waiting.since = Instant::now();
            }
            there
        };
        if !there && self.have_image(image).await {
            let job = self.builds.job();
            if let Ok(child) = self.compiler(image, &job, "project").spawn() {
                *self.builds.waiting.lock().unwrap() = Some(Waiting {
                    child,
                    job,
                    since: Instant::now(),
                });
            }
        }
        self.builds.preparing.store(false, Ordering::Release);
    }

    pub(super) fn rest_compiler(&self, shutdown: bool) {
        let over = |w: &mut Waiting| shutdown || w.since.elapsed() >= WAIT;
        let waiting = self.builds.waiting.lock().unwrap().take_if(over);
        if let Some(waiting) = waiting {
            waiting.dismiss();
        }
    }

    /// Builds the files of a circuit project.
    pub(super) async fn build(
        &self,
        req: Request,
        files: Vec<u8>,
        socket: &mut BufReader<UnixStream>,
    ) -> Result<Reply> {
        let image = image(IMAGE_PIN)?;
        let build: [u8; 32] = Sha256::new()
            .chain_update(image)
            .chain_update(req.board.target())
            .chain_update(&files)
            .finalize()
            .into();
        if let Some(flash) = self.builds.kept(req.owner, &build) {
            return Ok(Reply::Compiled(flash));
        }
        let turn = self.builds.reserve(req.owner)?;
        let run = async {
            let waiting = self.builds.waiting.lock().unwrap().take();
            let ready = waiting.and_then(|mut w| match w.child.try_wait() {
                Ok(None) => Some((w.child, w.job)),
                _ => None,
            });
            let (mut child, job) = match ready {
                Some(ready) => ready,
                None => {
                    let job = self.builds.job();
                    let mut cmd = self.compiler(image, &job, "project");
                    (cmd.spawn().map_err(|_| DOCKER)?, job)
                }
            };
            let answer = ask(&mut child, files).await?;
            let exit = tokio::spawn(async move {
                let exit = timeout(QUICK, child.wait()).await;
                drop(job);
                exit.ok().and_then(|exit| exit.ok()?.code())
            });
            match answer {
                Answer::Flash(flash) => {
                    let checked = tokio::task::spawn_blocking(move || {
                        valid_flash(req.board, &flash).then_some(flash)
                    });
                    let flash = checked.await.map_err(|_| FAILED)?.ok_or(FAILED)?;
                    self.builds.keep(req.owner, build, flash.clone());
                    Ok(Reply::Compiled(flash))
                }
                Answer::Mistakes(found) => Ok(Reply::Mistakes(found)),
                Answer::Nothing => match exit.await {
                    Ok(Some(125..=127)) => Err(UNAVAILABLE),
                    _ => Err(FAILED),
                },
            }
        };
        let result = tokio::select! {
            biased;
            _ = socket.read_u8() => Err(BAD),
            answer = timeout(LIMIT, run) => answer.unwrap_or(Err(SLOW)),
        };
        drop(turn);
        if result.is_err() {
            let _ = timeout(QUICK, self.reap_builds()).await;
        }
        result
    }

    pub(super) async fn compile(
        &self,
        req: Request,
        source: Vec<u8>,
        socket: &mut BufReader<UnixStream>,
    ) -> Result<Reply> {
        let image = image(IMAGE_PIN)?;
        let turn = self.builds.reserve(req.owner)?;
        let job = self.builds.job();
        let run = async {
            let root = self.packages.clone();
            let template =
                tokio::task::spawn_blocking(move || Template::open(&root, &req.version, req.board))
                    .await
                    .map_err(|_| FAILED)??;
            self.reap_builds().await?;
            if !self.have_image(image).await {
                return Err(UNAVAILABLE);
            }
            let cmd = self.compiler(image, &job, template.board.target());
            let (exit, out, err) = pipes(cmd, source).await?;
            match exit {
                Some(0) => {
                    tokio::task::spawn_blocking(move || template.assemble(out).map(Reply::Compiled))
                        .await
                        .map_err(|_| FAILED)?
                }
                Some(2) => Ok(Reply::CompileError(diagnostic(&err))),
                Some(125..=127) => Err(UNAVAILABLE),
                _ => Err(FAILED),
            }
        };
        // No further input is expected. Disconnect, extra bytes or a stalled
        // CLI cancel the child (docker_command uses kill_on_drop). Docker may
        // finish creating the container later: also sweep periodically/on boot.
        let result = tokio::select! {
            biased;
            _ = socket.read_u8() => Err(BAD),
            answer = timeout(LIMIT, run) => answer.unwrap_or(Err(SLOW)),
        };
        drop((turn, job));
        if result.is_err() {
            let _ = timeout(QUICK, self.reap_builds()).await;
        }
        result
    }
}

pub(super) fn valid_source(source: &[u8]) -> bool {
    !source.contains(&0) && std::str::from_utf8(source).is_ok()
}

async fn bounded(mut stream: impl tokio::io::AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    (&mut stream)
        .take(limit as u64 + 1)
        .read_to_end(&mut data)
        .await
        .map_err(|_| FAILED)?;
    if data.len() > limit {
        return Err(FAILED);
    }
    Ok(data)
}

/// Gives a container its input and reads what it says to the end.
async fn pipes(
    mut cmd: tokio::process::Command,
    source: Vec<u8>,
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>)> {
    let mut child = cmd.spawn().map_err(|_| DOCKER)?;
    let mut stdin = child.stdin.take().ok_or(FAILED)?;
    let output = child.stdout.take().ok_or(FAILED)?;
    let error = child.stderr.take().ok_or(FAILED)?;
    let (_, out, err) = tokio::try_join!(
        async move { stdin.write_all(&source).await.map_err(|_| FAILED) },
        bounded(output, FLASH),
        bounded(error, MAX_STDERR),
    )?;
    let exit = child.wait().await.map_err(|_| FAILED)?;
    Ok((exit.code(), out, err))
}

enum Answer {
    Flash(Vec<u8>),
    Mistakes(Mistakes),
    Nothing,
}

/// Gives a compiler its files and reads the answer. Docker closes the streams
/// only after it removed the container, seconds after the answer is complete.
async fn ask(child: &mut Child, files: Vec<u8>) -> Result<Answer> {
    let mut stdin = child.stdin.take().ok_or(FAILED)?;
    let output = child.stdout.take().ok_or(FAILED)?;
    let error = child.stderr.take().ok_or(FAILED)?;
    // It reads everything before it says anything. One that ended early may
    // have said why.
    let _ = stdin.write_all(&files).await;
    drop(stdin);
    let flash = async {
        let mut flash = Vec::new();
        let read = output.take(FLASH as u64).read_to_end(&mut flash).await;
        (read.is_ok() && flash.len() == FLASH).then_some(Answer::Flash(flash))
    };
    let mistakes = async {
        let (mut said, mut error) = (Vec::new(), error.take(MAX_STDERR as u64));
        while error.read_buf(&mut said).await.is_ok_and(|n| n > 0) {
            if let Some(found) = Mistakes::read(&said) {
                return Some(Answer::Mistakes(found));
            }
        }
        None
    };
    tokio::pin!(flash, mistakes);
    let answer = tokio::select! {
        flash = &mut flash => match flash {
            None => mistakes.await,
            found => found,
        },
        found = &mut mistakes => match found {
            None => flash.await,
            found => found,
        },
    };
    Ok(answer.unwrap_or(Answer::Nothing))
}

fn diagnostic(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let mut selected = String::new();
    for raw in text.lines() {
        // Compiler output can contain source excerpts and complete command
        // logs. Keep only diagnostic lines, never source/log lines.
        let lower = raw.to_ascii_lowercase();
        if ![
            "error",
            "warning",
            "fatal",
            "undefined reference",
            "failed",
            "invalid",
            "expected",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        {
            continue;
        }
        let mut line = String::new();
        let mut ansi = false;
        for ch in raw.chars() {
            if ansi {
                if ch.is_ascii_alphabetic() {
                    ansi = false;
                }
                continue;
            }
            if ch == '\u{1b}' {
                ansi = true;
                continue;
            }
            if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                continue;
            }
            line.push(ch);
        }
        // Preserve file:line:column readability while removing every host
        // path prefix, for both Unix and Windows-style paths.
        let line = line
            .split_whitespace()
            .map(|token| token.rsplit(['/', '\\']).next().unwrap_or(token))
            .collect::<Vec<_>>()
            .join(" ");
        if !line.is_empty() {
            selected.push_str(&line);
            selected.push('\n');
        }
    }
    let clean = selected.trim();
    if clean.is_empty() {
        return "Compilation failed. Check your sketch.".to_owned();
    }
    // Allow for JSON escaping, the reply envelope, and the final newline.
    let mut budget = 4000usize;
    clean
        .chars()
        .take_while(|c| {
            let bytes = if matches!(c, '"' | '\\' | '\n') {
                2
            } else {
                c.len_utf8()
            };
            if bytes > budget {
                return false;
            }
            budget -= bytes;
            true
        })
        .collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::worker::circuit) fn fixture_image(board: Board) -> Vec<u8> {
        let chip: u16 = match board {
            Board::Classic => 0,
            Board::C3 => 5,
            Board::P4 => 18,
        };
        let mut out = vec![0xff; FLASH];
        out[0x8000..0x800c].copy_from_slice(&[0xaa, 0x50, 0, 0, 0, 0, 1, 0, 0, 0, 0x10, 0]);
        let boot = match board {
            Board::Classic => 0x1000,
            Board::C3 => 0,
            Board::P4 => 0x2000,
        };
        // End a segment exactly on a block boundary as well as mid-block.
        for (start, len) in [(boot, 4usize), (0x10000, 16)] {
            let data = &mut out[start..];
            data[0..2].copy_from_slice(&[0xe9, 1]);
            data[12..14].copy_from_slice(&chip.to_le_bytes());
            data[28..32].copy_from_slice(&(len as u32).to_le_bytes());
            data[32..32 + len].fill(1);
            data[if len == 4 { 47 } else { 63 }] = 0xef;
        }
        out
    }

    #[test]
    fn image_validation_rejects_bad_size_chip_checksum_and_partition() {
        for board in [Board::Classic, Board::C3, Board::P4] {
            let mut flash = fixture_image(board);
            assert!(valid_flash(board, &flash));
            assert!(!valid_flash(board, &flash[..FLASH - 1]));
            for offset in [0x8000, 0x8006, 0x800b, 0x10000, 0x1000c, 0x1001f, 0x10020] {
                flash[offset] ^= 1;
                assert!(!valid_flash(board, &flash));
                flash[offset] ^= 1;
            }
            flash.push(0);
            assert!(!valid_flash(board, &flash));
        }
    }

    #[test]
    fn diagnostics_are_bounded_and_remove_host_paths() {
        let d =
            diagnostic(b"/srv/private/src/main.cpp:17: error: \x1b[31mnope\x1b[0m\n/tmp/secret\n");
        assert_eq!(d, "main.cpp:17: error: nope");
        let d = diagnostic("error: \"☀\"\n".repeat(4000).as_bytes());
        let line = json!({"ok":false,"compile_error":true,"error":d});
        assert!(format!("{line}\n").len() <= 4096);
    }

    #[test]
    fn compile_header_and_source_bounds_are_strict() {
        let base = json!({"generation": null, "op": "compile", "owner": 7, "version": "0.1.0", "board": "c3", "size": 1});
        assert!(Request::parse(&(base.to_string() + "\n")).is_ok());
        for (field, value) in [
            ("size", json!(0)),
            ("size", json!(MAX_SOURCE + 1)),
            ("generation", json!("abcd")),
            ("extra", json!(true)),
        ] {
            let mut bad = base.clone();
            bad[field] = value;
            assert!(Request::parse(&(bad.to_string() + "\n")).is_err(), "{bad}");
        }
        let mut missing = base.clone();
        missing.as_object_mut().unwrap().remove("generation");
        assert!(Request::parse(&(missing.to_string() + "\n")).is_err());
        let dup = base.to_string().replacen('{', "{\"owner\":2,", 1);
        assert!(Request::parse(&(dup + "\n")).is_err());
        assert!(valid_source(b"setup();\n"));
        assert!(!valid_source(b"bad\0source"));
        assert!(!valid_source(&[0xff, 0xfe]));
    }

    #[test]
    fn image_pin_is_fail_closed() {
        assert!(image(None).is_err());
        assert!(image(Some("latest")).is_err());
        assert!(image(Some("sha256:ABC")).is_err());
        // Reviewed manifest/config ID forms for containerd and classic stores.
        for id in [
            "sha256:83cacf63916a20a9ae1f7ea65c0048878dbfebfe13c94a4d34b7881c68e886ff",
            "sha256:741c0cd1293a6460463d268347a9e96238387395db231ff89e13e5521903dea2",
        ] {
            assert_eq!(image(Some(id)), Ok(id));
            assert!(image(Some(&id.to_uppercase())).is_err());
        }
    }

    #[test]
    fn per_owner_and_total_limits_release_on_drop() {
        let builds = Builds::default();
        let a = builds.reserve(1).unwrap();
        assert!(builds.reserve(1).is_err());
        let _b = builds.reserve(2).unwrap();
        assert!(builds.reserve(3).is_err());
        drop(a);
        assert!(builds.reserve(3).is_ok());
    }

    #[test]
    fn jobs_are_known_until_their_container_is_gone() {
        let builds = Builds::default();
        let (one, two) = (builds.job(), builds.job());
        assert_ne!(one.nonce, two.nonce);
        assert_eq!(builds.jobs.lock().unwrap().len(), 2);
        drop(one);
        assert!(builds.jobs.lock().unwrap().contains(&two.nonce));
    }

    #[test]
    fn the_last_build_of_an_account_is_kept() {
        let builds = Builds::default();
        let flash = |n: u8| vec![n];
        builds.keep(1, [1; 32], flash(1));
        assert_eq!(builds.kept(1, &[1; 32]), Some(flash(1)));
        assert_eq!(builds.kept(2, &[1; 32]), None);
        builds.keep(1, [2; 32], flash(2));
        assert_eq!(builds.kept(1, &[1; 32]), None);
        for owner in 2..=KEPT as i64 + 1 {
            builds.keep(owner, [3; 32], flash(3));
        }
        assert_eq!(builds.kept(1, &[2; 32]), None);
        assert_eq!(builds.kept.lock().unwrap().len(), KEPT);
    }

    #[tokio::test]
    async fn an_answer_is_complete_before_the_container_is_gone() {
        let run = |script: &str| {
            let mut cmd = tokio::process::Command::new("sh");
            cmd.args(["-c", script]).kill_on_drop(true);
            cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
            cmd.stderr(Stdio::piped()).spawn().unwrap()
        };
        let ask = |script: &'static str| async move {
            let mut child = run(script);
            let wait = Duration::from_secs(20);
            timeout(wait, ask(&mut child, b"files".to_vec())).await
        };
        let flash = "cat >/dev/null; head -c 4194304 /dev/zero; exec sleep 60";
        let answer = ask(flash).await.unwrap().unwrap();
        assert!(matches!(answer, Answer::Flash(f) if f.len() == FLASH));
        let mistakes = r#"cat >/dev/null; printf '{"errors":[],' >&2; sleep .1; printf '"text":"no"}' >&2; exec sleep 60"#;
        let answer = ask(mistakes).await.unwrap().unwrap();
        assert!(matches!(answer, Answer::Mistakes(m) if m.text == "no"));
        for nothing in ["exit 125", "echo docker: no >&2; exit 125", "cat; exit 3"] {
            let answer = ask(nothing).await.unwrap().unwrap();
            assert!(matches!(answer, Answer::Nothing));
        }
    }

    #[test]
    fn mistakes_are_short_and_plain() {
        let long = "x".repeat(9000);
        let error = json!({"file": "sketch.ino", "line": 3, "column": 5, "message": format!("\u{1b}[31mno\u{202e}{long}")});
        let told = json!({"errors": vec![error; 99], "text": format!("one\ntwo\u{7}{long}")});
        let found = Mistakes::read(told.to_string().as_bytes()).unwrap();
        assert_eq!(found.errors.len(), 30);
        assert!(found.errors[0].message.starts_with("[31mnox"));
        assert_eq!(found.errors[0].message.len(), 400);
        assert!(found.text.starts_with("one\ntwox"));
        assert!(serde_json::to_string(&found).unwrap().len() < 48 * 1024);
        let header = br#"{"errors":[{"file":"a.ino","line":1,"column":2,"message":"m","header":"Servo.h"}],"text":""}"#;
        let found = Mistakes::read(header).unwrap();
        assert_eq!(found.errors[0].header.as_deref(), Some("Servo.h"));
        assert!(Mistakes::read(b"docker: Error response from daemon").is_none());
        assert!(Mistakes::read(b"").is_none());
    }

    #[tokio::test]
    async fn output_caps_and_invalid_templates() {
        assert!(bounded(&[0; 5][..], 4).await.is_err());
        assert_eq!(bounded(&[0; 4][..], 4).await.unwrap().len(), 4);
        for board in [Board::Classic, Board::C3] {
            assert!(Template::verified(board, b"PK\x03\x04bad".to_vec()).is_err());
            let template = Template {
                board,
                files: Vec::new(),
            };
            assert!(template.assemble(vec![0; FLASH]).is_err());
        }
    }

    #[test]
    #[ignore = "offline: set CIRCUIT_LAB to the reviewed fixture directory"]
    fn reviewed_templates_round_trip() {
        let root = PathBuf::from(std::env::var_os("CIRCUIT_LAB").unwrap());
        for board in [Board::Classic, Board::C3] {
            let mut bytes = fs::read(root.join(board.fixture())).unwrap();
            let template = Template::verified(board, bytes.clone()).unwrap();
            let mut zip = ZipArchive::new(Cursor::new(&bytes)).unwrap();
            let mut flash = Vec::new();
            zip.by_name(&board.dump())
                .unwrap()
                .read_to_end(&mut flash)
                .unwrap();
            assert!(valid_flash(board, &flash));
            bytes[0] ^= 1;
            assert!(Template::verified(board, bytes).is_err());
            let replacement = fixture_image(board);
            let workspace = template.assemble(replacement.clone()).unwrap();
            let mut zip = ZipArchive::new(Cursor::new(workspace)).unwrap();
            assert_eq!(zip.len(), 4);
            let mut ini = String::new();
            zip.by_name("picsimlab_workspace/picsimlab.ini")
                .unwrap()
                .read_to_string(&mut ini)
                .unwrap();
            assert!(ini.contains(board.lab()));
            assert!(!ini.contains("/tmp/") && !ini.contains("_PW"));
            let mut assembled = Vec::new();
            zip.by_name(&board.dump())
                .unwrap()
                .read_to_end(&mut assembled)
                .unwrap();
            assert!(assembled == replacement && assembled != flash);
        }
    }
}
