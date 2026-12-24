//! Turns a fragmented MP4 into a regular one, in place. Recordings are written fragmented, so a
//! file left by a crash or a power cut still plays up to its last fragment; on a normal stop it
//! becomes a regular MP4, which every editor opens. The audio and video data stay where they are:
//! a full index (`moov`) is written at the end, and one small write over the empty `moov` at the
//! start turns all from there to the new index, the fragments with their own indexes (`moof`)
//! included, into one box of data (`mdat`), where only what the full index points to is read.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

/// Converts the finished fragmented MP4 at `path`; a file that is not fragmented is left as it is.
pub fn defragment(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    convert(&mut file, false).map(|_| ())
}

/// Converts a recording whose writing stopped partway (a crash, a power cut), keeping every whole
/// fragment. Returns whether it was fragmented: a finished recording is already regular. Fails
/// with `WouldBlock` while another obs-lite still writes it: on Linux it holds a lock on the file
/// until then; on Windows the file cannot be opened without sharing it while it is open for
/// writing elsewhere.
pub fn repair(path: &Path) -> io::Result<bool> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 1); // FILE_SHARE_READ
    let mut file = options.open(path).map_err(|e| {
        // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION.
        if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) { io::ErrorKind::WouldBlock.into() } else { e }
    })?;
    // A file system without locks gives another error: the writers go on without one too.
    if let Err(std::fs::TryLockError::WouldBlock) = file.try_lock() {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    convert(&mut file, true)
}

/// What converting needs of a file besides reading and writing.
pub(crate) trait Storage: Read + Write + Seek {
    fn truncate(&mut self, len: u64) -> io::Result<()>;
    /// Puts what was written so far on the disk. The system may otherwise write the small
    /// in-place changes before the new index at the end, and a power cut between them would
    /// leave a file with no index at all.
    fn sync(&mut self) -> io::Result<()>;
}

impl Storage for File {
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.set_len(len)
    }

    fn sync(&mut self) -> io::Result<()> {
        #[cfg(not(target_os = "macos"))]
        {
            self.sync_data()
        }
        // On macOS `sync_data` asks the drive to write everything down (F_FULLFSYNC), which
        // some network shares do not know: a plain fsync is then the most there is.
        #[cfg(target_os = "macos")]
        {
            self.sync_data().or_else(|_| match unsafe { libc::fsync(std::os::fd::AsRawFd::as_raw_fd(self)) } {
                0 => Ok(()),
                _ => Err(io::Error::last_os_error()),
            })
        }
    }
}

/// A file in memory, for the tests and the fuzz target.
#[cfg(any(test, fuzzing))]
impl Storage for io::Cursor<Vec<u8>> {
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.get_mut().truncate(len as usize);
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The start-up repair of a file held in memory, for the fuzz target in `fuzz/` (which builds
/// with `--cfg fuzzing`) and the tests of our own writer (`fmp4`).
#[cfg(any(fuzzing, all(test, any(windows, target_os = "macos"))))]
pub fn repair_in_memory(file: Vec<u8>) -> io::Result<bool> {
    convert(&mut io::Cursor::new(file), true)
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("fragmented MP4: {what}"))
}

/// A box's place in the file.
struct Header {
    start: u64,
    size: u64,
    /// 8, or 16 with a 64-bit size.
    head: u64,
    kind: [u8; 4],
}

/// The most read of an index box (`moov`, `moof`): far more than a day of recording needs, and
/// a damaged size does not make obs-lite ask for all the memory there is.
const MAX_INDEX: u64 = 1 << 30;

impl Header {
    fn read(r: &mut (impl Read + Seek), start: u64, end: u64) -> io::Result<Self> {
        r.seek(SeekFrom::Start(start))?;
        let mut head = [0u8; 8];
        r.read_exact(&mut head)?;
        let kind = [head[4], head[5], head[6], head[7]];
        let (size, len) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            // "To the end of the file": obs-lite's recordings have none. What a power cut can
            // leave at the end reads as one (zeros), and an index written after it would be
            // inside it, where no player looks.
            0 => return Err(invalid("box of unknown size")),
            1 => {
                let mut large = [0u8; 8];
                r.read_exact(&mut large)?;
                (u64::from_be_bytes(large), 16)
            }
            n => (u64::from(n), 8),
        };
        if size < len {
            return Err(invalid("bad box size"));
        }
        if start.checked_add(size).is_none_or(|box_end| box_end > end) {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "box past the end of the file"));
        }
        Ok(Self { start, size, head: len, kind })
    }

    fn read_body(&self, r: &mut (impl Read + Seek)) -> io::Result<Vec<u8>> {
        let len = self.size - self.head;
        if len > MAX_INDEX {
            return Err(invalid("index too big"));
        }
        r.seek(SeekFrom::Start(self.start + self.head))?;
        let mut body = vec![0; len as usize];
        r.read_exact(&mut body)?;
        Ok(body)
    }
}

/// Whether a fragment (`moof` with its `mfhd` first) starts after the box at `from`, before `to`:
/// then that box is not the unfinished last one but a damaged one with the rest of the
/// recording after it.
fn fragment_after(r: &mut (impl Read + Seek), from: u64, to: u64) -> io::Result<bool> {
    // Past the type of the box at `from`, which may be the last fragment cut short.
    let from = from + 8;
    if from >= to {
        return Ok(false);
    }
    r.seek(SeekFrom::Start(from))?;
    let mut left = to - from;
    let mut window = Vec::new();
    let mut chunk = vec![0; 1 << 16];
    while left > 0 {
        let n = chunk.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        r.read_exact(&mut chunk[..n])?;
        left -= n as u64;
        window.extend_from_slice(&chunk[..n]);
        if window.windows(12).any(|w| &w[..4] == b"moof" && &w[8..] == b"mfhd") {
            return Ok(true);
        }
        // What may be the start of one cut by the end of this chunk.
        window.drain(..window.len().saturating_sub(11));
    }
    Ok(false)
}

/// A box of the index, kept as bytes except for the containers that are rebuilt.
#[derive(Clone)]
enum Node {
    Leaf([u8; 4], Vec<u8>),
    Container([u8; 4], Vec<Node>),
}

const CONTAINERS: [&[u8; 4]; 5] = [b"moov", b"trak", b"mdia", b"minf", b"stbl"];

fn parse(data: &[u8]) -> io::Result<Vec<Node>> {
    parse_within(data, CONTAINERS.len())
}

/// `depth`: how many containers deep it may still go (a real index nests them no deeper than
/// `CONTAINERS` lists them; a damaged one could nest them until the stack runs out).
fn parse_within(mut data: &[u8], depth: usize) -> io::Result<Vec<Node>> {
    let mut nodes = Vec::new();
    while data.len() >= 8 {
        let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        if size < 8 || size > data.len() {
            return Err(invalid("bad box in the index"));
        }
        let kind: [u8; 4] = data[4..8].try_into().unwrap();
        let body = &data[8..size];
        nodes.push(if CONTAINERS.contains(&&kind) {
            let depth = depth.checked_sub(1).ok_or_else(|| invalid("index nested too deep"))?;
            Node::Container(kind, parse_within(body, depth)?)
        } else {
            Node::Leaf(kind, body.to_vec())
        });
        data = &data[size..];
    }
    Ok(nodes)
}

fn serialize(nodes: &[Node], out: &mut Vec<u8>) {
    for node in nodes {
        let start = out.len();
        out.extend_from_slice(&[0; 4]);
        match node {
            Node::Leaf(kind, body) => {
                out.extend_from_slice(kind);
                out.extend_from_slice(body);
            }
            Node::Container(kind, children) => {
                out.extend_from_slice(kind);
                serialize(children, out);
            }
        }
        let size = (out.len() - start) as u32;
        out[start..start + 4].copy_from_slice(&size.to_be_bytes());
    }
}

fn find<'a>(nodes: &'a [Node], kind: &[u8; 4]) -> Option<&'a Node> {
    nodes.iter().find(|n| matches!(n, Node::Leaf(k, _) | Node::Container(k, _) if k == kind))
}

fn leaf<'a>(nodes: &'a [Node], kind: &[u8; 4]) -> io::Result<&'a [u8]> {
    match find(nodes, kind) {
        Some(Node::Leaf(_, body)) => Ok(body),
        _ => Err(invalid("missing box")),
    }
}

fn children<'a>(nodes: &'a [Node], kind: &[u8; 4]) -> io::Result<&'a [Node]> {
    match find(nodes, kind) {
        Some(Node::Container(_, c)) => Ok(c),
        _ => Err(invalid("missing box")),
    }
}

fn u32_at(data: &[u8], at: usize) -> io::Result<u32> {
    data.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).ok_or_else(|| invalid("short box"))
}

fn u64_at(data: &[u8], at: usize) -> io::Result<u64> {
    data.get(at..at + 8).map(|b| u64::from_be_bytes(b.try_into().unwrap())).ok_or_else(|| invalid("short box"))
}

/// `mvhd`, `mdhd` and `tkhd` share a layout: version and flags, two dates (4 or 8 bytes each),
/// `between` bytes (a timescale, or a track id and a reserved word), then the duration.
fn duration_at(body: &[u8], between: usize) -> io::Result<usize> {
    match body.first() {
        Some(1) => Ok(20 + between),
        Some(_) => Ok(12 + between),
        None => Err(invalid("short box")),
    }
}

/// The timescale of an `mvhd` or `mdhd`.
fn timescale(body: &[u8]) -> io::Result<u32> {
    u32_at(body, duration_at(body, 0)?)
}

