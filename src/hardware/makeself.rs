//! A reader for NVIDIA's `.run` driver installer that takes out the video
//! libraries and runs nothing (`docs/BROWSER-DESIGN.md` §17.18.7).
//!
//! The `.run` file is a makeself archive: a shell header, then a zstd
//! compressed tar. [`unpack`] reads the header as text (never as a script),
//! checks that it names the driver version and architecture asked for,
//! decodes the payload with `ruzstd`, walks the tar and keeps only regular
//! files with the exact names of [`Lib`], each with an ELF64 shared-object
//! header for the architecture and within its size cap. What it keeps goes to
//! the output as one frame, which [`read_frame`] checks again on the
//! receiving side:
//!
//! ```text
//! RAST-NVIDIA-LIBS 1\n
//! <name> <size>\n<size bytes>      (once per library)
//! END\n
//! ```
//!
//! `rast hardware nvidia-unpack` is [`unpack`] on stdin and stdout; the root
//! helper runs it in a locked unit without network (see
//! [`super::nvidia_dir`]).

use std::io::{self, BufRead, BufReader, Read, Write};

use serde::{Deserialize, Serialize};

/// The first line of a frame.
pub const FRAME_HEAD: &str = "RAST-NVIDIA-LIBS 1";
/// The last line of a frame.
pub const FRAME_END: &str = "END";
/// The makeself header, at most this long.
pub const MAX_HEADER: usize = 2 * 1024 * 1024;
/// The decoded tar, at most this long.
pub const MAX_TAR_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Tar entries read before the archive is refused.
pub const MAX_ENTRIES: usize = 4096;
/// All kept files together.
pub const MAX_KEPT_BYTES: u64 = 512 * 1024 * 1024;
/// The first lines of the header that hold `skip`, `label` and `targetdir`.
const HEADER_KEYS_LINES: usize = 16;
/// zstd's frame magic.
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// A frame's line (`name size`) is shorter than this.
const MAX_FRAME_LINE: usize = 160;
const MIB: u64 = 1024 * 1024;

/// The machine an `.run` and its libraries are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Arch {
    #[serde(rename = "x86_64")]
    X86_64,
    #[serde(rename = "aarch64")]
    Aarch64,
}

impl Arch {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "x86_64" => Some(Self::X86_64),
            "aarch64" => Some(Self::Aarch64),
            _ => None,
        }
    }

    /// RAST's own build, when NVIDIA publishes drivers for it.
    pub fn current() -> Option<Self> {
        Self::parse(std::env::consts::ARCH)
    }

    /// ELF's `e_machine`.
    fn machine(self) -> u16 {
        match self {
            Self::X86_64 => 62,
            Self::Aarch64 => 183,
        }
    }
}

/// One library of the driver that RAST keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lib {
    Encode,
    Decode,
    Cuda,
    PtxJit,
}

impl Lib {
    pub const ALL: [Lib; 4] = [Self::Encode, Self::Decode, Self::Cuda, Self::PtxJit];

    fn stem(self) -> &'static str {
        match self {
            Self::Encode => "libnvidia-encode",
            Self::Decode => "libnvcuvid",
            Self::Cuda => "libcuda",
            Self::PtxJit => "libnvidia-ptxjitcompiler",
        }
    }

    /// `libnvidia-encode.so.595.112.07`.
    pub fn file_name(self, version: &str) -> String {
        format!("{}.so.{version}", self.stem())
    }

    /// `libnvidia-encode.so.1`: the name programs open.
    pub fn link_name(self) -> String {
        format!("{}.so.1", self.stem())
    }

    /// The size cap of the file.
    pub fn cap(self) -> u64 {
        match self {
            Self::Encode => 16 * MIB,
            Self::Decode => 128 * MIB,
            Self::Cuda => 256 * MIB,
            Self::PtxJit => 128 * MIB,
        }
    }

    /// The library `name` is the file of at `version`.
    pub fn of_file(name: &str, version: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.file_name(version) == name)
    }

    /// The library `name` is the `.so.1` link of.
    pub fn of_link(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.link_name() == name)
    }
}

/// The libraries to keep: encode and decode always, CUDA (with its PTX
/// compiler) when the system has no `libcuda.so.1` at the driver's version.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Want {
    pub cuda: bool,
}

