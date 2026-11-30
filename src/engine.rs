//! Working out what to copy, and copying one file so that the destination
//! ends up either complete and verified, or untouched.

use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The unfinished copy being written right now, so that an interrupt can
/// remove it.
static IN_PROGRESS: Mutex<Option<PathBuf>> = Mutex::new(None);

fn set_in_progress(p: Option<&Path>) {
    if let Ok(mut slot) = IN_PROGRESS.lock() {
        *slot = p.map(Path::to_path_buf);
    }
}

/// Remove the unfinished copy, if there is one. Called when interrupted.
pub fn discard_in_progress() {
    if let Ok(mut slot) = IN_PROGRESS.lock() {
        if let Some(p) = slot.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// A file being written carries this suffix (and a leading dot) until it has
/// been verified. Only then is it renamed to its real name.
pub const PART_SUFFIX: &str = ".surecopy-part";
const BUF: usize = 1 << 20;

/// An I/O error in plain words.
pub fn plain(e: &io::Error) -> String {
    use io::ErrorKind as K;
    match e.kind() {
        K::NotFound => "it does not exist".into(),
        K::PermissionDenied => "permission denied".into(),
        K::StorageFull => "no space left on the device".into(),
        K::ReadOnlyFilesystem => "the destination is read-only".into(),
        _ => {
            let s = e.to_string();
            // "Input/output error (os error 5)" -> "input/output error"
            s.split(" (os error").next().unwrap_or(&s).to_lowercase()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    File {
        size: u64,
    },
    Dir,
    Symlink,
    /// Device, socket, pipe: never copied.
    Special,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub src: PathBuf,
    pub dest: PathBuf,
    /// Destination path relative to the base, with `/` separators.
    pub rel: String,
    pub kind: Kind,
}

#[derive(Debug)]
pub struct Plan {
    pub items: Vec<Item>,
    /// Things in the source that could not be read while planning.
    pub problems: Vec<(PathBuf, String)>,
    /// Folder that `rel` paths (and the manifest) are relative to.
    pub base: PathBuf,
}

/// The path with every part that exists resolved (links followed), so two
/// spellings of the same place compare equal even when the end does not exist yet.
pub fn resolve(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let mut existing = abs.as_path();
    let mut tail = Vec::new();
    loop {
        if let Ok(mut c) = fs::canonicalize(existing) {
            for part in tail.iter().rev() {
                c.push(part);
            }
            return c;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                existing = parent;
            }
            _ => return abs.clone(),
        }
    }
}

fn ends_with_separator(p: &Path) -> bool {
    p.as_os_str()
        .to_string_lossy()
        .ends_with(std::path::is_separator)
}

/// Where things go. The rules are chosen so that running the same command
/// twice does the same thing, which `cp -r` does not guarantee:
///
/// - a folder always goes inside `dest`, under its own name (`dest` is made
///   if needed); with `contents`, what is inside the folder goes straight
///   into `dest` instead;
/// - several sources always go inside `dest`;
/// - a single file goes inside `dest` when that is a folder or ends in `/`,
///   and otherwise `dest` is the name of the copy.
pub fn plan(sources: &[PathBuf], dest: &Path, contents: bool) -> Result<Plan, String> {
    let mut metas = Vec::new();
    for src in sources {
        let meta = fs::symlink_metadata(src)
            .map_err(|e| format!("cannot copy {}: {}", src.display(), plain(&e)))?;
        if contents && !meta.is_dir() {
            return Err(format!(
                "--contents is for folders, and {} is not one",
                src.display()
            ));
        }
        metas.push(meta);
    }
    let into_dir = sources.len() > 1
        || metas.iter().any(Metadata::is_dir)
        || dest.is_dir()
        || ends_with_separator(dest);
    if into_dir && dest.exists() && !dest.is_dir() {
        return Err(format!(
            "{} is a file, so nothing can be copied into it",
            dest.display()
        ));
    }
    let base = if into_dir {
        dest.to_path_buf()
    } else {
        match dest.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        }
    };
    let mut plan = Plan {
        items: Vec::new(),
        problems: Vec::new(),
        base,
    };
    for (src, meta) in sources.iter().zip(&metas) {
        let target = if contents || !into_dir {
            dest.to_path_buf()
        } else {
            let name = src
                .file_name()
                .map(|n| n.to_os_string())
                .or_else(|| {
                    fs::canonicalize(src)
                        .ok()?
                        .file_name()
                        .map(|n| n.to_os_string())
                })
                .ok_or_else(|| format!("cannot tell what to call the copy of {}", src.display()))?;
            dest.join(name)
        };
        let (from, to) = (resolve(src), resolve(&target));
        if meta.is_dir() && to.starts_with(&from) {
            return Err(format!(
                "{} is inside {}: a folder cannot be copied into itself",
                target.display(),
                src.display()
            ));
        }
        if from == to {
            return Err(format!(
                "{} and {} are the same file",
                src.display(),
                target.display()
            ));
        }
        walk(src, &target, meta, &mut plan);
    }
    Ok(plan)
}

fn walk(src: &Path, dest: &Path, meta: &Metadata, plan: &mut Plan) {
    let ft = meta.file_type();
    let kind = if ft.is_symlink() {
        Kind::Symlink
    } else if ft.is_dir() {
        Kind::Dir
    } else if ft.is_file() {
        Kind::File { size: meta.len() }
    } else {
        Kind::Special
    };
    let rel = dest
        .strip_prefix(&plan.base)
        .unwrap_or(dest)
        .to_string_lossy()
        .replace('\\', "/");
    let is_dir = kind == Kind::Dir;
    plan.items.push(Item {
        src: src.to_path_buf(),
        dest: dest.to_path_buf(),
        rel,
        kind,
    });
    if !is_dir {
        return;
    }
    let listing = match fs::read_dir(src) {
        Ok(l) => l,
        Err(e) => {
            plan.problems.push((
                src.to_path_buf(),
                format!("cannot list this folder: {}", plain(&e)),
            ));
            return;
        }
    };
    let mut children = Vec::new();
    for entry in listing {
        match entry {
            Ok(e) => children.push(e.path()),
            Err(e) => plan.problems.push((
                src.to_path_buf(),
                format!("cannot list this folder: {}", plain(&e)),
            )),
        }
    }
    children.sort();
    for child in children {
        let Some(name) = child.file_name() else {
            continue;
        };
        match fs::symlink_metadata(&child) {
            Ok(m) => walk(&child, &dest.join(name), &m, plan),
            Err(e) => plan
                .problems
                .push((child.clone(), format!("cannot read: {}", plain(&e)))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Written, read back, matched, and moved into place.
    Copied { bytes: u64, hash: String },
    /// Already at the destination with the same contents (both were hashed).
    Identical { hash: String },
    /// `--quick`: already there with the same size and time; not re-read.
    Present,
    /// Something different is already there; it was left alone.
    Conflict,
}

#[derive(Default)]
pub struct Options<'a> {
    pub overwrite: bool,
    pub quick: bool,
    /// Called with the path of the unverified copy just before it is read
    /// back. Tests use it to damage the copy.
    pub hook: Option<&'a dyn Fn(&Path)>,
}

pub fn hash_file(path: &Path, progress: &mut dyn FnMut(u64)) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("cannot open: {}", plain(&e)))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; BUF];
    let mut total = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("read failed after {total} bytes: {}", plain(&e)))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
        progress(n as u64);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn part_path(dest: &Path) -> PathBuf {
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    dest.with_file_name(format!(".{name}{PART_SUFFIX}"))
}

/// Ask the kernel to forget its in-memory copy of the file, so reading it
/// back comes from the device and not from memory. Best effort.
#[cfg(target_os = "linux")]
fn drop_cache(f: &File) {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is open for the whole call, and the call only
    // gives the kernel a hint about that descriptor.
    unsafe {
        libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
    }
}

#[cfg(not(target_os = "linux"))]
fn drop_cache(_: &File) {}

/// Make the rename itself survive a power cut. Best effort.
fn sync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn same_time(a: &Metadata, b: &Metadata) -> bool {
    match (a.modified(), b.modified()) {
        // Some filesystems keep times only to two seconds.
        (Ok(x), Ok(y)) => x
            .duration_since(y)
            .or_else(|_| y.duration_since(x))
            .is_ok_and(|d| d.as_secs() < 2),
        _ => false,
    }
}

/// Copy one regular file. On any error nothing is left at `dest` that was
/// not there before.
pub fn copy_file(
    src: &Path,
    dest: &Path,
    opts: &Options,
    progress: &mut dyn FnMut(u64),
) -> Result<Outcome, String> {
    let src_meta = fs::metadata(src).map_err(|e| format!("cannot read: {}", plain(&e)))?;
    let size = src_meta.len();

    if let Ok(there) = fs::symlink_metadata(dest) {
        if there.is_dir() {
            return Err("a folder with the same name is in the way".into());
        }
        if there.is_file() && there.len() == size {
            if opts.quick && same_time(&src_meta, &there) {
                return Ok(Outcome::Present);
            }
            let a = hash_file(src, progress)?;
            let b = hash_file(dest, progress)
                .map_err(|e| format!("cannot compare with the file already there: {e}"))?;
            if a == b {
                return Ok(Outcome::Identical { hash: a });
            }
        }
        if !opts.overwrite {
            return Ok(Outcome::Conflict);
        }
    }

    let part = part_path(dest);
    let _ = fs::remove_file(&part);
    set_in_progress(Some(&part));
    let result = write_and_verify(src, dest, &part, &src_meta, opts, progress);
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    set_in_progress(None);
    result
}

fn write_and_verify(
    src: &Path,
    dest: &Path,
    part: &Path,
    src_meta: &Metadata,
    opts: &Options,
    progress: &mut dyn FnMut(u64),
) -> Result<Outcome, String> {
    let mut input = File::open(src).map_err(|e| format!("cannot open: {}", plain(&e)))?;
    let mut out = File::options()
        .write(true)
        .create_new(true)
        .open(part)
        .map_err(|e| format!("cannot create the copy: {}", plain(&e)))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; BUF];
    let mut total = 0u64;
    loop {
        let n = input
            .read(&mut buf)
            .map_err(|e| format!("read failed after {total} bytes: {}", plain(&e)))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])
            .map_err(|e| format!("write failed after {total} bytes: {}", plain(&e)))?;
        total += n as u64;
        progress(n as u64);
    }
    out.sync_all()
        .map_err(|e| format!("cannot flush the copy to the device: {}", plain(&e)))?;
    drop_cache(&out);
    if let Ok(t) = src_meta.modified() {
        let _ = out.set_modified(t);
    }
    drop(out);

    let now = fs::metadata(src).map_err(|e| format!("cannot re-read: {}", plain(&e)))?;
    if now.len() != total || !same_time(&now, src_meta) {
        return Err("the source changed while it was being copied; run again".into());
    }

    let expected = hex::encode(hasher.finalize());
    if let Some(hook) = opts.hook {
        hook(part);
    }
    let got = hash_file(part, progress).map_err(|e| format!("cannot read the copy back: {e}"))?;
    if got != expected {
        return Err(format!(
            "the copy does not match the source when read back (source {}, copy {}); the destination may be faulty",
            &expected[..12],
            &got[..12]
        ));
    }
    let _ = fs::set_permissions(part, src_meta.permissions());
    fs::rename(part, dest)
        .map_err(|e| format!("cannot move the finished copy into place: {}", plain(&e)))?;
    sync_parent(dest);
    Ok(Outcome::Copied {
        bytes: total,
        hash: expected,
    })
}

