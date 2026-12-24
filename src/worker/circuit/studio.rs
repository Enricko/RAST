//! The circuit editor's simulations. A window gets a container that waits: the
//! package's `lab/engine` watches the one folder it can see and runs what that
//! folder names. So a sketch starts by writing three files instead of asking
//! Docker, and a changed sketch starts in the container that is already there.
//! No account ever gets the container of another.
use super::*;

// The engine's reviewed image: its two names and its archive. The program
// comes with the package, like the lab's relay, and only ever runs inside.
const IMAGE: &str = "sha256:bc7f80aece386225d33aca20340e250d663edebaf852802eae238443b72fd655";
const CLASSIC: &str = "sha256:4af04157e44697d94153a970b507176316290269153cbfff71f049c38d8b75a2";
const ARCHIVE: &str = "9584db42aea6159c3b80e7152835b84a55bce550ccf09033fa615ee1c8015fe4";
const PROGRAM: &str = "engine";
/// What runs an ESP32-P4: Espressif's emulator, beside the program that is its
/// circuit. It is large, so a container gets it with its first such sketch.
const EMULATOR: &str = "esp-emu";
const GREETING: &[u8] = b"RASTCIRCUIT1";
/// How long a container waits for a sketch, and how long a sketch runs on
/// while nobody watches it.
const IDLE: Duration = Duration::from_secs(10 * 60);
/// Containers at once, those that wait included.
const MAX_BENCHES: usize = 8;
const MAX_VIEWERS: usize = 4;
const MAX_DIAGRAM: usize = 512 * 1024;

/// A start carries the length of the diagram, the diagram and the flash.
pub(super) fn fits(size: usize) -> bool {
    size.checked_sub(4 + compiler::FLASH)
        .is_some_and(|diagram| (2..=MAX_DIAGRAM).contains(&diagram))
}

fn parts(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (length, rest) = bytes.split_first_chunk::<4>()?;
    let (diagram, flash) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
    let object = serde_json::from_slice::<serde_json::Value>(diagram).is_ok_and(|d| d.is_object());
    (object && flash.len() == compiler::FLASH).then_some((diagram, flash))
}

/// What the container sees at /lab. The folder around it stays closed to every
/// other account of this computer.
struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Folder {
    fn create(base: &Path, package: &Package) -> io::Result<Self> {
        let program = package.bytes(PROGRAM, 16 * 1024 * 1024)?;
        let path = base.join(uuid::Uuid::new_v4().simple().to_string());
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let folder = Self(path);
        let lab = folder.lab();
        fs::create_dir(&lab)?;
        fs::set_permissions(&lab, Permissions::from_mode(0o755))?;
        Self::write(&lab.join(PROGRAM), &program, 0o555)?;
        Ok(folder)
    }

    fn lab(&self) -> PathBuf {
        self.0.join("lab")
    }

    /// Adds the emulator of the P4 before the first sketch for it.
    fn emulator(&self, root: &Path, version: &str) -> io::Result<()> {
        let path = self.lab().join(EMULATOR);
        if path.exists() {
            return Ok(());
        }
        let program = Package::open(root, version)?.bytes(EMULATOR, 48 * 1024 * 1024)?;
        // Under another name until it is whole: a second start would take half of it for all.
        let part = self.0.join("part");
        let _ = fs::remove_file(&part);
        Self::write(&part, &program, 0o555)?;
        fs::rename(part, path)
    }

    fn write(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
        let mut file = File::create_new(path)?;
        file.write_all(data)?;
        file.set_permissions(Permissions::from_mode(mode))
    }

    /// Names the simulation to run, or none. The program looks at `start`
    /// when it appears, so the files it names are there before it.
    fn name(&self, run: Option<(&str, Board)>, diagram: &[u8], flash: &[u8]) -> io::Result<()> {
        let lab = self.lab();
        let line = match run {
            Some((id, board)) => {
                Self::write(&lab.join(format!("{id}.flash")), flash, 0o444)?;
                Self::write(&lab.join(format!("{id}.json")), diagram, 0o444)?;
                let board = match board {
                    Board::Classic => "esp32",
                    Board::C3 => "c3",
                    Board::P4 => "p4",
                };
                json!({"run": id, "board": board})
            }
            None => json!({"run": null}),
        };
        let next = self.0.join("next");
        let _ = fs::remove_file(&next);
        Self::write(&next, line.to_string().as_bytes(), 0o444)?;
        fs::rename(&next, lab.join("start"))?;
        for item in fs::read_dir(&lab)? {
            let item = item?;
            let name = item.file_name();
            let name = name.to_string_lossy();
            let current = run.is_some_and(|(id, _)| name.starts_with(id));
            if name != PROGRAM && name != EMULATOR && name != "start" && !current {
                fs::remove_file(item.path())?;
            }
        }
        Ok(())
    }
}