impl Want {
    pub fn libs(self) -> Vec<Lib> {
        let mut libs = vec![Lib::Encode, Lib::Decode];
        if self.cuda {
            libs.push(Lib::Cuda);
            libs.push(Lib::PtxJit);
        }
        libs
    }

    /// `encode,decode` or `encode,decode,cuda`.
    pub fn list(self) -> &'static str {
        if self.cuda {
            "encode,decode,cuda"
        } else {
            "encode,decode"
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "encode,decode" => Some(Self { cuda: false }),
            "encode,decode,cuda" => Some(Self { cuda: true }),
            _ => None,
        }
    }
}

/// The folder name inside the archive for `arch` and `version`, with and
/// without the 32-bit libraries.
fn target_dirs(arch: Arch, version: &str) -> [String; 2] {
    let base = format!("NVIDIA-Linux-{}-{version}", arch.as_str());
    [base.clone(), format!("{base}-no-compat32")]
}

/// `key="value"`, `key='value'` or `key=value`.
fn header_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.trim_end().strip_prefix(key)?.strip_prefix('=')?;
    let unquoted = [('"', '"'), ('\'', '\'')]
        .iter()
        .find_map(|(open, close)| rest.strip_prefix(*open)?.strip_suffix(*close))
        .unwrap_or(rest);
    Some(unquoted)
}

/// Whether `header` (the first 64 bytes of a file) is an ELF64
/// little-endian shared object for `arch`.
fn check_elf(header: &[u8], arch: Arch) -> Result<(), String> {
    let ok = header.len() >= 20
        && header[..4] == *b"\x7fELF"
        && header[4] == 2
        && header[5] == 1
        && u16::from_le_bytes([header[16], header[17]]) == 3
        && u16::from_le_bytes([header[18], header[19]]) == arch.machine();
    ok.then_some(())
        .ok_or_else(|| "a library is not a shared object for this machine".to_string())
}

/// What the `.run` says about itself, from its header lines: reads exactly
/// the header (`skip - 1` lines), so the payload is next in `input`.
fn read_header<R: BufRead>(input: &mut R, arch: Arch, version: &str) -> Result<(), String> {
    let mut skip: Option<usize> = None;
    let mut label: Option<String> = None;
    let mut target: Option<String> = None;
    let mut bytes = 0usize;
    let mut line = Vec::new();
    let mut lines = 0usize;
    loop {
        if lines >= HEADER_KEYS_LINES {
            let skip = skip.ok_or("the installer's header has no skip line")?;
            if skip <= HEADER_KEYS_LINES {
                return Err("the installer's skip line is out of range".to_string());
            }
            if lines == skip - 1 {
                break;
            }
        }
        line.clear();
        let read = input
            .by_ref()
            .take((MAX_HEADER - bytes) as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| format!("the installer could not be read: {e}"))?;
        if read == 0 {
            return Err("the installer ends inside its header".to_string());
        }
        bytes += read;
        if bytes > MAX_HEADER || line.last() != Some(&b'\n') {
            return Err("the installer's header is too long".to_string());
        }
        lines += 1;
        if lines <= HEADER_KEYS_LINES {
            let text = String::from_utf8_lossy(&line);
            if skip.is_none() {
                if let Some(v) = header_value(&text, "skip") {
                    if v.is_empty() || v.len() > 6 || !v.bytes().all(|b| b.is_ascii_digit()) {
                        return Err("the installer's skip line is unreadable".to_string());
                    }
                    skip = v.parse().ok();
                }
            }
            if label.is_none() {
                label = header_value(&text, "label").map(str::to_string);
            }
            if target.is_none() {
                target = header_value(&text, "targetdir").map(str::to_string);
            }
        }
    }
    let expected = format!(
        "NVIDIA Accelerated Graphics Driver for Linux-{} {version}",
        arch.as_str()
    );
    if label.as_deref() != Some(expected.as_str()) {
        return Err(format!(
            "this installer is not NVIDIA's driver {version} for {}",
            arch.as_str()
        ));
    }
    if !target
        .as_deref()
        .is_some_and(|t| target_dirs(arch, version).iter().any(|d| d == t))
    {
        return Err("the installer's folder name does not match its version".to_string());
    }
    Ok(())
}