/// Recreate a link as a link (it is not followed).
pub fn copy_symlink(src: &Path, dest: &Path, overwrite: bool) -> Result<Outcome, String> {
    let target = fs::read_link(src).map_err(|e| format!("cannot read the link: {}", plain(&e)))?;
    if let Ok(there) = fs::symlink_metadata(dest) {
        if there.file_type().is_symlink() && fs::read_link(dest).ok().as_ref() == Some(&target) {
            return Ok(Outcome::Identical {
                hash: String::new(),
            });
        }
        if !overwrite || there.is_dir() {
            return Ok(Outcome::Conflict);
        }
        fs::remove_file(dest).map_err(|e| format!("cannot replace: {}", plain(&e)))?;
    }
    make_link(&target, dest)?;
    Ok(Outcome::Copied {
        bytes: 0,
        hash: String::new(),
    })
}

#[cfg(unix)]
fn make_link(target: &Path, dest: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(target, dest)
        .map_err(|e| format!("cannot create the link: {}", plain(&e)))
}

#[cfg(not(unix))]
fn make_link(_: &Path, _: &Path) -> Result<(), String> {
    Err("links are not copied on this system".into())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    Same,
    Missing,
    Different,
}

/// Compare without writing anything.
pub fn check_file(src: &Path, dest: &Path, progress: &mut dyn FnMut(u64)) -> Result<Check, String> {
    let there = match fs::symlink_metadata(dest) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Check::Missing),
        Err(e) => return Err(format!("cannot read the copy: {}", plain(&e))),
    };
    let here = fs::metadata(src).map_err(|e| format!("cannot read: {}", plain(&e)))?;
    if !there.is_file() || there.len() != here.len() {
        return Ok(Check::Different);
    }
    let a = hash_file(src, progress)?;
    let b = hash_file(dest, progress).map_err(|e| format!("cannot read the copy: {e}"))?;
    Ok(if a == b {
        Check::Same
    } else {
        Check::Different
    })
}

