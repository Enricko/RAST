//! RAST Circuit Studio is disposable. The web service supplies the authenticated
//! account number and workspace bytes, never paths, Docker names or commands.
//! Only the private snapshot of two files is mounted; saves leave via stdout.
//! The circuit editor's simulations are in `studio`, builds in `compiler`.
mod compiler;
mod studio;

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    process::{Child, ChildStdin, ChildStdout},
    sync::{Mutex, Semaphore},
    task::JoinSet,
    time::{sleep, timeout},
};

use super::{
    apply_socket_permissions, docker_command, os_args, prepare_socket_path, run_docker,
    WorkerOptions,
};
use crate::{codeserver::valid_version, config::Config};

const MAX_LABS: usize = 4;
const MAX_PZW: usize = 16 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(30 * 60);
const QUICK: Duration = Duration::from_secs(15);
/// How long a stopping worker waits for open simulators. While it is away
/// RAST cannot ask where a web app runs, so visitors of those would wait too.
const LEAVE: Duration = Duration::from_secs(2);
const BAD: &str = "Invalid RAST Circuit Studio request";
const DOCKER: &str = "RAST Circuit Studio cannot reach Docker";
const PACKAGE: &str = "Install the verified RAST Circuit Studio package in App Center";
const CHANGED: &str = "The simulator session has changed";
const FULL: &str = "All RAST Circuit Studio sessions are in use";
const ENGINE: &str = "Could not load the verified RAST Circuit Studio engine";
const SAVE_FAILED: &str = "Could not save the simulator workspace";
const DISPLAY_FAILED: &str = "Could not connect to the simulator display";
type Result<T> = std::result::Result<T, &'static str>;