struct Bench {
    id: String,
    version: String,
    running: StdMutex<Option<(String, Board)>>,
    lease: Lease,
    files: Folder,
}
impl Bench {
    fn now(&self) -> Option<(String, Board)> {
        self.running.lock().unwrap().clone()
    }

    async fn run(self: &Arc<Self>, run: Option<(String, Board)>, start: Vec<u8>) -> Result<()> {
        let bench = self.clone();
        tokio::task::spawn_blocking(move || {
            let (diagram, flash) = parts(&start).unwrap_or_default();
            let named = run.as_ref().map(|(id, board)| (id.as_str(), *board));
            bench.files.name(named, diagram, flash)?;
            *bench.running.lock().unwrap() = run;
            bench.lease.touch();
            Ok::<_, io::Error>(())
        })
        .await
        .map_err(|_| BAD)?
        .map_err(|_| "Could not hand the sketch to the simulator")
    }
}

#[derive(Default)]
pub(super) struct Benches(StdMutex<HashMap<i64, Arc<Bench>>>);
impl Benches {
    pub(super) fn has(&self, id: &str) -> bool {
        self.0.lock().unwrap().values().any(|b| b.id == id)
    }
    pub(super) fn running(&self) -> usize {
        let benches = self.0.lock().unwrap();
        benches.values().filter(|b| b.now().is_some()).count()
    }
    pub(super) fn busy(&self, owner: i64) -> bool {
        self.get(owner).is_some_and(|b| b.now().is_some())
    }
    fn get(&self, owner: i64) -> Option<Arc<Bench>> {
        self.0.lock().unwrap().get(&owner).cloned()
    }
    fn all(&self) -> Vec<(i64, Arc<Bench>)> {
        let benches = self.0.lock().unwrap();
        benches.iter().map(|(o, b)| (*o, b.clone())).collect()
    }
    fn forget(&self, owner: i64, bench: &Arc<Bench>) {
        let mut benches = self.0.lock().unwrap();
        if benches.get(&owner).is_some_and(|b| Arc::ptr_eq(b, bench)) {
            benches.remove(&owner);
        }
    }
}