#[cfg(test)]
pub mod testdir {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A fresh empty folder, removed when dropped.
    pub struct TestDir(pub PathBuf);

    impl TestDir {
        pub fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let p = std::env::temp_dir().join(format!(
                "surecopy-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            TestDir(p)
        }
        pub fn path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
        pub fn write(&self, rel: &str, data: &[u8]) -> PathBuf {
            let p = self.path(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            p
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testdir::TestDir;
    use super::*;

    fn quiet() -> impl FnMut(u64) {
        |_| {}
    }

    fn rels(p: &Plan) -> Vec<&str> {
        p.items.iter().map(|i| i.rel.as_str()).collect()
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(PART_SUFFIX))
            .collect()
    }

    #[test]
    fn copies_and_reports_the_hash() {
        let t = TestDir::new();
        let src = t.write("a.txt", b"hello\n");
        let dest = t.path("b.txt");
        let mut seen = 0;
        let out = copy_file(&src, &dest, &Options::default(), &mut |n| seen += n).unwrap();
        assert_eq!(
            out,
            Outcome::Copied {
                bytes: 6,
                // sha256 of "hello\n"
                hash: "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03".into()
            }
        );
        assert_eq!(fs::read(&dest).unwrap(), b"hello\n");
        // Written once and read back once.
        assert_eq!(seen, 12);
        assert!(leftovers(&t.0).is_empty());
        let (a, b) = (fs::metadata(&src).unwrap(), fs::metadata(&dest).unwrap());
        assert!(same_time(&a, &b));
    }

    #[test]
    fn an_identical_file_is_recognised_and_a_different_one_is_left_alone() {
        let t = TestDir::new();
        let src = t.write("a", b"same");
        let dest = t.write("b", b"same");
        let out = copy_file(&src, &dest, &Options::default(), &mut quiet()).unwrap();
        assert!(matches!(out, Outcome::Identical { .. }));

        fs::write(&dest, b"mine").unwrap();
        let out = copy_file(&src, &dest, &Options::default(), &mut quiet()).unwrap();
        assert_eq!(out, Outcome::Conflict);
        assert_eq!(fs::read(&dest).unwrap(), b"mine");

        let opts = Options {
            overwrite: true,
            ..Default::default()
        };
        let out = copy_file(&src, &dest, &opts, &mut quiet()).unwrap();
        assert!(matches!(out, Outcome::Copied { bytes: 4, .. }));
        assert_eq!(fs::read(&dest).unwrap(), b"same");
    }

    #[test]
    fn a_damaged_copy_is_caught_and_nothing_is_left_behind() {
        let t = TestDir::new();
        let src = t.write("a.bin", &vec![7u8; 300_000]);
        let dest = t.path("out/a.bin");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        // Flip one byte after writing, before the read-back.
        let damage = |part: &Path| {
            let mut data = fs::read(part).unwrap();
            data[150_000] ^= 1;
            fs::write(part, data).unwrap();
        };
        let opts = Options {
            hook: Some(&damage),
            ..Default::default()
        };
        let err = copy_file(&src, &dest, &opts, &mut quiet()).unwrap_err();
        assert!(err.contains("does not match"), "{err}");
        assert!(!dest.exists());
        assert!(leftovers(dest.parent().unwrap()).is_empty());
    }

    #[test]
    fn a_failed_overwrite_keeps_the_old_file() {
        let t = TestDir::new();
        let src = t.write("a", b"new contents");
        let dest = t.write("b", b"old");
        let damage = |part: &Path| fs::write(part, b"garbage").unwrap();
        let opts = Options {
            overwrite: true,
            hook: Some(&damage),
            ..Default::default()
        };
        assert!(copy_file(&src, &dest, &opts, &mut quiet()).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"old");
    }

    #[test]
    fn quick_mode_trusts_size_and_time_only_when_both_match() {
        let t = TestDir::new();
        let src = t.write("a", b"12345");
        let dest = t.path("b");
        copy_file(&src, &dest, &Options::default(), &mut quiet()).unwrap();
        let quick = Options {
            quick: true,
            ..Default::default()
        };
        assert_eq!(
            copy_file(&src, &dest, &quick, &mut quiet()).unwrap(),
            Outcome::Present
        );
        // Same size, different time: read and compared instead.
        let f = File::options().write(true).open(&dest).unwrap();
        f.set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
        drop(f);
        let out = copy_file(&src, &dest, &quick, &mut quiet()).unwrap();
        assert!(matches!(out, Outcome::Identical { .. }));
    }

    #[test]
    fn missing_source_and_folder_in_the_way_are_errors() {
        let t = TestDir::new();
        let err = copy_file(
            &t.path("nope"),
            &t.path("x"),
            &Options::default(),
            &mut quiet(),
        );
        assert!(err.unwrap_err().contains("does not exist"));
        let src = t.write("a", b"x");
        fs::create_dir(t.path("d")).unwrap();
        let err = copy_file(&src, &t.path("d"), &Options::default(), &mut quiet());
        assert!(err.unwrap_err().contains("folder"));
    }

    #[test]
    fn plan_puts_things_where_the_rules_say() {
        use std::slice::from_ref;
        let t = TestDir::new();
        let a = t.write("src/a.txt", b"a");
        t.write("src/sub/b.txt", b"b");
        let src = t.path("src");
        fs::create_dir(t.path("existing")).unwrap();

        // One file, new name.
        let p = plan(from_ref(&a), &t.path("copy.txt"), false).unwrap();
        assert_eq!(rels(&p), ["copy.txt"]);
        assert_eq!(p.items[0].dest, t.path("copy.txt"));

        // One file into an existing folder.
        let p = plan(from_ref(&a), &t.path("existing"), false).unwrap();
        assert_eq!(rels(&p), ["a.txt"]);
        assert_eq!(p.items[0].dest, t.path("existing/a.txt"));

        // A folder goes inside the destination under its own name,
        // whether or not the destination exists yet.
        for dest in ["backup", "existing"] {
            let p = plan(from_ref(&src), &t.path(dest), false).unwrap();
            assert_eq!(rels(&p), ["src", "src/a.txt", "src/sub", "src/sub/b.txt"]);
            assert_eq!(p.items[1].dest, t.path(dest).join("src/a.txt"));
            assert_eq!(p.items[3].kind, Kind::File { size: 1 });
        }

        // --contents: what is inside the folder goes straight into the destination.
        let p = plan(from_ref(&src), &t.path("mirror"), true).unwrap();
        assert_eq!(rels(&p), ["", "a.txt", "sub", "sub/b.txt"]);
        assert_eq!(p.items[1].dest, t.path("mirror/a.txt"));
        assert!(plan(from_ref(&a), &t.path("mirror"), true)
            .unwrap_err()
            .contains("--contents"));

        // Several sources go inside the destination.
        let p = plan(&[a.clone(), src.clone()], &t.path("new"), false).unwrap();
        assert_eq!(p.items[0].dest, t.path("new/a.txt"));
        assert_eq!(p.items.len(), 5);
    }

    #[test]
    fn plan_refuses_the_dangerous_cases() {
        use std::slice::from_ref;
        let t = TestDir::new();
        let a = t.write("src/a.txt", b"a");
        let src = t.path("src");
        let err = |s: &[PathBuf], d: &Path, c: bool| plan(s, d, c).unwrap_err();
        assert!(err(from_ref(&src), &t.path("src/inner"), false).contains("into itself"));
        assert!(err(from_ref(&src), &src, false).contains("into itself"));
        assert!(err(from_ref(&src), &src, true).contains("into itself"));
        assert!(err(from_ref(&a), &a, false).contains("same file"));
        assert!(err(from_ref(&a), &src, false).contains("same file"));
        assert!(err(from_ref(&t.path("missing")), &t.path("x"), false).contains("does not exist"));
        assert!(err(&[a.clone(), src.clone()], &a, false).contains("is a file"));
        // A sibling whose name merely starts the same is fine.
        assert!(plan(from_ref(&src), &t.path("src-backup"), false).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_recreated_not_followed() {
        let t = TestDir::new();
        t.write("src/real.txt", b"data");
        std::os::unix::fs::symlink("real.txt", t.path("src/link")).unwrap();
        let p = plan(&[t.path("src")], &t.path("out"), true).unwrap();
        let link = p.items.iter().find(|i| i.rel == "link").unwrap();
        assert_eq!(link.kind, Kind::Symlink);
        fs::create_dir(t.path("out")).unwrap();
        let out = copy_symlink(&link.src, &link.dest, false).unwrap();
        assert!(matches!(out, Outcome::Copied { .. }));
        assert_eq!(
            fs::read_link(t.path("out/link")).unwrap(),
            Path::new("real.txt")
        );
        let again = copy_symlink(&link.src, &link.dest, false).unwrap();
        assert!(matches!(again, Outcome::Identical { .. }));
    }

    #[test]
    fn check_tells_same_missing_and_different_apart() {
        let t = TestDir::new();
        let src = t.write("a", b"content");
        assert_eq!(
            check_file(&src, &t.path("none"), &mut quiet()).unwrap(),
            Check::Missing
        );
        let same = t.write("same", b"content");
        assert_eq!(check_file(&src, &same, &mut quiet()).unwrap(), Check::Same);
        let other = t.write("other", b"c0ntent");
        assert_eq!(
            check_file(&src, &other, &mut quiet()).unwrap(),
            Check::Different
        );
        let short = t.write("short", b"con");
        assert_eq!(
            check_file(&src, &short, &mut quiet()).unwrap(),
            Check::Different
        );
    }
}