/// Takes the wanted libraries out of the `.run` read from `input` and writes
/// them as one frame to `out`. Nothing in the archive runs, and a failure
/// leaves the frame without its trailer.
pub fn unpack<R: Read, W: Write>(
    input: R,
    arch: Arch,
    version: &str,
    want: Want,
    out: &mut W,
) -> Result<(), String> {
    let mut input = BufReader::new(input);
    read_header(&mut input, arch, version)?;
    let mut magic = [0u8; 4];
    if input.read_exact(&mut magic).is_err() || magic != ZSTD_MAGIC {
        return Err(
            "this installer's payload is not zstd (drivers before 535 are not read)".to_string(),
        );
    }
    let decoder = ruzstd::decoding::StreamingDecoder::new(magic.as_slice().chain(&mut input))
        .map_err(|e| format!("the payload is not readable: {e}"))?;
    let mut archive = tar::Archive::new(decoder.take(MAX_TAR_BYTES));
    let wanted = want.libs();
    let io_err = |e: io::Error| format!("the payload is damaged or cut short: {e}");
    let mut seen: Vec<Lib> = Vec::new();
    let mut kept = 0u64;
    let mut count = 0usize;
    writeln!(out, "{FRAME_HEAD}").map_err(|e| format!("the output failed: {e}"))?;
    for entry in archive.entries().map_err(io_err)? {
        let mut entry = entry.map_err(io_err)?;
        count += 1;
        if count > MAX_ENTRIES {
            return Err("the payload has too many entries".to_string());
        }
        let path = entry.path_bytes().into_owned();
        // NVIDIA's own archives start with the folder itself, "./".
        if matches!(path.as_slice(), b"./" | b".") && entry.header().entry_type().is_dir() {
            continue;
        }
        if path.first() == Some(&b'/')
            || path
                .split(|b| *b == b'/')
                .any(|part| part == b".." || part == b".")
        {
            return Err("the payload names a path outside its folder".to_string());
        }
        let Some(lib) = std::str::from_utf8(&path)
            .ok()
            .and_then(|name| Lib::of_file(name, version))
            .filter(|lib| wanted.contains(lib))
        else {
            continue;
        };
        let name = lib.file_name(version);
        if !entry.header().entry_type().is_file() {
            return Err(format!("{name} is not a regular file in the payload"));
        }
        if seen.contains(&lib) {
            return Err(format!("{name} appears twice in the payload"));
        }
        let size = entry.header().size().map_err(io_err)?;
        if size < 64 || size > lib.cap() {
            return Err(format!("{name} has an unexpected size ({size} bytes)"));
        }
        kept += size;
        if kept > MAX_KEPT_BYTES {
            return Err("the libraries together are larger than expected".to_string());
        }
        let mut header = [0u8; 64];
        entry.read_exact(&mut header).map_err(io_err)?;
        check_elf(&header, arch)?;
        writeln!(out, "{name} {size}").map_err(|e| format!("the output failed: {e}"))?;
        out.write_all(&header)
            .map_err(|e| format!("the output failed: {e}"))?;
        let copied = io::copy(&mut (&mut entry).take(size - 64), out).map_err(io_err)?;
        if copied != size - 64 {
            return Err(format!("{name} is cut short in the payload"));
        }
        seen.push(lib);
        if wanted.iter().all(|l| seen.contains(l)) {
            break;
        }
    }
    if let Some(missing) = wanted.iter().find(|l| !seen.contains(l)) {
        return Err(format!(
            "the installer has no {}",
            missing.file_name(version)
        ));
    }
    writeln!(out, "{FRAME_END}").map_err(|e| format!("the output failed: {e}"))?;
    out.flush().map_err(|e| format!("the output failed: {e}"))
}

/// One checked library of a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub lib: Lib,
    pub bytes: Vec<u8>,
}

fn frame_line<R: BufRead>(input: &mut R) -> Result<String, String> {
    let mut line = Vec::new();
    let read = input
        .by_ref()
        .take(MAX_FRAME_LINE as u64 + 1)
        .read_until(b'\n', &mut line)
        .map_err(|e| format!("the unpack answer could not be read: {e}"))?;
    if read == 0 || line.last() != Some(&b'\n') || line.len() > MAX_FRAME_LINE {
        return Err("the unpack answer is cut short".to_string());
    }
    line.pop();
    String::from_utf8(line).map_err(|_| "the unpack answer is unreadable".to_string())
}