impl Broker {
    /// Called with the account locked, like every request.
    pub(super) async fn studio(&self, req: Request, bytes: Vec<u8>) -> Result<Reply> {
        let stopped = match req.op {
            Op::Prepare => {
                let now = self.bench(&req).await?.now();
                return Ok(now.map_or(Reply::Stopped, |(id, _)| Reply::Running(id)));
            }
            Op::Start => return self.begin(&req, bytes).await,
            Op::Status | Op::Stop => Ok(Reply::Stopped),
            _ => Err(CHANGED),
        };
        let bench = self.benches.get(req.owner);
        let Some((bench, (generation, board))) = bench.and_then(|b| b.now().map(|now| (b, now)))
        else {
            return stopped;
        };
        if req.op != Op::Status && req.generation.as_ref() != Some(&generation) {
            return Err(CHANGED);
        }
        if req.op == Op::Stop {
            if bench.run(None, Vec::new()).await.is_err() {
                self.benches.forget(req.owner, &bench);
                self.remove(&bench.id).await?;
            }
            return stopped;
        }
        if self.inventory().await?.get(&bench.id) != Some(&true) {
            self.benches.forget(req.owner, &bench);
            return stopped;
        }
        if req.op == Op::Status {
            return Ok(Reply::Running(generation));
        }
        if req.version != bench.version || req.board != board {
            return Err(CHANGED);
        }
        bench.lease.touch();
        if req.op != Op::Display {
            return Ok(Reply::Running(generation));
        }
        let viewer = bench.lease.attach(MAX_VIEWERS)?;
        let socket = format!("/tmp/{generation}.sock");
        let program = ["/lab/engine", "attach", "--socket", &socket];
        let mut display = Display::run(&self.options, viewer, &bench.id, &program).await?;
        if display.banner != GREETING {
            return Err(DISPLAY_FAILED);
        }
        display.banner.clear();
        Ok(Reply::Display(generation, Box::new(display)))
    }

    async fn begin(&self, req: &Request, bytes: Vec<u8>) -> Result<Reply> {
        let generation = req.generation.clone().ok_or(BAD)?;
        let (_, flash) = parts(&bytes).ok_or(BAD)?;
        if !compiler::valid_flash(req.board, flash) {
            return Err(BAD);
        }
        if self.labs.lock().unwrap().contains_key(&req.owner) {
            return Err(CHANGED);
        }
        let bench = self.bench(req).await?;
        let others = self.labs.lock().unwrap().len() + self.benches.running();
        if bench.now().is_none() && others >= MAX_LABS {
            return Err(FULL);
        }
        if req.board == Board::P4 {
            let (bench, root) = (bench.clone(), self.packages.clone());
            tokio::task::spawn_blocking(move || bench.files.emulator(&root, &bench.version))
                .await
                .map_err(|_| BAD)?
                .map_err(|_| PACKAGE)?;
        }
        let run = Some((generation.clone(), req.board));
        if let Err(error) = bench.run(run, bytes).await {
            self.benches.forget(req.owner, &bench);
            self.remove(&bench.id).await?;
            return Err(error);
        }
        Ok(Reply::Running(generation))
    }

    /// The account's container, a new one if it has none that works.
    async fn bench(&self, req: &Request) -> Result<Arc<Bench>> {
        if let Some(bench) = self.benches.get(req.owner) {
            if bench.version == req.version && self.inventory().await?.get(&bench.id) == Some(&true)
            {
                bench.lease.touch();
                return Ok(bench);
            }
            self.benches.forget(req.owner, &bench);
        }
        // Whoever looks for leftovers waits until this one is known.
        let _guard = self.creation.lock().await;
        self.make_room().await?;
        let image = self.engine(&req.version).await?;
        let (root, base, version) = (
            self.packages.clone(),
            self.base.clone(),
            req.version.clone(),
        );
        let files = tokio::task::spawn_blocking(move || {
            Folder::create(&base, &Package::open(&root, &version)?)
        })
        .await
        .map_err(|_| PACKAGE)?
        .map_err(|_| PACKAGE)?;
        let name = format!(
            "rast-circuit-{}-{}",
            self.scope,
            uuid::Uuid::new_v4().simple()
        );
        let output = self
            .docker(
                &[
                    "run",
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
                    "512m",
                    "--memory-swap",
                    "512m",
                    "--pids-limit",
                    "128",
                    "--cpus",
                    "2",
                    "--log-driver",
                    "none",
                    "--tmpfs",
                    "/tmp:rw,nosuid,nodev,mode=1777,size=64m",
                    "--mount",
                    &format!(
                        "type=bind,source={},target=/lab,readonly",
                        files.lab().display()
                    ),
                    image,
                    "/lab/engine",
                    "serve",
                ],
                Duration::from_secs(45),
            )
            .await?;
        let id = output.trim();
        if !is_id(id) {
            return Err(DOCKER);
        }
        let bench = Arc::new(Bench {
            id: id.to_owned(),
            version: req.version.clone(),
            running: StdMutex::new(None),
            lease: Lease::new(),
            files,
        });
        let mut benches = self.benches.0.lock().unwrap();
        benches.insert(req.owner, bench.clone());
        Ok(bench)
    }