// A1's reviewed engine. Neither an arbitrary local tag nor an archive and
// checksum replaced together by the web account may select another image.
const IMAGE: &str = "sha256:2ef35259f854c42a46298a65d0c6ca433c85cc2f5c78c40903dee030358f418f";
const CLASSIC: &str = "sha256:cec7938f766a526051f3752ede82d559ff559f68dd9f25504878391c687d4f78";
const ARCHIVE: &str = "e50a84065eacb5d150214b4a5c3dc6b7b8c197b667172de009b1f9342ae3fde2";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Op {
    Start,
    Stop,
    Status,
    Touch,
    Display,
    Save,
    Compile,
    Prepare,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Board {
    Classic,
    C3,
    /// Only in the circuit editor: PICSimLab has no such board.
    P4,
}
impl Board {
    fn fixture(self) -> &'static str {
        match self {
            Self::Classic => "esp32-devkitc.pzw",
            Self::C3 => "esp32-c3-devkitc-02.pzw",
            Self::P4 => "",
        }
    }
    fn library(self) -> &'static str {
        match self {
            Self::Classic => "libqemu-xtensa.so",
            Self::C3 => "libqemu-riscv32.so",
            Self::P4 => "",
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    generation: Option<String>,
    op: Op,
    owner: i64,
    version: String,
    board: Board,
    size: usize,
    /// For the circuit editor instead of a PICSimLab workspace.
    #[serde(default)]
    studio: bool,
}

impl Request {
    fn parse(line: &str) -> Result<Self> {
        if !line.ends_with('\n') {
            return Err(BAD);
        }
        // Deserialize directly so duplicate and unknown fields are rejected.
        let r: Self = serde_json::from_str(line).map_err(|_| BAD)?;
        if r.op == Op::Compile {
            // Option alone would also accept an omitted generation. Older
            // Status clients can still omit it.
            let fields: serde_json::Value = serde_json::from_str(line).map_err(|_| BAD)?;
            if fields.get("generation") != Some(&serde_json::Value::Null) {
                return Err(BAD);
            }
        }
        if r.generation
            .as_deref()
            .is_some_and(|id| !crate::circuit::valid_generation(id))
            || (!matches!(r.op, Op::Status | Op::Compile | Op::Prepare) && r.generation.is_none())
            || r.owner <= 0
            || !valid_version(&r.version)
            || r.version == "current"
            || r.board == Board::P4 && !r.studio
            || match r.op {
                Op::Compile => {
                    let most = if r.studio {
                        compiler::MAX_FILES
                    } else {
                        compiler::MAX_SOURCE
                    };
                    r.generation.is_some() || !(1..=most).contains(&r.size)
                }
                Op::Start if r.studio => !studio::fits(r.size),
                Op::Start => r.size > MAX_PZW,
                Op::Prepare | Op::Save if r.studio != (r.op == Op::Prepare) => true,
                _ => r.size != 0,
            }
        {
            return Err(BAD);
        }
        Ok(r)
    }
}

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn is_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Directory handles keep package lookup under the checked version even if
/// App Center changes `current` or uninstalls the version during a start.
struct Package(File);
impl Package {
    fn open(root: &Path, version: &str) -> io::Result<Self> {
        if !valid_version(version) || version == "current" {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let canonical = root.canonicalize()?;
        let dir = canonical
            .join("runtimes/circuit-studio")
            .join(version)
            .join("lab");
        if dir.canonicalize()? != dir {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let open_dir = |path: &Path| {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
                .open(path)
        };
        let mut handle = open_dir(&canonical)?;
        for part in ["runtimes", "circuit-studio", version, "lab"] {
            handle = open_dir(&fd_path(&handle).join(part))?;
        }
        Ok(Self(handle))
    }

    fn file(&self, name: &str) -> io::Result<File> {
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(fd_path(&self.0).join(name))?;
        if !f.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(f)
    }

    fn bytes(&self, name: &str, max: usize) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.file(name)?
            .take(max as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.is_empty() || bytes.len() > max {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }

    /// An image archive whose bytes were checked. Docker gets this very copy:
    /// a second read of the package could find another file there.
    fn checked(&self, folder: &Path, name: &str, archive: &str) -> io::Result<File> {
        let path = folder.join(format!(".{}", uuid::Uuid::new_v4().simple()));
        let mut snapshot = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        fs::remove_file(path)?;
        let mut source = self.file(name)?.take(512 * 1024 * 1024);
        let mut digest = Sha256::new();
        let mut buf = [0; 65536];
        loop {
            let n = source.read(&mut buf)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
            snapshot.write_all(&buf[..n])?;
        }
        if hex::encode(digest.finalize()) != archive {
            return Err(io::ErrorKind::InvalidData.into());
        }
        snapshot.rewind()?;
        Ok(snapshot)
    }

    fn pin(&self) -> io::Result<&'static str> {
        let image = self.bytes("image.id", 128)?;
        let archive = self.bytes("image.sha256", 128)?;
        if archive.trim_ascii() != ARCHIVE.as_bytes() || image.trim_ascii() != IMAGE.as_bytes() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let pin = match self.bytes("pin", 128) {
            Ok(pin) => pin,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(IMAGE),
            Err(error) => return Err(error),
        };
        match pin.trim_ascii() {
            b"sha256:2ef35259f854c42a46298a65d0c6ca433c85cc2f5c78c40903dee030358f418f" => Ok(IMAGE),
            b"sha256:cec7938f766a526051f3752ede82d559ff559f68dd9f25504878391c687d4f78" => {
                Ok(CLASSIC)
            }
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

fn fd_path(file: &File) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// No account or group access to the directory. Docker binds the two
/// individual files, which the engine's uid 1000 must be able to read.
struct Stage {
    path: PathBuf,
    image: &'static str,
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
impl Stage {
    fn prepare(
        base: &Path,
        package: &Package,
        board: Board,
        mut workspace: Vec<u8>,
    ) -> io::Result<Self> {
        if workspace.is_empty() {
            workspace = package.bytes(board.fixture(), MAX_PZW)?;
        }
        if !workspace.starts_with(b"PK\x03\x04") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let relay = package.bytes("relay.py", 64 * 1024)?;
        let path = base.join(uuid::Uuid::new_v4().simple().to_string());
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let stage = Self {
            path,
            image: package.pin()?,
        };
        for (name, data) in [("fixture.pzw", workspace), ("relay.py", relay)] {
            let mut file = File::create_new(stage.path.join(name))?;
            file.write_all(&data)?;
            file.set_permissions(Permissions::from_mode(0o444))?;
        }
        Ok(stage)
    }
}

// Executed *inside* the offline lab. Only the board-specific library name
// (one of two constants) is supplied as argv. Never probe a running display
// with another RFB connection: x11vnc is deliberately single-viewer.
const READY: &str = r#"
import glob,socket,subprocess,sys,time
for _ in range(100):
    try:
        if subprocess.run(['xdotool','search','--onlyvisible','--name','PICSimLab'], stdout=subprocess.DEVNULL).returncode==0:
            for path in glob.glob('/proc/[0-9]*/maps'):
                try:
                    with open(path,'rb') as f:
                        if sys.argv[1].encode() not in f.read(): continue
                except OSError: continue
                with socket.create_connection(('127.0.0.1',5900),2) as s:
                    if s.recv(12,socket.MSG_WAITALL).startswith(b'RFB '): sys.exit(0)
    except OSError: pass
    time.sleep(.35)
sys.exit(1)
"#;

// No host-side unzip or Docker cp. Remove any previous save before asking
// for another. Never follow a symlink or block reading a FIFO/device.
const SAVE: &str = r#"
import io,os,socket,stat,sys,time,zipfile
path='/workspace/resaved.pzw'
limit=16*1024*1024
def prompt(s):
    data=bytearray()
    while not data.endswith(b'\r\n>'):
        chunk=s.recv(65536)
        if not chunk or len(data)+len(chunk)>1048576: sys.exit(1)
        data.extend(chunk)
    if b'ERROR' in data: sys.exit(1)
try: os.unlink(path)
except FileNotFoundError: pass
with socket.create_connection(('127.0.0.1',5000),6) as s:
    prompt(s)
    s.sendall(b'saveworkspace "/workspace/resaved.pzw"\r\n')
    prompt(s)
for _ in range(100):
    try:
        fd=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
        with os.fdopen(fd,'rb') as f:
            m=os.fstat(fd)
            if not stat.S_ISREG(m.st_mode) or m.st_size>limit: sys.exit(1)
            data=f.read(limit+1)
        if len(data)<=limit and data.startswith(b'PK\x03\x04') and zipfile.is_zipfile(io.BytesIO(data)):
            sys.stdout.buffer.write(data)
            sys.exit(0)
    except FileNotFoundError: pass
    time.sleep(.1)
sys.exit(1)
"#;

// Who watches, and since when nobody does. The display task never holds an
// account lock while forwarding frames.
#[derive(Clone)]
struct Lease(Arc<StdMutex<(usize, Instant)>>);
impl Lease {
    fn new() -> Self {
        Self(Arc::new(StdMutex::new((0, Instant::now()))))
    }
    fn touch(&self) {
        self.0.lock().unwrap().1 = Instant::now();
    }
    fn expired(&self, idle: Duration) -> bool {
        let (viewers, since) = *self.0.lock().unwrap();
        viewers == 0 && since.elapsed() >= idle
    }
    fn attach(&self, most: usize) -> Result<Viewer> {
        let mut lease = self.0.lock().unwrap();
        if lease.0 >= most {
            return Err("The simulator display is already open");
        }
        lease.0 += 1;
        Ok(Viewer(self.clone()))
    }
}
struct Viewer(Lease);
impl Drop for Viewer {
    fn drop(&mut self) {
        let mut lease = self.0 .0.lock().unwrap();
        *lease = (lease.0 - 1, Instant::now());
    }
}
struct Display {
    _viewer: Viewer,
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
    /// What the other end has to see first.
    banner: Vec<u8>,
}
impl Display {
    async fn open(options: &WorkerOptions, lab: &Lab) -> Result<Self> {
        let relay = ["python3", "-u", "/relay.py"];
        let display = Self::run(options, lab.lease.attach(1)?, &lab.id, &relay).await?;
        if !display.banner.starts_with(b"RFB ") || display.banner[11] != b'\n' {
            return Err(DISPLAY_FAILED);
        }
        Ok(display)
    }

    /// Runs a program inside the container and connects to its input and
    /// output. It says twelve bytes once it reached the simulator.
    async fn run(
        options: &WorkerOptions,
        viewer: Viewer,
        id: &str,
        program: &[&str],
    ) -> Result<Self> {
        let mut child = docker_command(options)
            .args(["exec", "-i", id])
            .args(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| DISPLAY_FAILED)?;
        let input = child.stdin.take().ok_or(DISPLAY_FAILED)?;
        let mut output = child.stdout.take().ok_or(DISPLAY_FAILED)?;
        let mut banner = vec![0; 12];
        timeout(QUICK, output.read_exact(&mut banner))
            .await
            .map_err(|_| DISPLAY_FAILED)?
            .map_err(|_| DISPLAY_FAILED)?;
        Ok(Self {
            _viewer: viewer,
            child,
            input,
            output,
            banner,
        })
    }

    async fn relay(mut self, stream: &mut BufReader<UnixStream>) {
        if matches!(
            timeout(QUICK, stream.write_all(&self.banner)).await,
            Ok(Ok(()))
        ) {
            let (mut read, mut write) = tokio::io::split(stream);
            // Either EOF ends the session, in particular a browser closing
            // while the framebuffer is quiet. Do not wait for both EOFs.
            tokio::select! {
                _=tokio::io::copy(&mut read,&mut self.input)=>{},
                _=tokio::io::copy(&mut self.output,&mut write)=>{},
                _=self.child.wait()=>{},
            }
        }
        drop(self.input);
        if timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
    }
}

struct Lab {
    generation: String,
    id: String,
    version: String,
    board: Board,
    lease: Lease,
    _files: Stage,
}
impl Lab {
    async fn save(&self, options: &WorkerOptions) -> Result<Vec<u8>> {
        let mut child = docker_command(options)
            .args(["exec", &self.id, "python3", "-I", "-c", SAVE])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| SAVE_FAILED)?;
        let mut out = child
            .stdout
            .take()
            .ok_or(SAVE_FAILED)?
            .take(MAX_PZW as u64 + 1);
        timeout(Duration::from_secs(30), async {
            let mut buf = Vec::new();
            out.read_to_end(&mut buf).await.map_err(|_| SAVE_FAILED)?;
            if buf.len() > MAX_PZW
                || !buf.starts_with(b"PK\x03\x04")
                || !child.wait().await.is_ok_and(|exit| exit.success())
            {
                return Err(SAVE_FAILED);
            }
            Ok(buf)
        })
        .await
        .map_err(|_| SAVE_FAILED)?
    }
}

enum Reply {
    Stopped,
    Running(String),
    Saved(String, Vec<u8>),
    Compiled(Vec<u8>),
    CompileError(String),
    Mistakes(compiler::Mistakes),
    Display(String, Box<Display>),
}

struct Broker {
    options: Arc<WorkerOptions>,
    packages: PathBuf,
    base: PathBuf,
    scope: String,
    // Serialise only creation and orphan reconciliation. A live lab can
    // still be saved, attached or stopped during another account's boot.
    creation: Mutex<()>,
    // Serialize a launch with subsequent status/cleanup even when Core has
    // disconnected and creation is queued behind a different account.
    accounts: crate::circuit::Accounts,
    labs: StdMutex<HashMap<i64, Arc<Mutex<Lab>>>>,
    benches: studio::Benches,
    builds: compiler::Builds,
    reaping: AtomicBool,
}

impl Broker {
    async fn docker(&self, args: &[&str], limit: Duration) -> Result<String> {
        let output = run_docker(&self.options, os_args(args), None, limit, 65536)
            .await
            .map_err(|_| DOCKER)?;
        if !output.success || output.stdout.len() >= 65536 {
            return Err(DOCKER);
        }
        Ok(output.stdout)
    }

    async fn have_image(&self, image: &str) -> bool {
        self.docker(&["image", "inspect", "--format", "{{.Id}}", image], QUICK)
            .await
            .is_ok_and(|s| s.trim() == image)
    }

    async fn prepare(&self, req: &Request, workspace: Vec<u8>) -> Result<Stage> {
        let load = {
            // Package::pin is repeated in the blocking section below; this
            // preflight only avoids loading an already-present reviewed digest.
            let package = Package::open(&self.packages, &req.version).map_err(|_| PACKAGE)?;
            !self.have_image(package.pin().map_err(|_| PACKAGE)?).await
        };
        let (root, base, version, board) = (
            self.packages.clone(),
            self.base.clone(),
            req.version.clone(),
            req.board,
        );
        let (stage, archive) = tokio::task::spawn_blocking(move || -> io::Result<_> {
            let package = Package::open(&root, &version)?;
            let stage = Stage::prepare(&base, &package, board, workspace)?;
            let archive = load.then(|| package.checked(&stage.path, "image.tar", ARCHIVE));
            let archive = archive.transpose()?;
            Ok((stage, archive))
        })
        .await
        .map_err(|_| PACKAGE)?
        .map_err(|_| PACKAGE)?;
        if let Some(file) = archive {
            self.load(file).await?;
            if !self.have_image(stage.image).await {
                return Err(ENGINE);
            }
        }
        Ok(stage)
    }

    async fn load(&self, archive: File) -> Result<()> {
        let mut cmd = docker_command(&self.options);
        cmd.args(["image", "load", "--quiet"])
            .stdin(Stdio::from(archive))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match timeout(Duration::from_secs(120), cmd.status()).await {
            Ok(Ok(exit)) if exit.success() => Ok(()),
            _ => Err(ENGINE),
        }
    }

    /// Full immutable IDs, never reusable names. Different RAST instances
    /// (including tests) have different labels even on the same Docker host.
    async fn inventory(&self) -> Result<HashMap<String, bool>> {
        let filter = format!("label=rast.circuit.worker={}", self.scope);
        let list = self
            .docker(
                &[
                    "ps",
                    "-a",
                    "--no-trunc",
                    "--filter",
                    &filter,
                    "--format",
                    "{{.ID}}\t{{.State}}",
                ],
                QUICK,
            )
            .await?;
        list.lines()
            .map(|line| {
                let (id, state) = line.split_once('\t').ok_or(DOCKER)?;
                if !is_id(id) {
                    return Err(DOCKER);
                }
                Ok((id.to_owned(), state == "running"))
            })
            .collect()
    }

    async fn remove(&self, id: &str) -> Result<()> {
        if self.docker(&["rm", "-f", id], QUICK).await.is_err()
            && self.inventory().await?.contains_key(id)
        {
            return Err("Could not stop RAST Circuit Studio");
        }
        Ok(())
    }

    fn forget(&self, owner: i64, slot: &Arc<Mutex<Lab>>) {
        let mut labs = self.labs.lock().unwrap();
        if labs.get(&owner).is_some_and(|s| Arc::ptr_eq(s, slot)) {
            labs.remove(&owner);
        }
    }

    /// Called with `creation` held; also handles a killed worker or Docker
    /// finishing a run command after the client timed out.
    async fn reap(&self, shutdown: bool) -> Result<()> {
        let mut containers = self.inventory().await?;
        let slots = self.labs.lock().unwrap().clone();
        for (owner, slot) in slots {
            let lab = slot.lock().await;
            let state = containers.remove(&lab.id);
            if !shutdown && state == Some(true) && !lab.lease.expired(IDLE) {
                continue;
            }
            if state.is_some() {
                self.remove(&lab.id).await?;
            }
            self.forget(owner, &slot);
        }
        for id in containers.keys().filter(|id| !self.benches.has(id)) {
            self.remove(id).await?;
        }
        Ok(())
    }

    async fn sweep(&self, shutdown: bool) -> Result<()> {
        self.rest_compiler(shutdown);
        let (labs, benches, builds) = tokio::join!(
            async {
                let _guard = self.creation.lock().await;
                self.reap(shutdown).await
            },
            self.reap_benches(shutdown),
            self.reap_builds()
        );
        labs.and(benches).and(builds)
    }

    fn schedule_reap(self: &Arc<Self>, shutdown: bool) {
        if self.reaping.swap(true, Ordering::AcqRel) {
            return;
        }
        let broker = self.clone();
        tokio::spawn(async move {
            let result = broker.sweep(shutdown).await;
            broker.reaping.store(false, Ordering::Release);
            if let Err(error) = result {
                tracing::warn!(error, "RAST Circuit Studio cleanup failed");
            }
        });
    }

    async fn launch(&self, req: &Request, bytes: Vec<u8>) -> Result<Reply> {
        let _guard = self.creation.lock().await;
        self.reap(false).await?;
        {
            let labs = self.labs.lock().unwrap();
            if labs.contains_key(&req.owner) || self.benches.busy(req.owner) {
                return Err(CHANGED);
            }
            if labs.len() + self.benches.running() >= MAX_LABS {
                return Err(FULL);
            }
        }
        let files = self.prepare(req, bytes).await?;
        let bind = |name: &str| {
            format!(
                "type=bind,source={}/{name},target=/{name},readonly",
                files.path.display()
            )
        };
        let name = format!("rast-circuit-{}-{}", self.scope, req.owner);
        let output = self
            .docker(
                &[
                    "run",
                    "--init",
                    "--detach",
                    "--rm",
                    "--pull=never",
                    "--name",
                    &name,
                    "--label",
                    &format!("rast.circuit.worker={}", self.scope),
                    "--label",
                    &format!("rast.circuit.owner={}", req.owner),
                    "--network",
                    "none",
                    "--read-only",
                    "--user",
                    "1000:1000",
                    "--cap-drop",
                    "ALL",
                    "--security-opt",
                    "no-new-privileges",
                    "--memory",
                    "2g",
                    "--memory-swap",
                    "2g",
                    "--pids-limit",
                    "256",
                    "--cpus",
                    "2",
                    "--shm-size=128m",
                    "--log-driver",
                    "none",
                    "--tmpfs",
                    "/tmp:rw,mode=1777,size=256m",
                    "--tmpfs",
                    "/workspace:rw,uid=1000,gid=1000,mode=0700,size=128m",
                    "--mount",
                    &bind("fixture.pzw"),
                    "--mount",
                    &bind("relay.py"),
                    files.image,
                ],
                Duration::from_secs(45),
            )
            .await?;
        let id = output.trim();
        if !is_id(id) {
            return Err(DOCKER);
        }
        let ready = self
            .docker(
                &[
                    "exec",
                    id,
                    "python3",
                    "-I",
                    "-c",
                    READY,
                    req.board.library(),
                ],
                Duration::from_secs(45),
            )
            .await;
        if ready.is_err() {
            let _ = self.remove(id).await;
            return Err("Simulator did not become ready; check the workspace and board");
        }
        let generation = req.generation.clone().ok_or(BAD)?;
        let lab = Lab {
            generation: generation.clone(),
            id: id.to_owned(),
            version: req.version.clone(),
            board: req.board,
            lease: Lease::new(),
            _files: files,
        };
        self.labs
            .lock()
            .unwrap()
            .insert(req.owner, Arc::new(Mutex::new(lab)));
        Ok(Reply::Running(generation))
    }

    async fn request(&self, req: Request, bytes: Vec<u8>) -> Result<Reply> {
        let _account = self.accounts.lock(req.owner).await;
        if req.studio {
            return self.studio(req, bytes).await;
        }
        if req.op == Op::Start {
            return self.launch(&req, bytes).await;
        }
        let stopped = match req.op {
            Op::Status | Op::Stop => Ok(Reply::Stopped),
            _ => Err(CHANGED),
        };
        let slot = self.labs.lock().unwrap().get(&req.owner).cloned();
        let Some(slot) = slot else {
            return stopped;
        };
        let lab = slot.lock().await;
        if req.op != Op::Status && req.generation.as_ref() != Some(&lab.generation) {
            return Err(CHANGED);
        }
        let state = self.inventory().await?.get(&lab.id).copied();
        if req.op == Op::Stop || state != Some(true) || lab.lease.expired(IDLE) {
            if state.is_some() {
                self.remove(&lab.id).await?;
            }
            self.forget(req.owner, &slot);
            return stopped;
        }
        if req.op == Op::Status {
            return Ok(Reply::Running(lab.generation.clone()));
        }
        if req.version != lab.version || req.board != lab.board {
            return Err(CHANGED);
        }
        let reply = match req.op {
            Op::Touch => Reply::Running(lab.generation.clone()),
            Op::Save => Reply::Saved(lab.generation.clone(), lab.save(&self.options).await?),
            Op::Display => Reply::Display(
                lab.generation.clone(),
                Box::new(Display::open(&self.options, &lab).await?),
            ),
            _ => return Err(BAD),
        };
        lab.lease.touch();
        Ok(reply)
    }
}

async fn read_request(stream: &mut BufReader<UnixStream>) -> Result<(Request, Vec<u8>)> {
    let mut line = String::new();
    (&mut *stream)
        .take(4096)
        .read_line(&mut line)
        .await
        .map_err(|_| BAD)?;
    let req = Request::parse(&line)?;
    let mut bytes = vec![0; req.size];
    stream.read_exact(&mut bytes).await.map_err(|_| BAD)?;
    if req.op == Op::Compile && !req.studio && !compiler::valid_source(&bytes) {
        return Err(BAD);
    }
    Ok((req, bytes))
}

async fn handle(broker: Arc<Broker>, socket: UnixStream) {
    let mut stream = BufReader::new(socket);
    let request = timeout(QUICK, read_request(&mut stream)).await;
    let studio = matches!(&request, Ok(Ok((req, _))) if req.studio && matches!(req.op, Op::Compile | Op::Prepare));
    let reply = match request {
        Ok(Ok((req, bytes))) if req.op == Op::Compile && req.studio => {
            broker.build(req, bytes, &mut stream).await
        }
        Ok(Ok((req, bytes))) if req.op == Op::Compile => {
            broker.compile(req, bytes, &mut stream).await
        }
        Ok(Ok((req, bytes))) => broker.request(req, bytes).await,
        _ => Err(BAD),
    };
    if studio && reply.is_ok() {
        // The next change is compiled without waiting for a container.
        let broker = broker.clone();
        tokio::spawn(async move { broker.ready_compiler().await });
    }
    let header = match &reply {
        Err(error) => json!({"ok":false,"error":error,"conflict":*error == CHANGED}),
        Ok(Reply::CompileError(error)) => json!({"ok":false,"compile_error":true,"error":error}),
        Ok(Reply::Mistakes(found)) => {
            json!({"ok":false,"compile_error":true,"error":"","mistakes":found})
        }
        Ok(Reply::Compiled(data)) => {
            json!({"ok":true,"state":"stopped","generation":null,"size":data.len()})
        }
        Ok(Reply::Stopped) => json!({"ok":true,"state":"stopped","generation":null,"size":0}),
        Ok(Reply::Running(id) | Reply::Display(id, _)) => {
            json!({"ok":true,"state":"running","generation":id,"size":0})
        }
        Ok(Reply::Saved(id, data)) => {
            json!({"ok":true,"state":"running","generation":id,"size":data.len()})
        }
    };
    if !matches!(
        timeout(QUICK, stream.write_all(format!("{header}\n").as_bytes())).await,
        Ok(Ok(()))
    ) {
        return;
    }
    match reply {
        Ok(Reply::Saved(_, bytes) | Reply::Compiled(bytes)) => {
            let _ = timeout(QUICK, stream.write_all(&bytes)).await;
        }
        Ok(Reply::Display(_, display)) => display.relay(&mut stream).await,
        _ => (),
    }
}

pub(super) struct Service {
    listener: UnixListener,
    socket: PathBuf,
    allowed_uid: u32,
    broker: Arc<Broker>,
    _lock: File,
}

pub(super) fn start(cfg: &Config, options: &Arc<WorkerOptions>) -> io::Result<Service> {
    let socket = options.socket_path.with_file_name("circuit.sock");
    let base = socket.with_file_name("circuit");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&base)?;
    let meta = base.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != uid() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    fs::set_permissions(&base, Permissions::from_mode(0o700))?;
    let base = base.canonicalize()?;
    if base
        .to_str()
        .is_none_or(|p| p.contains([',', '"', '\n', '\r']))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let lock = File::open(&base)?;
    lock.try_lock().map_err(io::Error::from)?;
    // An interrupted worker can leave private snapshots, including user
    // workspaces, behind. Never touch an unrecognised directory name.
    for item in fs::read_dir(&base)? {
        let item = item?;
        let name = item.file_name();
        let name = name.as_encoded_bytes();
        if name.len() == 32 && name.iter().all(u8::is_ascii_hexdigit) && item.file_type()?.is_dir()
        {
            fs::remove_dir_all(item.path())?;
        }
    }
    prepare_socket_path(&socket)?;
    let listener = UnixListener::bind(&socket)?;
    apply_socket_permissions(&socket)?;
    let scope = hex::encode(&Sha256::digest(base.as_os_str().as_encoded_bytes())[..12]);
    let broker = Arc::new(Broker {
        options: options.clone(),
        packages: cfg.packages_dir(),
        base,
        scope,
        creation: Mutex::new(()),
        accounts: Default::default(),
        labs: StdMutex::new(HashMap::new()),
        benches: Default::default(),
        builds: Default::default(),
        reaping: AtomicBool::new(false),
    });
    Ok(Service {
        listener,
        socket,
        allowed_uid: options.allowed_peer_uid.unwrap_or_else(uid),
        broker,
        _lock: lock,
    })
}

impl Service {
    pub(super) async fn serve(self, shutdown: impl std::future::Future<Output = ()>) {
        let mut clients = JoinSet::new();
        let capacity = Arc::new(Semaphore::new(12));
        tokio::pin!(shutdown);
        let mut sweep = tokio::time::interval(Duration::from_secs(60));
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // First tick runs immediately to collect orphans, even if nobody
        // opens the app again. Every start also reconciles under this lock.
        loop {
            tokio::select! {
                _=&mut shutdown=>break,
                _=sweep.tick()=> self.broker.schedule_reap(false),
                Some(result)=clients.join_next()=>{
                    if let Err(error)=result {tracing::warn!(%error,"RAST Circuit Studio client failed");}
                }
                accepted=self.listener.accept()=>{
                    let Ok((stream,_))=accepted else {sleep(Duration::from_millis(100)).await;continue;};
                    if !stream.peer_cred().is_ok_and(|cred|cred.uid()==self.allowed_uid) {continue;}
                    let Ok(permit)=capacity.clone().try_acquire_owned() else {continue;};
                    let broker=self.broker.clone();
                    clients.spawn(async move {let _permit=permit;handle(broker,stream).await;});
                }
            }
        }
        let _ = fs::remove_file(&self.socket);
        clients.shutdown().await;
        // Docker goes on ending them; the next start removes what is left.
        let swept = timeout(LEAVE, self.broker.sweep(true)).await;
        if let Err(error) = swept.unwrap_or(Err("Docker is still ending a simulator")) {
            tracing::warn!(
                error,
                "RAST Circuit Studio cleanup deferred to next worker start"
            );
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn strict_header() {
        let valid = json!({"generation":"a".repeat(32),"op":"start","owner":1,"version":"0.1.0","board":"c3","size":0});
        let parse = |v: &Value| Request::parse(&format!("{v}\n"));
        assert!(parse(&valid).is_ok());
        assert!(Request::parse(&valid.to_string()).is_err());
        for (field, value) in [
            ("op", json!("exec")),
            ("owner", json!(-1)),
            ("generation", json!(null)),
            ("generation", json!("invalid")),
            ("version", json!("../foo")),
            ("version", json!("current")),
            ("board", json!("other")),
            ("size", json!(MAX_PZW + 1)),
            ("name", json!("bad")),
        ] {
            let mut bad = valid.clone();
            bad[field] = value;
            assert!(parse(&bad).is_err(), "{bad}");
        }
        let mut save = valid;
        save["op"] = json!("save");
        save["size"] = json!(1);
        assert!(parse(&save).is_err());
    }

    #[test]
    fn idle_clock_restarts_on_detach() {
        let lease = Lease::new();
        let old = Instant::now() - IDLE;
        lease.0.lock().unwrap().1 = old;
        assert!(lease.expired(IDLE));
        lease.touch();
        assert!(!lease.expired(IDLE));
        let viewer = lease.attach(1).unwrap();
        lease.0.lock().unwrap().1 = old;
        assert!(!lease.expired(IDLE));
        assert!(lease.attach(1).is_err());
        let second = lease.attach(2).unwrap();
        drop(viewer);
        lease.0.lock().unwrap().1 = old;
        assert!(!lease.expired(IDLE));
        drop(second);
        assert!(!lease.expired(IDLE));
        assert!(lease.attach(1).is_ok());
    }

    #[tokio::test]
    async fn a_stopping_worker_does_not_wait_for_a_slow_docker() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::storage::tests::test_config(dir.path());
        cfg.worker_socket = dir.path().join("run/worker.sock");
        let docker = dir.path().join("docker");
        let asked = dir.path().join("asked");
        fs::write(
            &docker,
            format!(
                "#!/bin/sh\ncase \"$1\" in\nps) printf '%064d\\trunning\\n' 7 ;;\nrm) echo \"$3\" >>{}; exec sleep 60 ;;\nesac\n",
                asked.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&docker, Permissions::from_mode(0o755)).unwrap();
        let mut options = WorkerOptions::from_config(&cfg);
        options.docker_bin = docker;
        let service = start(&cfg, &Arc::new(options)).unwrap();
        let socket = service.socket.clone();
        let begun = Instant::now();
        service.serve(std::future::ready(())).await;
        assert!(begun.elapsed() < LEAVE + Duration::from_secs(3));
        assert!(!socket.exists());
        // The simulator was told to end before the worker left; the first
        // look for leftovers may have told it too.
        let asked = fs::read_to_string(asked).unwrap();
        assert!(!asked.is_empty() && asked.lines().all(|id| id == format!("{:064}", 7)));
    }

    #[tokio::test]
    async fn stop_does_not_acknowledge_an_unfinished_boot() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::storage::tests::test_config(dir.path());
        cfg.worker_socket = dir.path().join("run/worker.sock");
        let mut options = WorkerOptions::from_config(&cfg);
        options.docker_bin = dir.path().join("unused");
        let service = start(&cfg, &Arc::new(options)).unwrap();
        let boot = service.broker.accounts.lock(1).await;
        let request = Request {
            generation: Some("a".repeat(32)),
            op: Op::Stop,
            owner: 1,
            board: Board::C3,
            version: "1.0.0".into(),
            size: 0,
            studio: false,
        };
        let stop = service.broker.request(request, Vec::new());
        tokio::pin!(stop);
        assert!(futures::poll!(&mut stop).is_pending());
        drop(boot);
        assert!(matches!(stop.await, Ok(Reply::Stopped)));
    }

    #[test]
    fn installed_package_rejects_links() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let parent = root.join("runtimes/circuit-studio");
        let lab = parent.join("0.1.0/lab");
        fs::create_dir_all(&lab).unwrap();
        symlink("0.1.0", parent.join("0.1.1")).unwrap();
        assert!(Package::open(root, "0.1.1").is_err());
        let package = Package::open(root, "0.1.0").unwrap();
        fs::write(root.join("data"), "not a package").unwrap();
        symlink(root.join("data"), lab.join("image.tar")).unwrap();
        assert!(package.file("image.tar").is_err());
    }

    struct Client<'a> {
        socket: &'a Path,
        owner: i64,
        board: &'static str,
    }
    impl Client<'_> {
        async fn call(&self, op: &str, input: &[u8]) -> (Value, BufReader<UnixStream>) {
            let mut io = BufReader::new(UnixStream::connect(self.socket).await.unwrap());
            let header = json!({"generation":format!("{:032x}",self.owner),"op":op,"owner":self.owner,"version":"0.1.0","board":self.board,"size":input.len()});
            io.write_all(format!("{header}\n").as_bytes())
                .await
                .unwrap();
            io.write_all(input).await.unwrap();
            let mut line = String::new();
            io.read_line(&mut line).await.unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            (reply, io)
        }
        async fn expect(&self, op: &str, input: &[u8], state: &str) {
            let (reply, _) = self.call(op, input).await;
            assert_eq!(
                reply,
                json!({"ok":true,"state":state,"size":0,"generation":(state=="running").then(||format!("{:032x}",self.owner))}),
                "{op} {}",
                self.board
            );
        }
        async fn display(&self) -> BufReader<UnixStream> {
            let (reply, mut io) = self.call("display", &[]).await;
            assert_eq!(reply["ok"], true, "{reply}");
            let mut banner = [0; 12];
            io.read_exact(&mut banner).await.unwrap();
            assert!(banner.starts_with(b"RFB "));
            // Prove the reverse direction too: RFB 3.8 security types.
            io.write_all(b"RFB 003.008\n").await.unwrap();
            assert!(io.read_u8().await.unwrap() > 0);
            io
        }
        async fn save(&self) -> Vec<u8> {
            let (reply, mut io) = self.call("save", &[]).await;
            assert_eq!(reply["ok"], true, "{reply}");
            let n = reply["size"].as_u64().unwrap() as usize;
            assert!((4..=MAX_PZW).contains(&n));
            let mut data = vec![0; n];
            io.read_exact(&mut data).await.unwrap();
            assert!(data.starts_with(b"PK\x03\x04"));
            data
        }
    }

    // Last resort if an assertion panics: only our temporary worker label.
    pub(super) struct Cleanup(pub(super) String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let filter = format!("label=rast.circuit.worker={}", self.0);
            if let Ok(out) = std::process::Command::new("docker")
                .env_remove("DOCKER_CONTEXT")
                .args(["ps", "-aq", "--no-trunc", "--filter", &filter])
                .output()
            {
                for id in String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter(|id| is_id(id))
                {
                    let _ = std::process::Command::new("docker")
                        .env_remove("DOCKER_CONTEXT")
                        .args(["rm", "-f", id])
                        .output();
                }
            }
        }
    }

    /// The worker leaves without waiting for Docker, which is told by then.
    pub(super) async fn gone(broker: &Broker) {
        timeout(Duration::from_secs(20), async {
            while !broker.inventory().await.unwrap().is_empty() {
                sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .unwrap();
    }

    /// RAST_CIRCUIT_PACKAGE points to the installed package layout (contains lab/).
    #[tokio::test]
    #[ignore = "requires local Docker, PICSimLab and RAST_CIRCUIT_PACKAGE"]
    async fn docker_two_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::storage::tests::test_config(dir.path());
        cfg.worker_socket = dir.path().join("run/worker.sock");
        let mut options = WorkerOptions::from_config(&cfg);
        options.docker_bin = "docker".into();
        options.allowed_peer_uid = Some(uid());
        let options = Arc::new(options);
        let src = PathBuf::from(
            std::env::var_os("RAST_CIRCUIT_PACKAGE").expect("set RAST_CIRCUIT_PACKAGE"),
        )
        .join("lab");
        let dst = cfg.packages_dir().join("runtimes/circuit-studio/0.1.0/lab");
        fs::create_dir_all(&dst).unwrap();
        for name in [
            Board::Classic.fixture(),
            Board::C3.fixture(),
            "relay.py",
            "image.id",
            "image.sha256",
            "image.tar",
        ] {
            fs::copy(src.join(name), dst.join(name)).unwrap();
        }
        let service = start(&cfg, &options).unwrap();
        let broker = service.broker.clone();
        let _cleanup = Cleanup(broker.scope.clone());
        let socket = service.socket.clone();
        assert_eq!(socket.metadata().unwrap().mode() & 0o777, 0o660);
        assert!(start(&cfg, &options).is_err());
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(service.serve(async move {
            let _ = rx.await;
        }));
        let owner = 4_000_000_000_000_000_000i64
            + (uuid::Uuid::new_v4().as_u128() % 1_000_000_000_000_000_000) as i64;
        let a = Client {
            socket: &socket,
            owner,
            board: "classic",
        };
        let b = Client {
            socket: &socket,
            owner: owner + 1,
            board: "c3",
        };
        timeout(Duration::from_secs(360), async {
            a.expect("status", &[], "stopped").await;
            tokio::join!(
                a.expect("start", &[], "running"),
                b.expect("start", &[], "running")
            );
            let inventory = broker.inventory().await.unwrap();
            assert_eq!(inventory.len(), 2);
            assert!(inventory.values().all(|running| *running));
            assert_eq!(a.call("start", &[]).await.0["ok"], false);
            let (da, db) = tokio::join!(a.display(), b.display());
            assert_eq!(a.call("display", &[]).await.0["ok"], false);
            a.expect("touch", &[], "running").await;
            let (first, second) = tokio::join!(a.save(), b.save());
            assert_ne!(first, second);
            drop(da);
            let slot = broker.labs.lock().unwrap()[&owner].clone();
            timeout(Duration::from_secs(6), async {
                loop {
                    if slot.lock().await.lease.0.lock().unwrap().0 == 0 {
                        break;
                    }
                    sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .unwrap();
            drop(slot);
            drop(a.display().await);
            a.expect("stop", &[], "stopped").await;
            b.expect("status", &[], "running").await;
            a.expect("start", &first, "running").await;
            drop(a.display().await);
            drop(db);
            b.expect("stop", &[], "stopped").await;
            b.expect("start", &second, "running").await;
            drop(b.display().await);
            a.expect("stop", &[], "stopped").await;
            assert_eq!(broker.inventory().await.unwrap().len(), 1);
            // Leave the other lab running for graceful worker shutdown.
        })
        .await
        .unwrap();
        tx.send(()).unwrap();
        task.await.unwrap();
        gone(&broker).await;
        // Its lab may still be known: the folder goes with the broker, or at
        // the worker's next start.
        let base = broker.base.clone();
        drop(broker);
        assert!(fs::read_dir(base).unwrap().next().is_none());
        assert!(!socket.exists());
    }
}

#[cfg(test)]
mod e2e;