/// Reads a frame as the helper accepts it: the head line, each wanted
/// library once (named exactly, within its cap, with an ELF header for
/// `arch`), at most [`MAX_KEPT_BYTES`] together, the trailer, then the end
/// of the stream. Anything else is refused.
pub fn read_frame<R: Read>(
    input: R,
    arch: Arch,
    version: &str,
    want: Want,
) -> Result<Vec<Frame>, String> {
    let mut input = BufReader::new(input);
    if frame_line(&mut input)? != FRAME_HEAD {
        return Err("the unpack answer is not RAST's".to_string());
    }
    let wanted = want.libs();
    let mut frames: Vec<Frame> = Vec::new();
    let mut total = 0u64;
    loop {
        let line = frame_line(&mut input)?;
        if line == FRAME_END {
            break;
        }
        let (name, size) = line
            .split_once(' ')
            .ok_or_else(|| "the unpack answer is unreadable".to_string())?;
        let lib = Lib::of_file(name, version)
            .filter(|l| wanted.contains(l))
            .ok_or_else(|| "the unpack answer names a file that was not asked for".to_string())?;
        if frames.iter().any(|f| f.lib == lib) {
            return Err("the unpack answer names a file twice".to_string());
        }
        let digits_ok =
            !size.is_empty() && size.len() <= 10 && size.bytes().all(|b| b.is_ascii_digit());
        let size: u64 = size
            .parse()
            .ok()
            .filter(|s| digits_ok && (64..=lib.cap()).contains(s))
            .ok_or_else(|| "the unpack answer has an unexpected size".to_string())?;
        total += size;
        if total > MAX_KEPT_BYTES {
            return Err("the unpack answer is larger than expected".to_string());
        }
        let mut bytes = vec![0u8; size as usize];
        input
            .read_exact(&mut bytes)
            .map_err(|_| "the unpack answer is cut short".to_string())?;
        check_elf(&bytes, arch)?;
        frames.push(Frame { lib, bytes });
    }
    let mut rest = [0u8; 1];
    if input.read(&mut rest).map_err(|e| e.to_string())? != 0 {
        return Err("the unpack answer has data after its end".to_string());
    }
    if wanted.iter().any(|l| !frames.iter().any(|f| f.lib == *l)) {
        return Err("the unpack answer lacks a library".to_string());
    }
    Ok(frames)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use super::*;

    pub(crate) const V: &str = "999.1.2";

    /// A shared object stub: an ELF64 header of `machine` and `e_type`, then
    /// `payload` filler.
    pub(crate) fn elf(machine: u16, e_type: u16, size: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; size.max(64)];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[16..18].copy_from_slice(&e_type.to_le_bytes());
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        for (i, b) in bytes.iter_mut().enumerate().skip(64) {
            *b = (i % 251) as u8;
        }
        bytes
    }

    /// A makeself header of `skip - 1` lines for `label` and `target`.
    pub(crate) fn header(skip: usize, label: &str, target: &str) -> Vec<u8> {
        let mut text = String::from("#!/bin/sh\n# This script was generated using Makeself\n");
        text.push_str(&format!("label=\"{label}\"\n"));
        text.push_str("script=\"./nvidia-installer\"\n");
        text.push_str(&format!("targetdir=\"{target}\"\n"));
        text.push_str(&format!("skip={skip}\n"));
        let mut lines = text.lines().count();
        while lines < skip - 1 {
            text.push_str("echo this line is shell text\n");
            lines += 1;
        }
        text.into_bytes()
    }

    pub(crate) fn good_label(arch: &str, version: &str) -> String {
        format!("NVIDIA Accelerated Graphics Driver for Linux-{arch} {version}")
    }

    /// One tar entry of a synthetic payload.
    pub(crate) enum Item<'a> {
        File(&'a str, Vec<u8>),
        Link(&'a str, &'a str),
        Dir(&'a str),
    }

    pub(crate) fn tar_of(items: &[Item]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for item in items {
            let mut header = tar::Header::new_gnu();
            match item {
                Item::File(name, data) => {
                    header.set_size(data.len() as u64);
                    header.set_mode(0o755);
                    header.set_entry_type(tar::EntryType::Regular);
                    set_name(&mut header, name);
                    header.set_cksum();
                    builder.append(&header, data.as_slice()).unwrap();
                }
                Item::Link(name, target) => {
                    header.set_size(0);
                    header.set_entry_type(tar::EntryType::Symlink);
                    set_name(&mut header, name);
                    header.set_link_name(target).unwrap();
                    header.set_cksum();
                    builder.append(&header, io::empty()).unwrap();
                }
                Item::Dir(name) => {
                    header.set_size(0);
                    header.set_entry_type(tar::EntryType::Directory);
                    set_name(&mut header, name);
                    header.set_cksum();
                    builder.append(&header, io::empty()).unwrap();
                }
            }
        }
        builder.into_inner().unwrap()
    }

    /// Writes the name bytes as they are, so tests can name `..` entries.
    fn set_name(header: &mut tar::Header, name: &str) {
        let bytes = header.as_old_mut();
        bytes.name = [0; 100];
        bytes.name[..name.len()].copy_from_slice(name.as_bytes());
    }

    pub(crate) fn zstd_of(data: &[u8]) -> Vec<u8> {
        ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
    }

    pub(crate) fn run_of(arch: &str, version: &str, items: &[Item]) -> Vec<u8> {
        let target = format!("NVIDIA-Linux-{arch}-{version}-no-compat32");
        let mut run = header(20, &good_label(arch, version), &target);
        run.extend(zstd_of(&tar_of(items)));
        run
    }

    pub(crate) fn libs_items(version: &str) -> Vec<Item<'static>> {
        vec![
            Item::Dir("firmware/"),
            Item::File("firmware/gsp.bin", vec![1; 300]),
            Item::File("libGLX_nvidia.so.999.1.2", elf(62, 3, 500)),
            Item::File(
                Box::leak(format!("libnvidia-encode.so.{version}").into_boxed_str()),
                elf(62, 3, 2000),
            ),
            Item::Link("libnvidia-encode.so.1", "libnvidia-encode.so.999.1.2"),
            Item::File(
                Box::leak(format!("libnvcuvid.so.{version}").into_boxed_str()),
                elf(62, 3, 3000),
            ),
            Item::File(
                Box::leak(format!("libcuda.so.{version}").into_boxed_str()),
                elf(62, 3, 4000),
            ),
            Item::File(
                Box::leak(format!("libnvidia-ptxjitcompiler.so.{version}").into_boxed_str()),
                elf(62, 3, 1000),
            ),
        ]
    }

    fn run(bytes: &[u8], want: Want) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        unpack(bytes, Arch::X86_64, V, want, &mut out).map(|_| out)
    }

    fn frames(out: &[u8], want: Want) -> Result<Vec<Frame>, String> {
        read_frame(out, Arch::X86_64, V, want)
    }

    #[test]
    fn a_small_archive_gives_its_libraries() {
        let archive = run_of("x86_64", V, &libs_items(V));
        let out = run(&archive, Want { cuda: false }).unwrap();
        let got = frames(&out, Want { cuda: false }).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].lib, Lib::Encode);
        assert_eq!(got[0].bytes, elf(62, 3, 2000));
        assert_eq!(got[1].lib, Lib::Decode);
        assert_eq!(got[1].bytes, elf(62, 3, 3000));
        // CUDA and its PTX compiler on request.
        let out = run(&archive, Want { cuda: true }).unwrap();
        let got = frames(&out, Want { cuda: true }).unwrap();
        assert_eq!(got.len(), 4);
        assert_eq!(got[2].bytes, elf(62, 3, 4000));
        // The frame answers one want only.
        assert!(frames(&out, Want { cuda: false }).is_err());
    }

    /// The committed archive, made by the system's `zstd` and `tar`
    /// (`tests/fixtures/nvidia/make.sh`): the reader works on real zstd
    /// output, not only on its own encoder's.
    #[test]
    fn the_committed_fixture_unpacks() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/nvidia/NVIDIA-Linux-x86_64-999.1.2.run");
        let file = std::fs::File::open(path).unwrap();
        let mut out = Vec::new();
        unpack(file, Arch::X86_64, V, Want { cuda: true }, &mut out).unwrap();
        let got = frames(&out, Want { cuda: true }).unwrap();
        assert_eq!(got.len(), 4);
        assert!(got.iter().all(|f| f.bytes.len() >= 64));
        let file = std::fs::File::open(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/nvidia/NVIDIA-Linux-x86_64-999.1.2.run"),
        )
        .unwrap();
        // Another architecture or version is refused.
        let mut out = Vec::new();
        assert!(unpack(file, Arch::Aarch64, V, Want::default(), &mut out).is_err());
    }

    #[test]
    fn the_label_and_folder_must_match() {
        let items = libs_items(V);
        let tar = zstd_of(&tar_of(&items));
        let with = |label: &str, target: &str| {
            let mut run = header(20, label, target);
            run.extend(&tar);
            run
        };
        let ok_target = format!("NVIDIA-Linux-x86_64-{V}");
        assert!(run(&with(&good_label("x86_64", V), &ok_target), Want::default()).is_ok());
        for (label, target) in [
            (good_label("x86_64", "999.1.3"), ok_target.clone()),
            (good_label("aarch64", V), ok_target.clone()),
            ("Some other installer".to_string(), ok_target.clone()),
            (
                good_label("x86_64", V),
                "NVIDIA-Linux-x86_64-999.1.3".to_string(),
            ),
            (good_label("x86_64", V), format!("{ok_target}/../x")),
            (good_label("x86_64", V), String::new()),
        ] {
            assert!(
                run(&with(&label, &target), Want::default()).is_err(),
                "{label} {target}"
            );
        }
        // No skip line in the first sixteen lines.
        let mut no_skip = b"#!/bin/sh\n".to_vec();
        for _ in 0..30 {
            no_skip.extend(b"echo\n");
        }
        no_skip.extend(&tar);
        assert!(run(&no_skip, Want::default()).is_err());
        // A header that ends the input.
        assert!(run(
            &header(20, &good_label("x86_64", V), &ok_target),
            Want::default()
        )
        .is_err());
    }

    #[test]
    fn a_header_longer_than_two_mib_is_refused() {
        let line = vec![b'x'; 1024];
        for (skip, wanted) in [("9999999", "unreadable"), ("100000", "too long")] {
            let mut bytes = format!("#!/bin/sh\nskip={skip}\n").into_bytes();
            for _ in 0..2100 {
                bytes.extend(&line);
                bytes.push(b'\n');
            }
            let error = run(&bytes, Want::default()).unwrap_err();
            assert!(error.contains(wanted), "{error}");
        }
        // A skip line that leaves no room for the keys is out of range.
        let mut bytes = b"#!/bin/sh\nskip=5\n".to_vec();
        for _ in 0..30 {
            bytes.extend(b"echo\n");
        }
        assert!(run(&bytes, Want::default())
            .unwrap_err()
            .contains("out of range"));
    }

    #[test]
    fn names_outside_the_list_are_skipped() {
        let mut items = libs_items(V);
        items.insert(
            0,
            Item::File("libnvidia-encode.so.999.1.3", elf(62, 3, 200)),
        );
        items.insert(0, Item::File("usr/libnvcuvid.so.999.1.2", elf(62, 3, 200)));
        items.insert(
            0,
            Item::File("libnvidia-encode.so.999.1.2.bak", elf(62, 3, 200)),
        );
        let out = run(&run_of("x86_64", V, &items), Want::default()).unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        assert_eq!(text.matches("libnvidia-encode.so.").count(), 1, "{text}");
        assert_eq!(frames(&out, Want::default()).unwrap().len(), 2);
        // CUDA files are not kept unless asked for.
        assert!(!text.contains("libcuda"));
    }

    #[test]
    fn links_and_dots_are_refused() {
        let version_link = format!("libnvidia-encode.so.{V}");
        for items in [
            vec![Item::Link(&version_link, "/etc/passwd")],
            vec![Item::Dir(&version_link)],
            vec![Item::File("../libnvcuvid.so.999.1.2", elf(62, 3, 100))],
            vec![Item::File("./libnvcuvid.so.999.1.2", elf(62, 3, 100))],
            vec![Item::File("firmware/../x", vec![0; 10])],
            vec![Item::File("/abs/libnvcuvid.so.999.1.2", elf(62, 3, 100))],
        ] {
            let mut all = items;
            all.extend(libs_items(V));
            assert!(run(&run_of("x86_64", V, &all), Want::default()).is_err());
        }
        // The archive's own folder entry, as NVIDIA's installers carry it,
        // is passed over; the libraries after it are kept.
        let mut items = vec![Item::Dir("./")];
        items.extend(libs_items(V));
        let out = run(&run_of("x86_64", V, &items), Want::default())
            .expect("the folder entry is passed over");
        assert_eq!(frames(&out, Want::default()).unwrap().len(), 2);
        // The same name twice.
        let mut items = vec![Item::File(&version_link, elf(62, 3, 100))];
        items.extend(libs_items(V));
        let error = run(&run_of("x86_64", V, &items), Want::default()).unwrap_err();
        assert!(error.contains("twice"), "{error}");
    }

    #[test]
    fn oversized_files_are_refused() {
        let big = vec![Item::File(
            Box::leak(format!("libnvidia-encode.so.{V}").into_boxed_str()),
            elf(62, 3, 16 * 1024 * 1024 + 1),
        )];
        let mut items = big;
        items.extend(libs_items(V).into_iter().skip(5));
        let error = run(&run_of("x86_64", V, &items), Want::default()).unwrap_err();
        assert!(error.contains("unexpected size"), "{error}");
        // Too small to hold a header.
        let items = vec![Item::File(
            Box::leak(format!("libnvidia-encode.so.{V}").into_boxed_str()),
            vec![0x7f; 10],
        )];
        assert!(run(&run_of("x86_64", V, &items), Want::default()).is_err());
    }

    #[test]
    fn a_missing_library_fails() {
        let items: Vec<Item> = libs_items(V)
            .into_iter()
            .filter(|i| !matches!(i, Item::File(n, _) if n.starts_with("libnvcuvid")))
            .collect();
        let mut out = Vec::new();
        let error = unpack(
            run_of("x86_64", V, &items).as_slice(),
            Arch::X86_64,
            V,
            Want::default(),
            &mut out,
        )
        .unwrap_err();
        assert!(error.contains("libnvcuvid.so.999.1.2"), "{error}");
        // The frame has no trailer, so a reader refuses it.
        assert!(!String::from_utf8_lossy(&out).ends_with("END\n"));
        assert!(frames(&out, Want::default()).is_err());
        // CUDA wanted but absent.
        let items: Vec<Item> = libs_items(V).into_iter().take(5).collect();
        assert!(run(&run_of("x86_64", V, &items), Want { cuda: true }).is_err());
    }

    #[test]
    fn xz_and_other_payloads_are_refused() {
        let target = format!("NVIDIA-Linux-x86_64-{V}");
        for payload in [
            vec![0xfd, b'7', b'z', b'X', b'Z', 0, 1, 2, 3],
            b"\x1f\x8b\x08\0 gzip".to_vec(),
            b"plain text".to_vec(),
            Vec::new(),
        ] {
            let mut run_bytes = header(20, &good_label("x86_64", V), &target);
            run_bytes.extend(payload);
            let error = run(&run_bytes, Want::default()).unwrap_err();
            assert!(error.contains("not zstd"), "{error}");
        }
    }

    #[test]
    fn truncated_streams_fail() {
        let archive = run_of("x86_64", V, &libs_items(V));
        let target = format!("NVIDIA-Linux-x86_64-{V}-no-compat32");
        let tar_start = header(20, &good_label("x86_64", V), &target).len();
        let middle = tar_start + (archive.len() - tar_start) / 2;
        for cut in [middle, tar_start + 30, tar_start + 4, tar_start + 1] {
            let mut out = Vec::new();
            let result = unpack(
                &archive[..cut],
                Arch::X86_64,
                V,
                Want { cuda: true },
                &mut out,
            );
            assert!(result.is_err(), "cut at {cut}");
            assert!(frames(&out, Want { cuda: true }).is_err());
        }
    }

    #[test]
    fn non_elf_and_other_machines_are_refused() {
        for bad in [
            elf(183, 3, 200),
            elf(62, 2, 200),
            {
                let mut e = elf(62, 3, 200);
                e[4] = 1;
                e
            },
            {
                let mut e = elf(62, 3, 200);
                e[5] = 2;
                e
            },
            vec![b'M'; 200],
        ] {
            let mut items = vec![Item::File(
                Box::leak(format!("libnvidia-encode.so.{V}").into_boxed_str()),
                bad,
            )];
            items.extend(libs_items(V).into_iter().skip(5));
            let error = run(&run_of("x86_64", V, &items), Want::default()).unwrap_err();
            assert!(error.contains("not a shared object"), "{error}");
        }
        // The same stub is right for aarch64.
        let mut items = vec![
            Item::File(
                Box::leak(format!("libnvidia-encode.so.{V}").into_boxed_str()),
                elf(183, 3, 200),
            ),
            Item::File(
                Box::leak(format!("libnvcuvid.so.{V}").into_boxed_str()),
                elf(183, 3, 200),
            ),
        ];
        items.reverse();
        let mut out = Vec::new();
        unpack(
            run_of("aarch64", V, &items).as_slice(),
            Arch::Aarch64,
            V,
            Want::default(),
            &mut out,
        )
        .unwrap();
        assert!(read_frame(out.as_slice(), Arch::Aarch64, V, Want::default()).is_ok());
        assert!(read_frame(out.as_slice(), Arch::X86_64, V, Want::default()).is_err());
    }

    #[test]
    fn the_frame_is_strict() {
        let archive = run_of("x86_64", V, &libs_items(V));
        let good = run(&archive, Want::default()).unwrap();
        assert!(frames(&good, Want::default()).is_ok());
        let enc = format!("libnvidia-encode.so.{V} 2000\n");
        let dec = format!("libnvcuvid.so.{V} 3000\n");
        let mut cases: Vec<Vec<u8>> = Vec::new();
        let body = |name_line: &str, bytes: Vec<u8>| {
            let mut f = Vec::new();
            f.extend(name_line.as_bytes());
            f.extend(bytes);
            f
        };
        // A wrong head, no head, no trailer, data after the trailer.
        let mut c = b"RAST-NVIDIA-LIBS 2\n".to_vec();
        c.extend(&good[good.iter().position(|b| *b == b'\n').unwrap() + 1..]);
        cases.push(c);
        cases.push(good[good.iter().position(|b| *b == b'\n').unwrap() + 1..].to_vec());
        cases.push(good[..good.len() - 4].to_vec());
        let mut c = good.clone();
        c.push(b'x');
        cases.push(c);
        // A name not asked for, a name twice, a size over the cap, a size
        // that is not digits, a short body, a missing library.
        let mut c = format!("{FRAME_HEAD}\n").into_bytes();
        c.extend(body(&format!("libcuda.so.{V} 200\n"), elf(62, 3, 200)));
        cases.push(c);
        let mut c = format!("{FRAME_HEAD}\n").into_bytes();
        c.extend(body(&enc, elf(62, 3, 2000)));
        c.extend(body(&enc, elf(62, 3, 2000)));
        cases.push(c);
        let mut c = format!("{FRAME_HEAD}\n").into_bytes();
        c.extend(body(
            &format!("libnvidia-encode.so.{V} 99999999\n"),
            vec![0; 10],
        ));
        cases.push(c);
        let mut c = format!("{FRAME_HEAD}\n").into_bytes();
        c.extend(body(
            &format!("libnvidia-encode.so.{V} +2000\n"),
            elf(62, 3, 2000),
        ));
        cases.push(c);
        let mut c = format!("{FRAME_HEAD}\n").into_bytes();
        c.extend(body(&enc, elf(62, 3, 100)));
        cases.push(c);
        let mut c = format!("{FRAME_HEAD}\n").into_bytes();
        c.extend(body(&enc, elf(62, 3, 2000)));
        c.extend(format!("{FRAME_END}\n").bytes());
        cases.push(c);
        // The bytes are not an ELF again at the receiving end.
        let mut c = format!("{FRAME_HEAD}\n").into_bytes();
        c.extend(body(&enc, vec![0; 2000]));
        c.extend(body(&dec, elf(62, 3, 3000)));
        c.extend(format!("{FRAME_END}\n").bytes());
        cases.push(c);
        for (n, case) in cases.iter().enumerate() {
            assert!(frames(case, Want::default()).is_err(), "case {n}");
        }
    }
}