/// Sets the duration of an `mvhd`/`mdhd` (`between` 4) or `tkhd` (`between` 8), moving a
/// version 0 box to version 1 if the duration does not fit in 32 bits.
fn set_duration(body: &mut Vec<u8>, between: usize, duration: u64) -> io::Result<()> {
    let at = duration_at(body, between)?;
    let wide = body[0] == 1;
    if body.len() < at + if wide { 8 } else { 4 } {
        return Err(invalid("short box"));
    }
    if !wide && duration > u64::from(u32::MAX) {
        let mut v1 = vec![1, body[1], body[2], body[3]];
        v1.extend_from_slice(&u64::from(u32::from_be_bytes(body[4..8].try_into().unwrap())).to_be_bytes());
        v1.extend_from_slice(&u64::from(u32::from_be_bytes(body[8..12].try_into().unwrap())).to_be_bytes());
        v1.extend_from_slice(&body[12..12 + between]);
        v1.extend_from_slice(&[0; 8]);
        v1.extend_from_slice(&body[16 + between..]);
        *body = v1;
    }
    let at = duration_at(body, between)?;
    if body[0] == 1 {
        body[at..at + 8].copy_from_slice(&duration.to_be_bytes());
    } else {
        body[at..at + 4].copy_from_slice(&(duration as u32).to_be_bytes());
    }
    Ok(())
}

#[derive(Clone, Copy, Default)]
struct Defaults {
    description: u32,
    duration: u32,
    size: u32,
    flags: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sample {
    size: u32,
    duration: u32,
    sync: bool,
    /// Composition time offset.
    offset: i64,
}

/// A run of one track's samples stored back to back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Chunk {
    position: u64,
    samples: u32,
    description: u32,
}

#[derive(Default)]
struct Track {
    id: u32,
    defaults: Defaults,
    samples: Vec<Sample>,
    chunks: Vec<Chunk>,
}

/// A sample is a sync sample unless its flags say "non-sync" (`sample_is_non_sync_sample`).
fn is_sync(flags: u32) -> bool {
    flags & 0x1_0000 == 0
}

/// Reads one `moof` (starting at `start`) into the tracks' samples and chunks. Fails if a
/// sample's data is not all before `end`.
fn read_fragment(moof: &[u8], start: u64, end: u64, tracks: &mut [Track]) -> io::Result<()> {
    let past_end = || invalid("samples past the end of the file");
    // Where the previous track's data ended: the default start of the next one's.
    let mut data_end = start;
    for node in parse(moof)? {
        let Node::Leaf(kind, traf) = node else { continue };
        if &kind != b"traf" {
            continue;
        }
        let traf = parse(&traf)?;
        let tfhd = leaf(&traf, b"tfhd")?;
        let flags = u32_at(tfhd, 0)? & 0xFF_FFFF;
        let id = u32_at(tfhd, 4)?;
        let track = tracks.iter_mut().find(|t| t.id == id).ok_or_else(|| invalid("fragment of an unknown track"))?;
        let mut at = 8;
        let mut field = |present: bool, wide: bool| -> io::Result<Option<u64>> {
            if !present {
                return Ok(None);
            }
            let value = if wide { u64_at(tfhd, at)? } else { u64::from(u32_at(tfhd, at)?) };
            at += if wide { 8 } else { 4 };
            Ok(Some(value))
        };
        // Media Foundation gives every track's data position; GStreamer leaves it to the
        // default: the `moof` for the first track, then where the previous track's data ended.
        let base = match field(flags & 0x1 != 0, true)? {
            Some(base) => base,
            None if flags & 0x2_0000 != 0 => start,
            None => data_end,
        };
        let d = track.defaults;
        let defaults = Defaults {
            description: field(flags & 0x2 != 0, false)?.map_or(d.description, |v| v as u32),
            duration: field(flags & 0x8 != 0, false)?.map_or(d.duration, |v| v as u32),
            size: field(flags & 0x10 != 0, false)?.map_or(d.size, |v| v as u32),
            flags: field(flags & 0x20 != 0, false)?.map_or(d.flags, |v| v as u32),
        };
        let mut position = base;
        for node in &traf {
            let Node::Leaf(kind, trun) = node else { continue };
            if kind != b"trun" {
                continue;
            }
            let version_flags = u32_at(trun, 0)?;
            let (signed, flags) = (version_flags >> 24 == 1, version_flags & 0xFF_FFFF);
            let count = u32_at(trun, 4)?;
            let mut at = 8;
            if flags & 0x1 != 0 {
                position = base.checked_add_signed(i64::from(u32_at(trun, at)? as i32)).ok_or_else(|| invalid("bad data offset"))?;
                at += 4;
            }
            let mut first_flags = None;
            if flags & 0x4 != 0 {
                first_flags = Some(u32_at(trun, at)?);
                at += 4;
            }
            // Checked before reading them, so that a damaged count cannot make billions of them:
            // samples given one by one must all be in the box, and samples all of the default
            // size must all fit in the file.
            let per_sample = [0x100, 0x200, 0x400, 0x800].iter().filter(|&&f| flags & f != 0).count() as u64 * 4;
            if u64::from(count) * per_sample > (trun.len().saturating_sub(at)) as u64 {
                return Err(invalid("short box"));
            }
            if flags & 0x200 == 0
                && count > 0
                && (defaults.size == 0 || u64::from(count) * u64::from(defaults.size) > end.saturating_sub(position))
            {
                return Err(past_end());
            }
            let chunk_start = position;
            for i in 0..count {
                let mut next = |present: bool, default: u32| -> io::Result<u32> {
                    if !present {
                        return Ok(default);
                    }
                    let value = u32_at(trun, at)?;
                    at += 4;
                    Ok(value)
                };
                let duration = next(flags & 0x100 != 0, defaults.duration)?;
                let size = next(flags & 0x200 != 0, defaults.size)?;
                let sample_flags = next(flags & 0x400 != 0, defaults.flags)?;
                let offset = next(flags & 0x800 != 0, 0)?;
                let sample_flags = if i == 0 { first_flags.unwrap_or(sample_flags) } else { sample_flags };
                let offset = if signed { i64::from(offset as i32) } else { i64::from(offset) };
                track.samples.push(Sample { size, duration, sync: is_sync(sample_flags), offset });
                position = position.checked_add(u64::from(size)).filter(|&p| p <= end).ok_or_else(past_end)?;
            }
            if count > 0 {
                track.chunks.push(Chunk { position: chunk_start, samples: count, description: defaults.description.max(1) });
            }
        }
        data_end = position;
    }
    Ok(())
}

fn full_box(kind: &[u8; 4], version: u8, body: &[u8]) -> Node {
    let mut data = vec![version, 0, 0, 0];
    data.extend_from_slice(body);
    Node::Leaf(*kind, data)
}

/// Run-length entries of a sequence.
fn runs<T: PartialEq + Copy>(values: impl Iterator<Item = T>) -> Vec<(u32, T)> {
    let mut out: Vec<(u32, T)> = Vec::new();
    for v in values {
        match out.last_mut() {
            Some((n, last)) if *last == v => *n += 1,
            _ => out.push((1, v)),
        }
    }
    out
}

/// The sample tables that replace a track's empty ones.
fn tables(track: &Track) -> Vec<Node> {
    let samples = &track.samples;
    let mut nodes = Vec::new();
    let mut body = Vec::new();
    let stts = runs(samples.iter().map(|s| s.duration));
    body.extend_from_slice(&(stts.len() as u32).to_be_bytes());
    for (count, delta) in stts {
        body.extend_from_slice(&count.to_be_bytes());
        body.extend_from_slice(&delta.to_be_bytes());
    }
    nodes.push(full_box(b"stts", 0, &body));

    if samples.iter().any(|s| s.offset != 0) {
        let ctts = runs(samples.iter().map(|s| s.offset));
        let mut body = (ctts.len() as u32).to_be_bytes().to_vec();
        for (count, offset) in &ctts {
            body.extend_from_slice(&count.to_be_bytes());
            body.extend_from_slice(&(*offset as u32).to_be_bytes());
        }
        nodes.push(full_box(b"ctts", u8::from(ctts.iter().any(|(_, o)| *o < 0)), &body));
    }

    if samples.iter().any(|s| !s.sync) {
        let sync: Vec<u32> = (1..).zip(samples).filter(|(_, s)| s.sync).map(|(n, _)| n).collect();
        let mut body = (sync.len() as u32).to_be_bytes().to_vec();
        sync.iter().for_each(|n| body.extend_from_slice(&n.to_be_bytes()));
        nodes.push(full_box(b"stss", 0, &body));
    }

    let mut body = Vec::new();
    let first = samples.first().map_or(0, |s| s.size);
    if samples.iter().all(|s| s.size == first) {
        body.extend_from_slice(&first.to_be_bytes());
        body.extend_from_slice(&(samples.len() as u32).to_be_bytes());
    } else {
        body.extend_from_slice(&0u32.to_be_bytes());
        body.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        samples.iter().for_each(|s| body.extend_from_slice(&s.size.to_be_bytes()));
    }
    nodes.push(full_box(b"stsz", 0, &body));

    let mut entries: Vec<(u32, u32, u32)> = Vec::new();
    for (n, c) in (1..).zip(&track.chunks) {
        if entries.last().is_none_or(|&(_, samples, description)| (samples, description) != (c.samples, c.description)) {
            entries.push((n, c.samples, c.description));
        }
    }
    let mut body = (entries.len() as u32).to_be_bytes().to_vec();
    for (first, samples, description) in entries {
        [first, samples, description].iter().for_each(|v| body.extend_from_slice(&v.to_be_bytes()));
    }
    nodes.push(full_box(b"stsc", 0, &body));

    let mut body = (track.chunks.len() as u32).to_be_bytes().to_vec();
    if track.chunks.iter().any(|c| c.position > u64::from(u32::MAX)) {
        track.chunks.iter().for_each(|c| body.extend_from_slice(&c.position.to_be_bytes()));
        nodes.push(full_box(b"co64", 0, &body));
    } else {
        track.chunks.iter().for_each(|c| body.extend_from_slice(&(c.position as u32).to_be_bytes()));
        nodes.push(full_box(b"stco", 0, &body));
    }
    nodes
}

