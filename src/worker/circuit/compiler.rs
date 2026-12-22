//! Compile is independent of a live simulator. Only a reviewed, operator-loaded
//! image gets source, and only an immutable package template is opened as ZIP.
use super::*;
use std::io::Cursor;
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

pub(super) const MAX_SOURCE: usize = 64 * 1024;
const FLASH: usize = 4 * 1024 * 1024;
const MAX_STDERR: usize = 64 * 1024;
const FAILED: &str = "RAST Circuit Studio compilation failed";
const BUSY: &str = "RAST Circuit Studio compiler is busy";
const UNAVAILABLE: &str = "RAST Circuit Studio compiler is not installed";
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
        }
    }
    fn template_hash(self) -> &'static str {
        match self {
            Self::Classic => "0ab068ab78f38579d1829740a3dbd0a0046b19bd34c839114ab48e164b3cceb6",
            Self::C3 => "31913bd2c43b449e4dbdb030a8221f49405e269aefe734d87ee7f296a4fadff2",
        }
    }
    fn lab(self) -> &'static str {
        match self {
            Self::Classic => "ESP32_DevKitC",
            Self::C3 => "ESP32_C3_DevKitC_02",
        }
    }
    fn chip(self) -> &'static str {
        match self {
            Self::Classic => "ESP32",
            Self::C3 => "ESP32-C3",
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

fn valid_flash(board: Board, flash: &[u8]) -> bool {
    let (boot, chip): (usize, u16) = match board {
        Board::Classic => (0x1000, 0),
        Board::C3 => (0, 5),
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

#[derive(Default)]
pub(super) struct Builds {
    owners: StdMutex<HashMap<i64, String>>,
    sweeping: Mutex<()>,
}
struct Build<'a> {
    builds: &'a Builds,
    owner: i64,
    nonce: String,
}
impl Builds {
    fn reserve(&self, owner: i64) -> Result<Build<'_>> {
        let mut owners = self.owners.lock().unwrap();
        if owners.len() >= 2 || owners.contains_key(&owner) {
            return Err(BUSY);
        }
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        owners.insert(owner, nonce.clone());
        Ok(Build {
            builds: self,
            owner,
            nonce,
        })
    }
}
impl Drop for Build<'_> {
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
            if !self
                .builds
                .owners
                .lock()
                .unwrap()
                .values()
                .any(|job| job == nonce)
            {
                self.docker(&["rm", "-f", id], QUICK).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn compile(
        &self,
        req: Request,
        source: Vec<u8>,
        socket: &mut BufReader<UnixStream>,
    ) -> Result<Reply> {
        let image = image(IMAGE_PIN)?;
        let build = self.builds.reserve(req.owner)?;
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
                &format!("rast.circuit.job={}", build.nonce),
                image,
                template.board.target(),
            ]);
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
            answer = timeout(Duration::from_secs(135),run) => answer.unwrap_or(Err("RAST Circuit Studio compiler timed out")),
        };
        drop(build);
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

async fn pipes(
    mut cmd: tokio::process::Command,
    source: Vec<u8>,
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>)> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| DOCKER)?;
    let mut input = child.stdin.take().ok_or(FAILED)?;
    let output = child.stdout.take().ok_or(FAILED)?;
    let error = child.stderr.take().ok_or(FAILED)?;
    let (_, out, err, exit) = tokio::try_join!(
        async move { input.write_all(&source).await.map_err(|_| FAILED) },
        bounded(output, FLASH),
        bounded(error, MAX_STDERR),
        async { child.wait().await.map_err(|_| FAILED) }
    )?;
    Ok((exit.code(), out, err))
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
mod tests {
    use super::*;

    fn fixture_image(board: Board) -> Vec<u8> {
        let chip: u16 = match board {
            Board::Classic => 0,
            Board::C3 => 5,
        };
        let mut out = vec![0xff; FLASH];
        out[0x8000..0x800c].copy_from_slice(&[0xaa, 0x50, 0, 0, 0, 0, 1, 0, 0, 0, 0x10, 0]);
        let boot = if board == Board::Classic { 0x1000 } else { 0 };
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
        for board in [Board::Classic, Board::C3] {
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