    /// A container that only waits gives way to an account that wants one.
    async fn make_room(&self) -> Result<()> {
        let benches = self.benches.all();
        if benches.len() < MAX_BENCHES {
            return Ok(());
        }
        let since = |b: &Arc<Bench>| b.lease.0.lock().unwrap().1;
        let waiting = benches.iter().filter(|(_, b)| b.now().is_none());
        let (owner, oldest) = waiting.min_by_key(|(_, b)| since(b)).ok_or(FULL)?;
        self.benches.forget(*owner, oldest);
        self.remove(&oldest.id).await
    }

    /// The engine's image, by the name this Docker knows it under. The first
    /// start loads it from the package.
    async fn engine(&self, version: &str) -> Result<&'static str> {
        for image in [IMAGE, CLASSIC] {
            if self.have_image(image).await {
                return Ok(image);
            }
        }
        let (root, base, version) = (self.packages.clone(), self.base.clone(), version.to_owned());
        let archive = tokio::task::spawn_blocking(move || {
            let package = Package::open(&root, &version)?;
            package.checked(&base, "engine.tar", ARCHIVE)
        })
        .await
        .map_err(|_| PACKAGE)?
        .map_err(|_| PACKAGE)?;
        self.load(archive).await?;
        for image in [IMAGE, CLASSIC] {
            if self.have_image(image).await {
                return Ok(image);
            }
        }
        Err(ENGINE)
    }

    pub(super) async fn reap_benches(&self, shutdown: bool) -> Result<()> {
        let benches = self.benches.all();
        if benches.is_empty() {
            return Ok(());
        }
        let containers = self.inventory().await?;
        let ends = benches.iter().map(|(owner, bench)| {
            let state = containers.get(&bench.id);
            async move {
                let over = || shutdown || state != Some(&true) || bench.lease.expired(IDLE);
                if !over() {
                    return Ok(());
                }
                // A request may be about to use it: look again after it.
                let _account = match shutdown {
                    true => None,
                    false => Some(self.accounts.lock(*owner).await),
                };
                if !over() {
                    return Ok(());
                }
                self.benches.forget(*owner, bench);
                match state {
                    Some(_) => self.remove(&bench.id).await,
                    None => Ok(()),
                }
            }
        });
        let ends = futures::future::join_all(ends).await;
        ends.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::circuit::start as start_worker;

    fn start(diagram: &[u8]) -> Vec<u8> {
        let mut bytes = (diagram.len() as u32).to_le_bytes().to_vec();
        bytes.extend(diagram);
        bytes.extend(compiler::tests::fixture_image(Board::C3));
        bytes
    }

    #[test]
    fn a_start_carries_a_diagram_and_a_flash() {
        let good = start(b"{}");
        assert!(fits(good.len()));
        let (diagram, flash) = parts(&good).unwrap();
        assert_eq!(diagram, b"{}");
        assert!(compiler::valid_flash(Board::C3, flash));
        for bad in [&b"[]"[..], b"{", b"3"] {
            assert!(parts(&start(bad)).is_none());
        }
        assert!(parts(&good[..good.len() - 1]).is_none());
        assert!(parts(&[9, 0]).is_none());
        assert!(parts(&[0xff; 64]).is_none());
        assert!(!fits(4 + compiler::FLASH));
        assert!(!fits(usize::MAX));
        assert!(!fits(4 + compiler::FLASH + MAX_DIAGRAM + 1));
    }

    #[test]
    fn requests_for_the_editor_are_as_strict() {
        let ask = |op: &str, generation: serde_json::Value, size: usize| {
            let line = json!({"generation": generation, "op": op, "owner": 7, "version": "0.3.0", "board": "c3", "size": size, "studio": true});
            Request::parse(&format!("{line}\n")).is_ok()
        };
        let id = json!("a".repeat(32));
        let flash = compiler::FLASH;
        assert!(ask("start", id.clone(), flash + 6));
        assert!(!ask("start", id.clone(), 0));
        assert!(!ask("start", json!(null), flash + 6));
        assert!(ask("prepare", json!(null), 0));
        assert!(!ask("prepare", json!(null), 1));
        assert!(ask("compile", json!(null), compiler::MAX_FILES));
        assert!(!ask("compile", json!(null), compiler::MAX_FILES + 1));
        assert!(!ask("compile", id.clone(), 10));
        assert!(!ask("save", id.clone(), 0));
        assert!(ask("display", id.clone(), 0) && ask("stop", id, 0));
        let p4 = |studio: bool| {
            let line = json!({"generation": null, "op": "compile", "owner": 7, "version": "0.7.0", "board": "p4", "size": 10, "studio": studio});
            Request::parse(&format!("{line}\n")).is_ok()
        };
        assert!(p4(true) && !p4(false));
        let lab = json!({"generation": null, "op": "prepare", "owner": 7, "version": "0.3.0", "board": "c3", "size": 0});
        assert!(Request::parse(&format!("{lab}\n")).is_err());
    }

    #[test]
    fn the_folder_shows_one_simulation() {
        let dir = tempfile::tempdir().unwrap();
        let lab = dir.path().join("runtimes/circuit-studio/0.3.0/lab");
        fs::create_dir_all(&lab).unwrap();
        fs::write(lab.join(PROGRAM), "program").unwrap();
        let package = Package::open(dir.path(), "0.3.0").unwrap();
        let base = dir.path().join("base");
        fs::create_dir(&base).unwrap();
        let folder = Folder::create(&base, &package).unwrap();
        let mode = |path: PathBuf| fs::metadata(path).unwrap().mode() & 0o777;
        assert_eq!(mode(folder.0.clone()), 0o700);
        assert_eq!(mode(folder.lab()), 0o755);
        assert_eq!(mode(folder.lab().join(PROGRAM)), 0o555);
        let list = || {
            let mut names: Vec<_> = fs::read_dir(folder.lab())
                .unwrap()
                .map(|f| f.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        let (one, two) = ("1".repeat(32), "2".repeat(32));
        for (id, board, name) in [(&one, Board::Classic, "esp32"), (&two, Board::C3, "c3")] {
            folder.name(Some((id, board)), b"{}", b"flash").unwrap();
            let files = [format!("{id}.flash"), format!("{id}.json")];
            assert_eq!(list(), [&files[0], &files[1], "engine", "start"]);
            let said = fs::read_to_string(folder.lab().join("start")).unwrap();
            let said: serde_json::Value = serde_json::from_str(&said).unwrap();
            assert_eq!(said, json!({"run": id, "board": name}));
        }
        // The emulator of the P4 comes with its first sketch, and stays.
        let root = dir.path();
        assert!(folder.emulator(root, "0.3.0").is_err());
        assert!(!list().contains(&EMULATOR.to_owned()));
        fs::write(lab.join(EMULATOR), "emulator").unwrap();
        folder.emulator(root, "0.3.0").unwrap();
        folder.emulator(root, "0.3.0").unwrap();
        assert_eq!(mode(folder.lab().join(EMULATOR)), 0o555);
        folder
            .name(Some((&one, Board::P4)), b"{}", b"flash")
            .unwrap();
        let said = fs::read_to_string(folder.lab().join("start")).unwrap();
        assert!(said.contains(r#""board":"p4""#));
        folder.name(None, &[], &[]).unwrap();
        assert_eq!(list(), ["engine", EMULATOR, "start"]);
        let path = folder.0.clone();
        drop(folder);
        assert!(!path.exists());
    }

    struct Window<'a> {
        socket: &'a Path,
        owner: i64,
        board: &'static str,
    }
    impl Window<'_> {
        async fn call(
            &self,
            op: &str,
            run: Option<&str>,
            input: &[u8],
        ) -> (serde_json::Value, BufReader<UnixStream>) {
            let mut io = BufReader::new(UnixStream::connect(self.socket).await.unwrap());
            let header = json!({"generation": run, "op": op, "owner": self.owner, "version": "0.3.0", "board": self.board, "size": input.len(), "studio": true});
            io.write_all(format!("{header}\n").as_bytes())
                .await
                .unwrap();
            io.write_all(input).await.unwrap();
            let mut line = String::new();
            io.read_line(&mut line).await.unwrap();
            (serde_json::from_str(&line).unwrap(), io)
        }

        async fn build(&self, sketch: &str) -> std::result::Result<Vec<u8>, serde_json::Value> {
            let files = json!({"board": self.board, "files": {"sketch.ino": sketch}});
            let (reply, mut io) = self
                .call("compile", None, files.to_string().as_bytes())
                .await;
            if reply["ok"] != true {
                return Err(reply);
            }
            let mut flash = vec![0; reply["size"].as_u64().unwrap() as usize];
            io.read_exact(&mut flash).await.unwrap();
            Ok(flash)
        }

        async fn start(&self, run: &str, flash: &[u8]) {
            let diagram = br#"{"version":1,"parts":[],"connections":[]}"#;
            let mut bytes = (diagram.len() as u32).to_le_bytes().to_vec();
            bytes.extend(diagram);
            bytes.extend(flash);
            let (reply, _) = self.call("start", Some(run), &bytes).await;
            assert_eq!(reply["generation"], run, "{reply}");
        }

        /// Watches until the sketch has said a text.
        async fn hear(&self, run: &str, text: &str) -> BufReader<UnixStream> {
            let (reply, mut io) = self.call("display", Some(run), &[]).await;
            assert_eq!(reply["ok"], true, "{reply}");
            let mut serial = Vec::new();
            loop {
                let kind = io.read_u8().await.unwrap();
                let mut content = vec![0; io.read_u32_le().await.unwrap() as usize];
                io.read_exact(&mut content).await.unwrap();
                if kind == 2 {
                    serial.extend_from_slice(&content[1..]);
                    if String::from_utf8_lossy(&serial).contains(text) {
                        return io;
                    }
                }
            }
        }
    }

    /// RAST_CIRCUIT_PACKAGE points to an installed package's folder, with the
    /// engine and its image in `lab`.
    #[tokio::test]
    #[ignore = "requires local Docker, the compiler image and RAST_CIRCUIT_PACKAGE"]
    async fn docker_editor_runs_sketches() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::storage::tests::test_config(dir.path());
        cfg.worker_socket = dir.path().join("run/worker.sock");
        let mut options = WorkerOptions::from_config(&cfg);
        options.docker_bin = "docker".into();
        options.allowed_peer_uid = Some(uid());
        let src = PathBuf::from(std::env::var_os("RAST_CIRCUIT_PACKAGE").unwrap()).join("lab");
        let dst = cfg.packages_dir().join("runtimes/circuit-studio/0.3.0/lab");
        fs::create_dir_all(&dst).unwrap();
        for name in [PROGRAM, "engine.tar"] {
            fs::copy(src.join(name), dst.join(name)).unwrap();
        }
        let service = start_worker(&cfg, &Arc::new(options)).unwrap();
        let broker = service.broker.clone();
        let _cleanup = super::super::tests::Cleanup(broker.scope.clone());
        let socket = service.socket.clone();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(service.serve(async move {
            let _ = rx.await;
        }));
        let owner = 4_000_000_000_000_000_000i64
            + (uuid::Uuid::new_v4().as_u128() % 1_000_000_000_000_000_000) as i64;
        let window = |n, board| Window {
            socket: &socket,
            owner: owner + n,
            board,
        };
        let (a, b) = (window(0, "classic"), window(1, "c3"));
        let sketch = |text: &str| {
            format!("void setup() {{ Serial.begin(115200); Serial.println(\"{text}\"); }}\nvoid loop() {{ delay(10); }}\n")
        };
        let clock = Instant::now();
        let took = |what: &str, since: Instant| {
            println!("{what}: {:.2} s", since.elapsed().as_secs_f32());
        };
        let runs: Vec<String> = (1..=4).map(|n| format!("{n:032x}")).collect();
        let day = async {
            let (one, two) =
                tokio::join!(a.call("prepare", None, &[]), b.call("prepare", None, &[]));
            for (reply, _) in [one, two] {
                assert_eq!(
                    (&reply["ok"], &reply["state"]),
                    (&json!(true), &json!("stopped"))
                );
            }
            took("two containers wait after", clock);
            let own = |n| broker.benches.get(owner + n).unwrap().id.clone();
            assert_ne!(own(0), own(1));
            sleep(Duration::from_secs(6)).await;

            let since = Instant::now();
            let flash = a.build(&sketch("one")).await.unwrap();
            took("compiled", since);
            a.start(&runs[0], &flash).await;
            let viewer = a.hear(&runs[0], "one").await;
            took("first text, ESP32, counted from the compile", since);
            sleep(Duration::from_secs(6)).await;
            let since = Instant::now();
            let flash = b.build(&sketch("two")).await.unwrap();
            took("compiled", since);
            b.start(&runs[1], &flash).await;
            drop(b.hear(&runs[1], "two").await);
            took("first text, ESP32-C3, counted from the compile", since);

            // A mistake names its place and leaves the simulation alone.
            let told = a
                .build("void setup() {}\nvoid loop() { nothing(); }\n")
                .await;
            let told = told.unwrap_err();
            assert_eq!(told["compile_error"], true);
            let error = &told["mistakes"]["errors"][0];
            assert_eq!(
                (&error["file"], &error["line"]),
                (&json!("sketch.ino"), &json!(2))
            );
            let (reply, _) = a.call("status", None, &[]).await;
            assert_eq!(reply["generation"], *runs[0]);

            // Several tabs may watch; the next run uses the same container.
            let mut more = Vec::new();
            for _ in 1..MAX_VIEWERS {
                more.push(a.hear(&runs[0], "one").await);
            }
            let (reply, _) = a.call("display", Some(&runs[0]), &[]).await;
            assert_eq!(reply["ok"], false);
            drop((viewer, more));
            let (reply, _) = a.call("stop", Some(&runs[1]), &[]).await;
            assert_eq!(reply["ok"], false);
            let (reply, _) = a.call("stop", Some(&runs[0]), &[]).await;
            assert_eq!(reply["state"], "stopped");
            let same = own(0);
            let since = Instant::now();
            let flash = a.build(&sketch("one")).await.unwrap();
            a.start(&runs[2], &flash).await;
            drop(a.hear(&runs[2], "one").await);
            took("first text of an unchanged sketch", since);
            assert_eq!(own(0), same);
            let (reply, _) = a.call("display", Some(&runs[0]), &[]).await;
            assert_eq!(reply["ok"], false);
            assert_eq!(broker.inventory().await.unwrap().len(), 2);

            // A container that goes away is seen, and the next run has a new one.
            broker.docker(&["rm", "-f", &same], QUICK).await.unwrap();
            let (reply, _) = a.call("status", None, &[]).await;
            assert_eq!(reply["state"], "stopped");
            a.start(&runs[3], &flash).await;
            drop(a.hear(&runs[3], "one").await);
            assert_ne!(own(0), same);
        };
        timeout(Duration::from_secs(240), day).await.unwrap();
        tx.send(()).unwrap();
        task.await.unwrap();
        super::super::tests::gone(&broker).await;
        assert!(fs::read_dir(&broker.base).unwrap().next().is_none());
    }
}