/// The full `moov` for the fragments read into `tracks`, from the initial (empty) one.
fn full_index(init: Vec<Node>, tracks: &[Track]) -> io::Result<Vec<u8>> {
    let movie_scale = u64::from(timescale(leaf(&init, b"mvhd")?)?.max(1));
    let mut movie_duration = 0;
    let mut moov = Vec::new();
    let mut traks = tracks.iter();
    // Several audio tracks (each source, then the mix) are alternatives of each other, with the
    // last one, the mix, the default; one audio track is left as it is.
    let sound: Vec<usize> = init.iter().enumerate().filter(|(_, n)| is_sound(n)).map(|(i, _)| i).collect();
    let alternatives = if sound.len() > 1 { sound.clone() } else { Vec::new() };
    for (i, node) in init.into_iter().enumerate() {
        match node {
            Node::Leaf(kind, _) if &kind == b"mvex" => {}
            Node::Container(kind, mut trak) if &kind == b"trak" => {
                if alternatives.contains(&i) {
                    set_alternative(&mut trak, Some(&i) == alternatives.last())?;
                }
                let track = traks.next().ok_or_else(|| invalid("track count"))?;
                let media_scale = u64::from(timescale(leaf(children(&trak, b"mdia")?, b"mdhd")?)?.max(1));
                let duration: u64 = track.samples.iter().map(|s| u64::from(s.duration)).sum();
                let in_movie = duration.checked_mul(movie_scale).ok_or_else(|| invalid("duration too long"))?.div_ceil(media_scale);
                movie_duration = movie_duration.max(in_movie);
                moov.push(Node::Container(kind, rebuild_trak(trak, track, duration, in_movie)?));
            }
            other => moov.push(other),
        }
    }
    for node in &mut moov {
        if let Node::Leaf(kind, body) = node
            && kind == b"mvhd"
        {
            set_duration(body, 4, movie_duration)?;
        }
    }
    let mut out = Vec::new();
    serialize(&[Node::Container(*b"moov", moov)], &mut out);
    Ok(out)
}

/// Whether `node` is a sound track (`hdlr` of type `soun`).
fn is_sound(node: &Node) -> bool {
    let Node::Container(kind, trak) = node else { return false };
    kind == b"trak"
        && children(trak, b"mdia").and_then(|mdia| leaf(mdia, b"hdlr")).is_ok_and(|hdlr| hdlr.get(8..12) == Some(&b"soun"[..]))
}

/// Puts a track in alternate group 1, enabled (played by default) or not; still in the movie.
fn set_alternative(trak: &mut [Node], enabled: bool) -> io::Result<()> {
    for node in trak {
        if let Node::Leaf(kind, body) = node
            && kind == b"tkhd"
        {
            // After the version and flags: times, id, reserved, duration, reserved, layer.
            let group_at = if body.first() == Some(&1) { 4 + 8 + 8 + 4 + 4 + 8 + 8 + 2 } else { 4 + 4 + 4 + 4 + 4 + 4 + 8 + 2 };
            if body.len() < group_at + 2 {
                return Err(invalid("tkhd too short"));
            }
            // Flags: 1 enabled, 2 in the movie.
            body[3] = if enabled { 3 } else { 2 };
            body[group_at..group_at + 2].copy_from_slice(&1u16.to_be_bytes());
        }
    }
    Ok(())
}

fn rebuild_trak(trak: Vec<Node>, track: &Track, duration: u64, in_movie: u64) -> io::Result<Vec<Node>> {
    trak.into_iter()
        .map(|node| match node {
            Node::Leaf(kind, mut body) if &kind == b"tkhd" => {
                set_duration(&mut body, 8, in_movie)?;
                Ok(Node::Leaf(kind, body))
            }
            Node::Container(kind, mdia) if &kind == b"mdia" => Ok(Node::Container(
                kind,
                mdia.into_iter()
                    .map(|node| match node {
                        Node::Leaf(kind, mut body) if &kind == b"mdhd" => {
                            set_duration(&mut body, 4, duration)?;
                            Ok(Node::Leaf(kind, body))
                        }
                        Node::Container(kind, minf) if &kind == b"minf" => Ok(Node::Container(
                            kind,
                            minf.into_iter()
                                .map(|node| match node {
                                    Node::Container(kind, stbl) if &kind == b"stbl" => {
                                        let mut stbl: Vec<Node> =
                                            stbl.into_iter().filter(|n| matches!(n, Node::Leaf(k, _) if k == b"stsd")).collect();
                                        stbl.extend(tables(track));
                                        Node::Container(kind, stbl)
                                    }
                                    other => other,
                                })
                                .collect(),
                        )),
                        other => Ok(other),
                    })
                    .collect::<io::Result<_>>()?,
            )),
            other => Ok(other),
        })
        .collect()
}

/// Makes everything between two boxes one box of data (`mdat`), which starts where the box at
/// `from` did and ends at the full index, at `index`. A single write within a disk sector: a power
/// cut leaves the file either as it was, or converted.
fn cover(file: &mut impl Storage, from: u64, index: u64) -> io::Result<()> {
    // Size 1: the real one follows the type, in 64 bits.
    let mut header = [0, 0, 0, 1, b'm', b'd', b'a', b't', 0, 0, 0, 0, 0, 0, 0, 0];
    header[8..].copy_from_slice(&(index - from).to_be_bytes());
    file.seek(SeekFrom::Start(from))?;
    file.write_all(&header)?;
    file.sync()
}

/// Converts in place, returning whether the file was fragmented. With `cut_short`, a file whose
/// writing stopped partway is accepted: its unfinished last box, and its last fragment if its
/// data is not all there, are dropped. Damage before that is refused, leaving the file as it was:
/// what comes after it is still there for a recovery tool. Nothing is written before the file
/// has been read through.
fn convert(file: &mut impl Storage, cut_short: bool) -> io::Result<bool> {
    let len = file.seek(SeekFrom::End(0))?;
    let mut top: Vec<Header> = Vec::new();
    let mut end = 0;
    while end < len {
        match Header::read(file, end, len) {
            // A moov after the fragments that does not parse is an index whose writing stopped
            // partway (a full disk): what follows is left over from the old one.
            Ok(header)
                if cut_short
                    && &header.kind == b"moov"
                    && top.iter().any(|h| &h.kind == b"moof")
                    && header.read_body(file).ok().is_none_or(|b| parse(&b).is_err()) =>
            {
                break;
            }
            Ok(header) => {
                end += header.size;
                top.push(header);
            }
            // The unfinished last box; or what was left over after an index whose writing
            // stopped before the file was cut after it, which may start like no box at all.
            Err(e) if cut_short && !top.is_empty() && matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData) => break,
            Err(e) => return Err(e),
        }
    }
    if !top.iter().any(|h| &h.kind == b"moof") {
        return Ok(false);
    }
    // Nothing past the last whole box is kept (the new index goes over it, and the file is cut
    // after the index), so it must be what is left of the last box, not a damaged one followed by
    // the rest of the recording.
    if end < len && fragment_after(file, end, len)? {
        return Err(invalid("damaged before its end"));
    }
    // The initial moov comes before the fragments; a moov after them is a full index.
    let first_moof = top.iter().position(|h| &h.kind == b"moof").expect("checked above");
    let init_header = top[..first_moof].iter().find(|h| &h.kind == b"moov");
    // A conversion that was interrupted (obs-lite stopped, or the power went) may have written the
    // full index after the fragments, or parts of it: it is made again over it. Up to 0.9.13 the
    // initial moov and then each fragment's index became padding, one by one. Without the initial
    // one, the full index was on the disk before it: only the fragments left are hidden, rather
    // than adding a second index made from them.
    let indexed = top[first_moof..].iter().find(|h| &h.kind == b"moov" && h.read_body(file).is_ok_and(|b| parse(&b).is_ok()));
    if let (Some(index), None) = (indexed, init_header) {
        if end < len {
            file.truncate(end)?;
        }
        cover(file, top[first_moof].start, index.start)?;
        return Ok(true);
    }
    let init_header = init_header.ok_or_else(|| invalid("no moov"))?;
    let init = parse(&init_header.read_body(file)?)?;

    let mut tracks = Vec::new();
    for node in &init {
        if let Node::Container(kind, trak) = node
            && kind == b"trak"
        {
            let tkhd = leaf(trak, b"tkhd")?;
            let id_at = if tkhd.first() == Some(&1) { 20 } else { 12 };
            tracks.push(Track { id: u32_at(tkhd, id_at)?, ..Track::default() });
        }
    }
    if let Ok(mvex) = leaf(&init, b"mvex") {
        for node in parse(mvex)? {
            if let Node::Leaf(kind, trex) = node
                && &kind == b"trex"
            {
                let id = u32_at(&trex, 4)?;
                if let Some(track) = tracks.iter_mut().find(|t| t.id == id) {
                    track.defaults =
                        Defaults { description: u32_at(&trex, 8)?, duration: u32_at(&trex, 12)?, size: u32_at(&trex, 16)?, flags: u32_at(&trex, 20)? };
                }
            }
        }
    }
    // The new index goes over the one a stopped conversion left, or where the fragment index
    // (`mfra`) was, if it is the last box, or at the end. No sample's data goes past there: a cut
    // fragment left out the first time would otherwise take the bytes of that index for its data.
    let at = indexed.or(top.last().filter(|h| &h.kind == b"mfra")).map_or(end, |h| h.start);
    let moofs: Vec<&Header> = top.iter().filter(|h| &h.kind == b"moof").collect();
    for (n, header) in moofs.iter().enumerate() {
        let before: Vec<(usize, usize)> = tracks.iter().map(|t| (t.samples.len(), t.chunks.len())).collect();
        let read = header.read_body(file).and_then(|moof| read_fragment(&moof, header.start, at, &mut tracks));
        if let Err(e) = read {
            // Only the last fragment can have been cut short; one before it is damaged.
            if !cut_short || n + 1 < moofs.len() {
                return Err(e);
            }
            for (t, (samples, chunks)) in tracks.iter_mut().zip(before) {
                t.samples.truncate(samples);
                t.chunks.truncate(chunks);
            }
        }
    }
    let index = full_index(init, &tracks)?;

    // The old indexes are hidden last, so the file plays at every step.
    file.seek(SeekFrom::Start(at))?;
    file.write_all(&index)?;
    let new_end = at + index.len() as u64;
    if new_end < len {
        file.truncate(new_end)?;
    }
    file.sync()?;
    cover(file, init_header.start, at)?;
    Ok(true)
}

/// Basic metadata parsed from an MP4 file's `moov` box without reading `mdat`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipInfo {
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy)]
struct LocatedSample {
    offset: u64,
    size: u32,
    duration: u32,
    sync: bool,
    cto: i64,
    dts: u64,
    description: u32,
}

fn read_moov_and_ftyp(file: &mut File) -> io::Result<(Vec<u8>, Vec<Node>)> {
    let len = file.seek(SeekFrom::End(0))?;
    let mut at = 0u64;
    let mut ftyp = Vec::new();
    let mut moov = None;
    let mut has_moof = false;
    while at < len {
        let header = Header::read(file, at, len)?;
        if &header.kind == b"ftyp" && ftyp.is_empty() && header.size <= 4096 {
            let mut raw = vec![0u8; header.size as usize];
            file.seek(SeekFrom::Start(header.start))?;
            file.read_exact(&mut raw)?;
            ftyp = raw;
        } else if &header.kind == b"moov" {
            moov = Some(header.read_body(file)?);
        } else if &header.kind == b"moof" {
            has_moof = true;
        }
        at += header.size;
    }
    let body = moov.ok_or_else(|| invalid("missing moov box"))?;
    let nodes = parse(&body)?;
    if has_moof {
        return Err(invalid("fragmented MP4 must be repaired before trimming"));
    }
    if ftyp.is_empty() {
        let mut body = Vec::new();
        body.extend_from_slice(b"isom");
        body.extend_from_slice(&0x200u32.to_be_bytes());
        body.extend_from_slice(b"isomiso2avc1mp41");
        ftyp.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
        ftyp.extend_from_slice(b"ftyp");
        ftyp.extend_from_slice(&body);
    }
    Ok((ftyp, nodes))
}

fn read_duration_from_header(body: &[u8], between: usize) -> io::Result<u64> {
    let at = duration_at(body, between)?;
    if body[0] == 1 { u64_at(body, at) } else { u32_at(body, at).map(u64::from) }
}

fn read_tkhd_dimensions(tkhd: &[u8]) -> (u32, u32) {
    let off = if tkhd.first() == Some(&1) { 88 } else { 76 };
    if tkhd.len() < off + 8 {
        return (0, 0);
    }
    let w = u32_at(tkhd, off).unwrap_or(0) >> 16;
    let h = u32_at(tkhd, off + 4).unwrap_or(0) >> 16;
    (w, h)
}

/// Reads duration and video dimensions from a finished MP4 file's `moov` box.
pub fn probe_mp4(path: &Path) -> io::Result<ClipInfo> {
    let mut file = File::open(path)?;
    let (_, nodes) = read_moov_and_ftyp(&mut file)?;
    let mvhd = leaf(&nodes, b"mvhd")?;
    let movie_scale = u64::from(timescale(mvhd)?.max(1));
    let movie_dur = read_duration_from_header(mvhd, 4)?;
    let mut duration_ms = movie_dur.saturating_mul(1000) / movie_scale;
    let mut width = 0;
    let mut height = 0;
    for node in &nodes {
        let Node::Container(kind, trak) = node else { continue };
        if kind != b"trak" {
            continue;
        }
        let Ok(mdia) = children(trak, b"mdia") else { continue };
        if leaf(mdia, b"hdlr").is_ok_and(|h| h.get(8..12) == Some(&b"vide"[..])) {
            if let Ok(tkhd) = leaf(trak, b"tkhd") {
                (width, height) = read_tkhd_dimensions(tkhd);
            }
            if duration_ms == 0
                && let Ok(mdhd) = leaf(mdia, b"mdhd")
            {
                let s = u64::from(timescale(mdhd)?.max(1));
                duration_ms = read_duration_from_header(mdhd, 4)?.saturating_mul(1000) / s;
            }
        }
    }
    Ok(ClipInfo { duration_ms, width, height })
}

fn parse_trak_samples(trak: &[Node]) -> io::Result<(bool, u32, Vec<LocatedSample>)> {
    let mdia = children(trak, b"mdia")?;
    let hdlr = leaf(mdia, b"hdlr")?;
    let is_video = hdlr.get(8..12) == Some(&b"vide"[..]);
    let scale = timescale(leaf(mdia, b"mdhd")?)?.max(1);
    let stbl = children(children(mdia, b"minf")?, b"stbl")?;

    let stsz = leaf(stbl, b"stsz")?;
    let fixed_size = u32_at(stsz, 4)?;
    let count = u32_at(stsz, 8)? as usize;
    if count > 20_000_000 {
        return Err(invalid("too many samples"));
    }
    let sizes: Vec<u32> = if fixed_size != 0 {
        vec![fixed_size; count]
    } else {
        (0..count).map(|i| u32_at(stsz, 12 + i * 4)).collect::<io::Result<_>>()?
    };

    let chunk_offsets: Vec<u64> = if let Ok(stco) = leaf(stbl, b"stco") {
        let n = u32_at(stco, 4)? as usize;
        (0..n).map(|i| u32_at(stco, 8 + i * 4).map(u64::from)).collect::<io::Result<_>>()?
    } else {
        let co64 = leaf(stbl, b"co64")?;
        let n = u32_at(co64, 4)? as usize;
        (0..n).map(|i| u64_at(co64, 8 + i * 8)).collect::<io::Result<_>>()?
    };

    let stsc = leaf(stbl, b"stsc")?;
    let sc_count = u32_at(stsc, 4)? as usize;
    let mut sc_entries = Vec::with_capacity(sc_count);
    for i in 0..sc_count {
        let first = u32_at(stsc, 8 + i * 12)?;
        let per_chunk = u32_at(stsc, 12 + i * 12)?;
        let desc = u32_at(stsc, 16 + i * 12)?;
        sc_entries.push((first, per_chunk, desc));
    }

    let mut per_chunk_info: Vec<(u32, u32)> = Vec::with_capacity(chunk_offsets.len());
    for (idx, &(first, per_chunk, desc)) in sc_entries.iter().enumerate() {
        let next_first = sc_entries.get(idx + 1).map_or(chunk_offsets.len() as u32 + 1, |e| e.0);
        if first == 0 || next_first < first || next_first > chunk_offsets.len() as u32 + 1 {
            return Err(invalid("bad stsc table"));
        }
        for _ in first..next_first {
            per_chunk_info.push((per_chunk, desc));
        }
    }
    if per_chunk_info.len() != chunk_offsets.len() {
        return Err(invalid("stsc does not match chunk count"));
    }

    let stts = leaf(stbl, b"stts")?;
    let ts_count = u32_at(stts, 4)? as usize;
    let mut durations = Vec::with_capacity(count);
    for i in 0..ts_count {
        let run = u32_at(stts, 8 + i * 8)? as usize;
        let delta = u32_at(stts, 12 + i * 8)?;
        if durations.len().saturating_add(run) > count {
            return Err(invalid("stts exceeds sample count"));
        }
        durations.extend(std::iter::repeat_n(delta, run));
    }
    if durations.len() != count {
        return Err(invalid("stts sample count mismatch"));
    }

    let mut sync = vec![true; count];
    if let Ok(stss) = leaf(stbl, b"stss") {
        sync.fill(false);
        let n = u32_at(stss, 4)? as usize;
        for i in 0..n {
            let sample_no = u32_at(stss, 8 + i * 4)? as usize;
            if let Some(slot) = sample_no.checked_sub(1).and_then(|idx| sync.get_mut(idx)) {
                *slot = true;
            }
        }
    }

    let mut ctos = vec![0i64; count];
    if let Ok(ctts) = leaf(stbl, b"ctts") {
        let version = ctts.first().copied().unwrap_or(0);
        let n = u32_at(ctts, 4)? as usize;
        let mut cursor = 0usize;
        for i in 0..n {
            let run = u32_at(ctts, 8 + i * 8)? as usize;
            let raw = u32_at(ctts, 12 + i * 8)?;
            let cto = if version == 1 { i64::from(raw as i32) } else { i64::from(raw) };
            for _ in 0..run {
                if let Some(slot) = ctos.get_mut(cursor) {
                    *slot = cto;
                }
                cursor += 1;
            }
        }
    }

    let mut samples = Vec::with_capacity(count);
    let mut sample_idx = 0usize;
    let mut dts = 0u64;
    for (chunk_pos, (chunk_n, desc)) in chunk_offsets.into_iter().zip(per_chunk_info) {
        let mut pos = chunk_pos;
        for _ in 0..chunk_n {
            if sample_idx >= count {
                return Err(invalid("chunk samples exceed stsz count"));
            }
            let size = sizes[sample_idx];
            let duration = durations[sample_idx];
            samples.push(LocatedSample {
                offset: pos,
                size,
                duration,
                sync: sync[sample_idx],
                cto: ctos[sample_idx],
                dts,
                description: desc,
            });
            pos = pos.saturating_add(u64::from(size));
            dts = dts.saturating_add(u64::from(duration));
            sample_idx += 1;
        }
    }
    if sample_idx != count {
        return Err(invalid("missing samples in chunks"));
    }
    Ok((is_video, scale, samples))
}

/// Losslessly trims an MP4 file to `[start_ms, end_ms]` by snapping `start_ms` backward to the
/// nearest keyframe and stream-copying exact encoded video and audio samples into `dst`.
pub fn trim_mp4(src: &Path, dst: &Path, start_ms: u64, end_ms: u64) -> Result<ClipInfo, String> {
    if end_ms <= start_ms {
        return Err("end time must be greater than start time".into());
    }
    let mut src_file = File::open(src).map_err(|e| format!("open source MP4: {e}"))?;
    let (ftyp, init_nodes) = read_moov_and_ftyp(&mut src_file).map_err(|e| format!("read MP4 index: {e}"))?;

    let mut parsed_tracks = Vec::new();
    for node in &init_nodes {
        let Node::Container(kind, trak) = node else { continue };
        if kind != b"trak" {
            continue;
        }
        parsed_tracks.push(parse_trak_samples(trak).map_err(|e| format!("parse MP4 track: {e}"))?);
    }

    let (video_scale, video_samples) = parsed_tracks
        .iter()
        .find(|(is_video, _, _)| *is_video)
        .map(|(_, s, samples)| (*s, samples))
        .ok_or_else(|| "MP4 has no video track".to_owned())?;
    if video_samples.is_empty() {
        return Err("MP4 video track is empty".into());
    }

    let start_tick = start_ms.saturating_mul(u64::from(video_scale)) / 1000;
    let end_tick = end_ms.saturating_mul(u64::from(video_scale)) / 1000;

    let mut v_start_idx = 0usize;
    for (i, s) in video_samples.iter().enumerate() {
        if s.dts > start_tick {
            break;
        }
        if s.sync {
            v_start_idx = i;
        }
    }
    let mut v_end_idx = video_samples.len();
    for (i, s) in video_samples.iter().enumerate().skip(v_start_idx + 1) {
        if s.dts >= end_tick {
            v_end_idx = i;
            break;
        }
    }
    let clip_start_secs = video_samples[v_start_idx].dts as f64 / f64::from(video_scale);
    let clip_end_ticks = if v_end_idx < video_samples.len() {
        video_samples[v_end_idx].dts
    } else {
        let last = video_samples.last().unwrap();
        last.dts.saturating_add(u64::from(last.duration))
    };
    let clip_end_secs = clip_end_ticks as f64 / f64::from(video_scale);
    let trimmed_duration_ms = clip_end_ticks.saturating_sub(video_samples[v_start_idx].dts).saturating_mul(1000) / u64::from(video_scale);

    // Slice samples per track and partition each track into ~1 second contiguous chunks.
    let mut track_slices: Vec<Vec<LocatedSample>> = Vec::with_capacity(parsed_tracks.len());
    let mut out_tracks: Vec<Track> = Vec::with_capacity(parsed_tracks.len());
    let mut chunk_slices: Vec<(usize, Range<usize>, u64)> = Vec::new();
    let mut mdat_payload_len = 0u64;

    for (track_idx, (is_video, scale, samples)) in parsed_tracks.iter().enumerate() {
        let (slice_start, slice_end) = if *is_video {
            (v_start_idx, v_end_idx)
        } else if samples.is_empty() {
            (0, 0)
        } else {
            let t_start = (clip_start_secs * f64::from(*scale)).round() as u64;
            let t_end = (clip_end_secs * f64::from(*scale)).round() as u64;
            let a_start = samples.partition_point(|s| s.dts.saturating_add(u64::from(s.duration)) <= t_start);
            let a_end = samples.partition_point(|s| s.dts < t_end).max(a_start);
            (a_start, a_end)
        };
        let slice = samples[slice_start..slice_end].to_vec();
        let out_samples: Vec<Sample> = slice
            .iter()
            .map(|s| Sample { size: s.size, duration: s.duration, sync: s.sync, offset: s.cto })
            .collect();

        let chunk_target = if *is_video { 60 } else { 48 };
        let mut chunks = Vec::new();
        let mut pos = 0usize;
        while pos < slice.len() {
            let desc = slice[pos].description;
            let mut end = (pos + chunk_target).min(slice.len());
            while end > pos && slice[pos..end].iter().any(|s| s.description != desc) {
                end = pos + slice[pos..end].iter().position(|s| s.description != desc).unwrap();
            }
            let chunk_bytes: u64 = slice[pos..end].iter().map(|s| u64::from(s.size)).sum();
            chunks.push(Chunk { position: mdat_payload_len, samples: (end - pos) as u32, description: desc });
            chunk_slices.push((track_idx, pos..end, mdat_payload_len));
            mdat_payload_len = mdat_payload_len.saturating_add(chunk_bytes);
            pos = end;
        }
        track_slices.push(slice);
        out_tracks.push(Track { id: 0, defaults: Defaults::default(), samples: out_samples, chunks });
    }

    let mdat_header_len = if mdat_payload_len + 8 > u64::from(u32::MAX) { 16u64 } else { 8u64 };
    let mut base = (ftyp.len() as u64) + 1024 + mdat_header_len;
    let mut moov_bytes = Vec::new();
    for _ in 0..3 {
        let mut positioned = Vec::with_capacity(out_tracks.len());
        for t in &out_tracks {
            positioned.push(Track {
                id: t.id,
                defaults: t.defaults,
                samples: t.samples.clone(),
                chunks: t
                    .chunks
                    .iter()
                    .map(|c| Chunk { position: base + c.position, samples: c.samples, description: c.description })
                    .collect(),
            });
        }
        moov_bytes = full_index(init_nodes.clone(), &positioned).map_err(|e| format!("build trimmed MP4 index: {e}"))?;
        let next_base = (ftyp.len() as u64) + (moov_bytes.len() as u64) + mdat_header_len;
        if next_base == base {
            break;
        }
        base = next_base;
    }

    let parent = dst.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".trim-{}-{}.mp4.tmp", std::process::id(), start_ms));
    let copy_result: io::Result<()> = (|| {
        let out_file = File::create(&tmp)?;
        let mut out = BufWriter::with_capacity(1 << 16, out_file);
        out.write_all(&ftyp)?;
        out.write_all(&moov_bytes)?;
        if mdat_header_len == 16 {
            out.write_all(&[0, 0, 0, 1, b'm', b'd', b'a', b't'])?;
            out.write_all(&(mdat_payload_len + 16).to_be_bytes())?;
        } else {
            out.write_all(&((mdat_payload_len + 8) as u32).to_be_bytes())?;
            out.write_all(b"mdat")?;
        }
        let mut buf = Vec::new();
        for (track_idx, range, _) in chunk_slices {
            let samples = &track_slices[track_idx][range];
            let mut i = 0;
            while i < samples.len() {
                let start_off = samples[i].offset;
                let mut total = samples[i].size as usize;
                let mut j = i + 1;
                while j < samples.len()
                    && samples[j].offset == start_off + total as u64
                    && total.saturating_add(samples[j].size as usize) <= 4 * 1024 * 1024
                {
                    total += samples[j].size as usize;
                    j += 1;
                }
                if buf.len() < total {
                    buf.resize(total, 0);
                }
                src_file.seek(SeekFrom::Start(start_off))?;
                src_file.read_exact(&mut buf[..total])?;
                out.write_all(&buf[..total])?;
                i = j;
            }
        }
        out.flush()?;
        out.into_inner().map_err(io::IntoInnerError::into_error)?.sync()?;
        Ok(())
    })();
    drop(src_file);
    if let Err(e) = copy_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write trimmed MP4: {e}"));
    }
    let mut rename_err = None;
    for attempt in 0..3 {
        match std::fs::rename(&tmp, dst) {
            Ok(()) => {
                rename_err = None;
                break;
            }
            Err(e) => {
                rename_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
            }
        }
    }
    if let Some(e) = rename_err {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("finalize trimmed MP4: {e}"));
    }

    let mut info = probe_mp4(dst).unwrap_or_default();
    if info.duration_ms == 0 {
        info.duration_ms = trimmed_duration_ms;
    }
    Ok(info)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Cursor;

    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let mut data = (u32::from(version) << 24 | flags).to_be_bytes().to_vec();
        data.extend_from_slice(body);
        bx(kind, &data)
    }

    fn be(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// An initial `moov` laid out as Media Foundation writes it: `mvhd` version 1, `tkhd` and
    /// `mdhd` version 0, empty sample tables, and `mvex`.
    fn init_moov() -> Vec<u8> {
        let mut mvhd = vec![0; 16];
        mvhd.extend_from_slice(&60_000u32.to_be_bytes());
        mvhd.extend_from_slice(&[0; 88]);
        let trak = |id: u32, scale: u32, handler: &[u8; 4], entry: &[u8; 4]| {
            let tkhd = full(b"tkhd", 0, 1, &[be(&[0, 0, id, 0, 0]), vec![0; 60]].concat());
            let mdhd = full(b"mdhd", 0, 0, &[be(&[0, 0, scale, 0]), vec![0; 4]].concat());
            let hdlr = full(b"hdlr", 0, 0, &[vec![0; 4], handler.to_vec(), vec![0; 13]].concat());
            let stsd = full(b"stsd", 0, 0, &[be(&[1]), bx(entry, &[7; 20])].concat());
            let stbl = bx(
                b"stbl",
                &[
                    stsd,
                    full(b"stts", 0, 0, &be(&[0])),
                    full(b"stsc", 0, 0, &be(&[0])),
                    full(b"stsz", 0, 0, &be(&[0, 0])),
                    full(b"stco", 0, 0, &be(&[0])),
                    full(b"stss", 0, 0, &be(&[0])),
                ]
                .concat(),
            );
            let minf = bx(b"minf", &[full(b"vmhd", 0, 1, &[0; 8]), bx(b"dinf", &full(b"dref", 0, 0, &be(&[0]))), stbl].concat());
            bx(b"trak", &[tkhd, bx(b"mdia", &[mdhd, hdlr, minf].concat())].concat())
        };
        let trex = |id: u32| full(b"trex", 0, 0, &be(&[id, 1, 0, 0, 0]));
        bx(
            b"moov",
            &[
                full(b"mvhd", 1, 0, &mvhd),
                trak(1, 60_000, b"vide", b"avc1"),
                trak(2, 48_000, b"soun", b"mp4a"),
                bx(b"mvex", &[trex(1), trex(2)].concat()),
            ]
            .concat(),
        )
    }

    /// Bytes of a sample, so each can be told apart.
    fn content(track: u32, n: usize, size: u32) -> Vec<u8> {
        vec![(track as usize * 100 + n) as u8; size as usize]
    }

    /// How a fragment says where its data is.
    #[derive(Clone, Copy)]
    enum Style {
        /// Media Foundation: each track gives the absolute position of its data (video first).
        Absolute,
        /// GStreamer: no position; the first track's (audio's) data offset counts from the
        /// `moof`, and the next track's data follows it.
        Default,
    }

    /// One `moof` + `mdat` at `at`, with `video` and `audio` samples (duration, size, flags,
    /// composition offset), numbered from `first`.
    fn fragment(at: usize, video: &[Sample], audio: &[Sample], first: (usize, usize), style: Style) -> Vec<u8> {
        let build = |base: u64| {
            let traf = |id: u32, samples: &[Sample], data_offset: Option<u32>| {
                let tfhd = match style {
                    Style::Absolute => full(b"tfhd", 0, 1, &[be(&[id]), base.to_be_bytes().to_vec(), be(&[0])].concat()),
                    Style::Default => full(b"tfhd", 0, 0, &be(&[id])),
                };
                let mut body = be(&[samples.len() as u32]);
                body.extend(data_offset.map(|o| be(&[o])).unwrap_or_default());
                for s in samples {
                    let flags = if s.sync { 0 } else { 0x1_0000 };
                    body.extend(be(&[s.duration, s.size, flags, s.offset as i32 as u32]));
                }
                let trun_flags = if data_offset.is_some() { 0xF01 } else { 0xF00 };
                bx(b"traf", &[tfhd, full(b"trun", 1, trun_flags, &body)].concat())
            };
            let video_bytes: u32 = video.iter().map(|s| s.size).sum();
            let trafs = match style {
                Style::Absolute => [traf(1, video, Some(0)), traf(2, audio, Some(video_bytes))].concat(),
                // `base` here is the data's distance from the `moof`.
                Style::Default => [traf(2, audio, Some(base as u32)), traf(1, video, None)].concat(),
            };
            bx(b"moof", &[full(b"mfhd", 0, 0, &be(&[1])), trafs].concat())
        };
        let moof = build(0);
        let moof = match style {
            Style::Absolute => build((at + moof.len() + 8) as u64),
            Style::Default => build((moof.len() + 8) as u64),
        };
        let mut mdat = Vec::new();
        let video_data = video.iter().enumerate().flat_map(|(i, s)| content(1, first.0 + i, s.size));
        let audio_data = audio.iter().enumerate().flat_map(|(i, s)| content(2, first.1 + i, s.size));
        match style {
            Style::Absolute => mdat.extend(video_data.chain(audio_data)),
            Style::Default => mdat.extend(audio_data.chain(video_data)),
        }
        [moof, bx(b"mdat", &mdat)].concat()
    }

    fn video(sizes: &[u32], offsets: &[i64]) -> Vec<Sample> {
        sizes.iter().zip(offsets).enumerate().map(|(i, (&size, &offset))| Sample { size, duration: 1000, sync: i == 0, offset }).collect()
    }

    fn audio(count: usize) -> Vec<Sample> {
        vec![Sample { size: 40, duration: 1024, sync: true, offset: 0 }; count]
    }

    /// A fragmented file: three fragments, then a fragment index.
    pub(crate) fn fragmented() -> (Vec<u8>, Vec<Sample>, Vec<Sample>) {
        fragmented_with(init_moov(), &[])
    }

    /// A fragmented file with `init` as its initial index and `after_first` after the first
    /// fragment.
    fn fragmented_with(init: Vec<u8>, after_first: &[u8]) -> (Vec<u8>, Vec<Sample>, Vec<Sample>) {
        let mut file = [bx(b"ftyp", b"mp42\0\0\0\0mp41isom"), init].concat();
        let fragments = [
            (video(&[300, 20, 30], &[0, 2000, 0]), audio(2), Style::Absolute),
            (video(&[310, 25, 35], &[0, 0, 0]), audio(3), Style::Default),
            (video(&[290, 22], &[0, 0]), audio(2), Style::Absolute),
        ];
        let (mut all_video, mut all_audio) = (Vec::new(), Vec::new());
        for (v, a, style) in fragments {
            let f = fragment(file.len(), &v, &a, (all_video.len(), all_audio.len()), style);
            file.extend(f);
            if all_video.is_empty() {
                file.extend_from_slice(after_first);
            }
            all_video.extend(v);
            all_audio.extend(a);
        }
        file.extend(bx(b"mfra", &[0; 24]));
        (file, all_video, all_audio)
    }

    fn top_level(file: &[u8]) -> Vec<(u64, [u8; 4])> {
        let mut cursor = Cursor::new(file);
        let (mut at, mut out) = (0, Vec::new());
        while at < file.len() as u64 {
            let h = Header::read(&mut cursor, at, file.len() as u64).unwrap();
            out.push((h.start, h.kind));
            at += h.size;
        }
        out
    }

    fn table(stbl: &[Node], kind: &[u8; 4]) -> Vec<u32> {
        let body = leaf(stbl, kind).unwrap();
        body[4..].chunks(4).map(|c| u32::from_be_bytes(c.try_into().unwrap())).collect()
    }

    /// Reads a track's samples back through the regular index: bytes, durations, sync and
    /// composition offsets.
    fn read_back(file: &[u8], trak: &[Node]) -> Vec<(Vec<u8>, u32, bool, u32)> {
        let stbl = children(children(children(trak, b"mdia").unwrap(), b"minf").unwrap(), b"stbl").unwrap();
        let stsz = table(stbl, b"stsz");
        let count = stsz[1] as usize;
        let sizes: Vec<u32> = if stsz[0] != 0 { vec![stsz[0]; count] } else { stsz[2..].to_vec() };
        let stco = table(stbl, b"stco");
        let stsc = table(stbl, b"stsc");
        let mut per_chunk = Vec::new();
        for (i, entry) in stsc[1..].chunks(3).enumerate() {
            let last = stsc[1..].chunks(3).nth(i + 1).map_or(stco[0] + 1, |e| e[0]);
            per_chunk.extend((entry[0]..last).map(|_| entry[1]));
        }
        let mut positions = Vec::new();
        for (chunk, &n) in stco[1..].iter().zip(&per_chunk) {
            let mut p = *chunk as usize;
            for _ in 0..n {
                positions.push(p);
                p += sizes[positions.len() - 1] as usize;
            }
        }
        let stts = table(stbl, b"stts");
        let durations: Vec<u32> = stts[1..].chunks(2).flat_map(|e| vec![e[1]; e[0] as usize]).collect();
        let sync: Vec<bool> = match leaf(stbl, b"stss") {
            Ok(_) => {
                let list = table(stbl, b"stss");
                (1..=count as u32).map(|n| list[1..].contains(&n)).collect()
            }
            Err(_) => vec![true; count],
        };
        let offsets: Vec<u32> = match leaf(stbl, b"ctts") {
            Ok(_) => table(stbl, b"ctts")[1..].chunks(2).flat_map(|e| vec![e[1]; e[0] as usize]).collect(),
            Err(_) => vec![0; count],
        };
        (0..count).map(|i| (file[positions[i]..positions[i] + sizes[i] as usize].to_vec(), durations[i], sync[i], offsets[i])).collect()
    }

    /// A file in memory that logs what is done to it, and can stop working after some writes,
    /// as when obs-lite is stopped in the middle.
    struct Logged {
        file: Cursor<Vec<u8>>,
        log: Vec<&'static str>,
        writes_left: usize,
    }

    impl Read for Logged {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.file.read(buf)
        }
    }

    impl Seek for Logged {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.file.seek(to)
        }
    }

    impl Write for Logged {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.writes_left == 0 {
                return Err(io::Error::other("stopped"));
            }
            self.writes_left -= 1;
            self.log.push(if buf.len() == 16 && &buf[4..8] == b"mdat" { "cover" } else { "index" });
            self.file.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Storage for Logged {
        fn truncate(&mut self, len: u64) -> io::Result<()> {
            self.log.push("truncate");
            self.file.truncate(len)
        }

        fn sync(&mut self) -> io::Result<()> {
            self.log.push("sync");
            Ok(())
        }
    }

    /// `file` converted in memory.
    fn converted(file: Vec<u8>, cut_short: bool) -> io::Result<Vec<u8>> {
        let mut cursor = Cursor::new(file);
        convert(&mut cursor, cut_short)?;
        Ok(cursor.into_inner())
    }

    /// Checks that `file` is a regular MP4 holding exactly `video` and `audio`.
    fn assert_regular(file: &[u8], video: &[Sample], audio: &[Sample]) {
        let kinds: Vec<[u8; 4]> = top_level(file).into_iter().map(|(_, k)| k).collect();
        assert_eq!(kinds.first(), Some(b"ftyp"));
        assert_eq!(kinds.last(), Some(b"moov"), "one full index, at the end");
        assert_eq!(kinds.iter().filter(|k| *k == b"moov").count(), 1);
        assert!(!kinds.iter().any(|k| k == b"moof" || k == b"mfra"), "boxes: {kinds:?}");

        let (at, _) = *top_level(file).last().unwrap();
        let moov = parse(&file[at as usize + 8..]).unwrap();
        assert!(find(&moov, b"mvex").is_none(), "no fragment defaults left");
        let traks: Vec<&[Node]> = moov
            .iter()
            .filter_map(|n| match n {
                Node::Container([b't', b'r', b'a', b'k'], c) => Some(c.as_slice()),
                _ => None,
            })
            .collect();
        assert_eq!(traks.len(), 2);

        let mut longest = 0;
        for (track, expected, trak, scale) in [(1, video, traks[0], 60_000), (2, audio, traks[1], 48_000)] {
            let samples = read_back(file, trak);
            assert_eq!(samples.len(), expected.len(), "track {track}");
            for (i, ((bytes, duration, sync, offset), want)) in samples.iter().zip(expected.iter()).enumerate() {
                assert_eq!(*bytes, content(track, i, want.size), "track {track} sample {i} data");
                assert_eq!((*duration, *sync, i64::from(*offset)), (want.duration, want.sync, want.offset), "track {track} sample {i}");
            }
            let mdhd = leaf(children(trak, b"mdia").unwrap(), b"mdhd").unwrap();
            let total: u64 = expected.iter().map(|s| u64::from(s.duration)).sum();
            assert_eq!(u64::from(u32_at(mdhd, 16).unwrap()), total, "track {track} duration");
            longest = longest.max((total * 60_000).div_ceil(scale));
        }
        // The movie lasts as long as its longest track, in the movie's timescale (60 000).
        assert_eq!(u64_at(leaf(&moov, b"mvhd").unwrap(), 24).unwrap(), longest);
    }

    #[test]
    fn a_fragmented_file_becomes_a_regular_one_with_every_sample_in_place() {
        let (original, video, audio) = fragmented();
        assert_regular(&converted(original, false).unwrap(), &video, &audio);
    }

    #[test]
    fn a_repair_finishes_an_index_whose_writing_was_cut_short() {
        // A fragment index big enough for the full index to fit over it, as a long recording's is.
        let (mut original, video, audio) = fragmented();
        original.truncate(original.len() - 32);
        original.extend(bx(b"mfra", &[0, 0, 0, 3].repeat(1000)));
        let at = top_level(&original).into_iter().find(|(_, k)| k == b"mfra").map(|(at, _)| at as usize).unwrap();
        let index = converted(original.clone(), false).unwrap()[at..].to_vec();
        // Stopped (a crash, a full disk) with half the index written over the old one: a moov
        // that does not parse, with the old index's bytes after it. And stopped between writing
        // the index and cutting the file after it: the whole index, with those bytes after it.
        // Either left the recording unrepaired for good.
        for written in [index.len() / 2, index.len()] {
            let mut file = original.clone();
            file[at..at + written].copy_from_slice(&index[..written]);
            let repaired = converted(file, true).unwrap_or_else(|e| panic!("{written} of {} bytes written: {e}", index.len()));
            assert_regular(&repaired, &video, &audio);
        }
    }

    #[test]
    fn a_file_cut_short_is_repaired_up_to_its_last_whole_fragment() {
        // Writing stopped inside the third fragment's data, or inside its index: no fragment
        // index, and part of the last box missing. The first two fragments hold 6 video and 5
        // audio samples.
        let (original, video, audio) = fragmented();
        let third = top_level(&original).into_iter().filter(|(_, k)| k == b"moof").nth(2).unwrap().0 as usize;
        for cut in [original.len() - 32 - 10, third + 20] {
            let mut file = original.clone();
            file.truncate(cut);
            assert!(converted(file.clone(), false).is_err(), "a finished file must be whole");
            assert_regular(&converted(file, true).unwrap(), &video[..6], &audio[..5]);
        }
    }

    #[test]
    fn a_tail_of_zeros_left_by_a_power_cut_is_cut_off() {
        // Some file systems keep a file's new length but not its last data: zeros, which read as
        // a box "to the end of the file" that the new index would have been inside.
        let (mut file, video, audio) = fragmented();
        file.truncate(file.len() - 32);
        file.extend([0; 4096]);
        assert_regular(&converted(file, true).unwrap(), &video, &audio);
    }

    #[test]
    fn a_damaged_last_fragment_is_dropped() {
        // The third fragment's index reached the disk as its size and zeros.
        let (mut file, video, audio) = fragmented();
        let third = top_level(&file).into_iter().filter(|(_, k)| k == b"moof").nth(2).unwrap().0 as usize;
        file.truncate(file.len() - 32);
        file[third + 8..].fill(0);
        assert_regular(&converted(file, true).unwrap(), &video[..6], &audio[..5]);
    }

    #[test]
    fn damage_before_the_end_leaves_the_file_as_it_was() {
        let (original, _, _) = fragmented();
        let first_mdat = top_level(&original).into_iter().find(|(_, k)| k == b"mdat").unwrap().0 as usize;
        let tfhd = original.windows(4).position(|w| w == b"tfhd").unwrap();
        let mut damaged = Vec::new();
        // A box whose size is gone, then the rest of the recording.
        let mut file = original.clone();
        file[first_mdat..first_mdat + 4].copy_from_slice(&3u32.to_be_bytes());
        damaged.push(file);
        // The first fragment's data placed past the end of the file.
        let mut file = original.clone();
        // After the type: version and flags, the track id, then the data's position.
        file[tfhd + 12..tfhd + 20].copy_from_slice(&(1u64 << 40).to_be_bytes());
        damaged.push(file);
        for (n, file) in damaged.into_iter().enumerate() {
            let mut cursor = Cursor::new(file.clone());
            assert!(convert(&mut cursor, true).is_err(), "case {n}");
            assert!(cursor.into_inner() == file, "case {n}: the file was changed");
        }
    }

    #[test]
    fn a_box_size_that_wraps_around_ends_the_scan() {
        // A 64-bit size that, added to where the box starts, goes past 2^64 back to the start of
        // the file: the scan went round forever, or the file was cut near its start.
        let (mut file, video, audio) = fragmented();
        let at = file.len() - 32;
        file.truncate(at);
        file.extend([&be(&[1])[..], b"mfra", &(u64::MAX - at as u64 + 1).to_be_bytes(), &[0; 16]].concat());
        assert_regular(&converted(file, true).unwrap(), &video, &audio);
    }

    /// The initial index with one box's body changed by `change` (`path`: the containers to it).
    fn init_with(path: &[&[u8; 4]], change: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        fn body_mut<'a>(nodes: &'a mut [Node], path: &[&[u8; 4]]) -> &'a mut Vec<u8> {
            for node in nodes {
                match node {
                    Node::Leaf(kind, body) if path.len() == 1 && kind == path[0] => return body,
                    Node::Container(kind, children) if path.len() > 1 && kind == path[0] => return body_mut(children, &path[1..]),
                    _ => {}
                }
            }
            panic!("no box at {path:?}");
        }
        let mut moov = parse(&init_moov()[8..]).unwrap();
        change(body_mut(&mut moov, path));
        let mut out = Vec::new();
        serialize(&[Node::Container(*b"moov", moov)], &mut out);
        out
    }

    #[test]
    fn a_damaged_index_is_refused_without_crashing() {
        // Each crashed obs-lite (and, as the repair runs at start-up, at every start).
        let nested: Vec<u8> = (0..100_000u32).flat_map(|k| [&(8 * (100_000 - k)).to_be_bytes()[..], b"moov"].concat()).collect();
        let inits = [
            init_with(&[b"mvhd"], Vec::clear),
            init_with(&[b"trak", b"tkhd"], Vec::clear),
            // A timescale but no duration after it.
            init_with(&[b"trak", b"mdia", b"mdhd"], |b| b.truncate(16)),
            nested,
        ];
        for (n, init) in inits.into_iter().enumerate() {
            let (file, _, _) = fragmented_with(init, &[]);
            assert!(converted(file, true).is_err(), "case {n}");
        }
    }

    #[test]
    fn a_damaged_sample_count_is_refused_before_reading_the_samples() {
        // Four billion samples with no fields of their own: about 100 GB of memory asked for.
        let traf = bx(b"traf", &[full(b"tfhd", 0, 0x2_0000, &be(&[1])), full(b"trun", 0, 0, &be(&[u32::MAX]))].concat());
        let moof = [full(b"mfhd", 0, 0, &be(&[1])), traf].concat();
        for size in [0, 100] {
            let mut tracks = [Track { id: 1, defaults: Defaults { size, ..Defaults::default() }, ..Track::default() }];
            assert!(read_fragment(&moof, 0, 1 << 20, &mut tracks).is_err(), "default size {size}");
            assert!(tracks[0].samples.is_empty());
        }
    }

    #[test]
    fn an_index_written_with_64_bit_sizes_is_read() {
        let init = init_moov();
        let wide = [&be(&[1])[..], &init[4..8], &(init.len() as u64 + 8).to_be_bytes(), &init[8..]].concat();
        let (file, video, audio) = fragmented_with(wide, &[]);
        assert_regular(&converted(file, false).unwrap(), &video, &audio);
    }

    #[test]
    fn a_fragment_index_before_other_fragments_is_not_written_over() {
        let (file, video, audio) = fragmented_with(init_moov(), &bx(b"mfra", &[0; 24]));
        assert_regular(&converted(file, false).unwrap(), &video, &audio);
    }

    #[test]
    fn a_regular_file_is_left_alone() {
        let regular = [bx(b"ftyp", b"mp42\0\0\0\0mp41isom"), bx(b"mdat", &[1; 50]), bx(b"moov", &[])].concat();
        let mut file = Logged { file: Cursor::new(regular.clone()), log: Vec::new(), writes_left: usize::MAX };
        assert!(!convert(&mut file, true).unwrap());
        assert!(file.log.is_empty(), "untouched: {:?}", file.log);
        assert_eq!(file.file.into_inner(), regular);
    }

    #[test]
    fn the_new_index_is_on_disk_before_one_write_hides_the_old_ones() {
        let (original, _, _) = fragmented();
        let mut file = Logged { file: Cursor::new(original), log: Vec::new(), writes_left: usize::MAX };
        convert(&mut file, false).unwrap();
        // The last sync before the file is said to be saved: a power cut then loses nothing.
        assert_eq!(file.log, ["index", "sync", "cover", "sync"]);
        let kinds: Vec<[u8; 4]> = top_level(file.file.get_ref()).into_iter().map(|(_, k)| k).collect();
        assert_eq!(kinds, [*b"ftyp", *b"mdat", *b"moov"], "nothing of the fragments is left for a player to read");
    }

    #[test]
    fn a_conversion_stopped_halfway_is_finished_with_one_index() {
        let (original, video, audio) = fragmented();
        // Stopped after the new index, before the write that hides the old ones.
        let mut file = Logged { file: Cursor::new(original), log: Vec::new(), writes_left: 1 };
        assert!(convert(&mut file, false).is_err());
        // Repaired at the next start.
        assert_regular(&converted(file.file.into_inner(), true).unwrap(), &video, &audio);
    }

    #[test]
    fn an_index_partly_lost_in_a_power_cut_is_made_again() {
        // Stopped right after the new index was written, before it was on the disk: a power cut
        // left part of its tables zeroed, and the initial index and fragments are still whole.
        let (original, video, audio) = fragmented();
        let mut file = Logged { file: Cursor::new(original), log: Vec::new(), writes_left: 1 };
        assert!(convert(&mut file, false).is_err());
        let mut file = file.file.into_inner();
        let at = top_level(&file).into_iter().rfind(|(_, k)| k == b"moov").unwrap().0 as usize;
        let stsz = at + file[at..].windows(4).position(|w| w == b"stsz").unwrap();
        let size = u32::from_be_bytes(file[stsz - 4..stsz].try_into().unwrap()) as usize;
        file[stsz + 16..stsz - 4 + size].fill(0);
        let repaired = converted(file, true).unwrap();
        assert_regular(&repaired, &video, &audio);
        assert_eq!(top_level(&repaired).iter().filter(|(_, k)| k == b"moov").count(), 1);
    }

    #[test]
    fn a_repair_stopped_halfway_leaves_out_the_cut_fragment_again() {
        // The recording was cut inside its last fragment's data and the repair wrote the index
        // over what was left of it, but stopped before the initial index was hidden.
        let (mut original, _, _) = fragmented_with(init_moov(), &[]);
        original.truncate(original.len() - 42);
        let whole = converted(original.clone(), true).unwrap();
        let mut file = Logged { file: Cursor::new(original), log: Vec::new(), writes_left: 1 };
        assert!(convert(&mut file, true).is_err());
        // The next one reads the same samples, not the index's own bytes as the cut ones.
        assert!(converted(file.file.into_inner(), true).unwrap() == whole, "another index than the first time");
    }

    #[test]
    fn a_recording_still_being_written_is_not_repaired() {
        let (original, _, _) = fragmented();
        let path = std::env::temp_dir().join(format!("obs-lite-busy-{}.mp4", std::process::id()));
        std::fs::write(&path, &original).unwrap();
        // Another obs-lite writing it holds this lock until it finishes the file.
        let writer = File::open(&path).unwrap();
        writer.lock().unwrap();
        let result = repair(&path);
        drop(writer);
        let after = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(result.map_err(|e| e.kind()), Err(io::ErrorKind::WouldBlock));
        assert!(after == original, "the file was changed");
    }

    #[cfg(windows)]
    #[test]
    fn a_recording_open_for_writing_elsewhere_is_not_repaired() {
        // On Windows our writer takes no lock on the file it writes (nor did Media Foundation's):
        // being open for writing is the sign.
        let (original, _, _) = fragmented();
        let path = std::env::temp_dir().join(format!("obs-lite-open-{}.mp4", std::process::id()));
        std::fs::write(&path, &original).unwrap();
        let writer = OpenOptions::new().write(true).open(&path).unwrap();
        let result = repair(&path);
        drop(writer);
        let after = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(result.map_err(|e| e.kind()), Err(io::ErrorKind::WouldBlock));
        assert!(after == original, "the file was changed");
    }

    #[test]
    fn a_conversion_an_older_version_left_halfway_is_finished() {
        // Up to 0.9.13 the initial index and each fragment's became padding one by one: here the
        // initial one and the first fragment's did (a power cut before the disk caught up), so the
        // only full index is the one at the end.
        let (mut file, video, audio) = fragmented();
        let boxes = top_level(&file);
        let at = |kind: &[u8; 4]| boxes.iter().find(|(_, k)| k == kind).unwrap().0 as usize;
        let (init, first, index) = (at(b"moov"), at(b"moof"), at(b"mfra"));
        let full = converted(file.clone(), false).unwrap()[index..].to_vec();
        file.truncate(index);
        file.extend(full);
        for at in [init, first] {
            file[at + 4..at + 8].copy_from_slice(b"free");
        }
        assert_regular(&converted(file, true).unwrap(), &video, &audio);
    }

    #[test]
    fn data_past_4_gib_is_indexed_with_64_bit_offsets() {
        let track = Track {
            samples: vec![Sample { size: 10, duration: 1, sync: true, offset: 0 }; 2],
            chunks: vec![Chunk { position: 100, samples: 1, description: 1 }, Chunk { position: 5_000_000_000, samples: 1, description: 1 }],
            ..Track::default()
        };
        let nodes = tables(&track);
        let Some(Node::Leaf(_, co64)) = find(&nodes, b"co64") else { panic!("no co64") };
        assert_eq!(u64_at(co64, 16).unwrap(), 5_000_000_000);
        assert!(find(&nodes, b"stco").is_none());
    }

    #[test]
    fn a_duration_too_long_for_32_bits_moves_the_box_to_version_1() {
        let mut mdhd = [be(&[0, 1, 2, 48_000, 0]), vec![0x55, 0xC4, 0, 0]].concat();
        set_duration(&mut mdhd, 4, 5_000_000_000).unwrap();
        assert_eq!(mdhd[0], 1);
        assert_eq!((u64_at(&mdhd, 4).unwrap(), u64_at(&mdhd, 12).unwrap(), u32_at(&mdhd, 20).unwrap()), (1, 2, 48_000));
        assert_eq!(u64_at(&mdhd, 24).unwrap(), 5_000_000_000);
        assert_eq!(&mdhd[32..], &[0x55, 0xC4, 0, 0], "language kept");
    }

    #[test]
    fn probe_and_trim_mp4_keeps_video_and_audio_within_range() {
        let (file_bytes, video, audio) = fragmented();
        let regular = converted(file_bytes, false).unwrap();
        let dir = std::env::temp_dir().join(format!("obs-lite-trim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("source.mp4");
        let dst = dir.join("trimmed.mp4");
        std::fs::write(&src, &regular).unwrap();

        let probed = probe_mp4(&src).unwrap();
        assert_eq!(probed.duration_ms, 149);

        // `fragmented()` has 8 video frames (duration 1000 @ 60_000 -> ~16.67ms each) with sync keyframes at
        // indices 0 (0ms), 3 (50ms), 6 (100ms), plus 7 audio frames totaling 149ms.
        // Requesting [60ms, 105ms] snaps start backward to keyframe 3 (50ms) and keeps frames 3..7.
        let trimmed_info = trim_mp4(&src, &dst, 60, 105).unwrap();
        assert!(trimmed_info.duration_ms >= 50 && trimmed_info.duration_ms <= 90);

        let out_bytes = std::fs::read(&dst).unwrap();
        let boxes = top_level(&out_bytes);
        let moov_start = boxes.iter().find(|(_, k)| k == b"moov").unwrap().0 as usize;
        let moov_size = u32::from_be_bytes(out_bytes[moov_start..moov_start + 4].try_into().unwrap()) as usize;
        let moov = parse(&out_bytes[moov_start + 8..moov_start + moov_size]).unwrap();
        let mut traks = moov.iter().filter_map(|n| match n {
            Node::Container([b't', b'r', b'a', b'k'], c) => Some(c.as_slice()),
            _ => None,
        });
        let read_v = read_back(&out_bytes, traks.next().unwrap());
        let read_a = read_back(&out_bytes, traks.next().unwrap());
        assert_eq!(read_v.len(), 4, "snapped to keyframe 3, kept frames 3..7");
        assert_eq!(read_v[0].0, content(1, 3, video[3].size));
        assert_eq!(read_v[3].0, content(1, 6, video[6].size));
        assert!(!read_a.is_empty() && read_a.len() < audio.len());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
