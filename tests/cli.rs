//! End-to-end tests: run the real program on real folders.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "surecopy-cli-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
    fn write(&self, rel: &str, data: &[u8]) {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    /// A small tree with a nested folder, an empty file and a larger file.
    fn with_tree() -> Self {
        let d = Dir::new();
        d.write("src/a.txt", b"hello\n");
        d.write("src/empty", b"");
        d.write("src/sub/deep/b.bin", &vec![42u8; 2_500_000]);
        d.write("src/sub/name with spaces.txt", b"spaces");
        d
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str], cwd: &Path) -> (i32, String, String) {
    let out: Output = Command::new(env!("CARGO_BIN_EXE_surecopy"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn files_under(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(
                    p.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    out.sort();
    out
}

#[test]
fn copies_a_tree_then_finds_nothing_left_to_do() {
    let d = Dir::with_tree();
    let (code, out, err) = run(&["src", "backup", "--manifest", "sums.txt"], &d.0);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("Copied 4 files"), "{out}");
    assert!(out.contains("read back"), "{out}");
    assert_eq!(
        files_under(&d.path("backup/src")),
        files_under(&d.path("src"))
    );
    assert_eq!(
        fs::read(d.path("backup/src/sub/deep/b.bin")).unwrap(),
        vec![42u8; 2_500_000]
    );
    assert!(files_under(&d.0)
        .iter()
        .all(|f| !f.ends_with(".surecopy-part")));

    let sums = fs::read_to_string(d.path("sums.txt")).unwrap();
    assert_eq!(sums.lines().count(), 4);
    assert!(sums
        .contains("5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03  src/a.txt"));
    assert!(sums
        .contains("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  src/empty"));

    // The same command again: everything is compared, nothing is written,
    // and nothing is nested one level deeper.
    let (code, out, _) = run(&["src", "backup"], &d.0);
    assert_eq!(code, 0);
    assert!(out.contains("Nothing needed copying"), "{out}");
    assert!(
        out.contains("4 files already there with the same contents"),
        "{out}"
    );
    assert!(!d.path("backup/src/src").exists());
}

#[test]
fn contents_mode_mirrors_a_folder_and_is_repeatable() {
    let d = Dir::with_tree();
    let (code, out, _) = run(&["--contents", "src", "mirror"], &d.0);
    assert_eq!(code, 0, "{out}");
    assert_eq!(files_under(&d.path("mirror")), files_under(&d.path("src")));
    let (code, out, _) = run(&["--contents", "src", "mirror"], &d.0);
    assert_eq!(code, 0);
    assert!(out.contains("Nothing needed copying"), "{out}");
}

#[test]
fn a_different_file_at_the_destination_is_kept_unless_told_otherwise() {
    let d = Dir::with_tree();
    d.write("backup/src/a.txt", b"edited at the destination\n");
    let (code, out, _) = run(&["src", "backup"], &d.0);
    assert_eq!(code, 2, "{out}");
    assert!(
        out.contains("Left alone") && out.contains("src/a.txt"),
        "{out}"
    );
    assert!(out.contains("Copied 3 files"), "{out}");
    assert_eq!(
        fs::read(d.path("backup/src/a.txt")).unwrap(),
        b"edited at the destination\n"
    );

    let (code, out, _) = run(&["--overwrite", "src", "backup"], &d.0);
    assert_eq!(code, 0, "{out}");
    assert_eq!(fs::read(d.path("backup/src/a.txt")).unwrap(), b"hello\n");
}

#[test]
fn check_reports_missing_and_different_without_writing() {
    let d = Dir::with_tree();
    assert_eq!(run(&["src", "backup"], &d.0).0, 0);
    let (code, out, _) = run(&["--check", "src", "backup"], &d.0);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("4 files checked"), "{out}");

    fs::remove_file(d.path("backup/src/empty")).unwrap();
    let mut data = fs::read(d.path("backup/src/sub/deep/b.bin")).unwrap();
    data[1_000_000] ^= 0x10;
    fs::write(d.path("backup/src/sub/deep/b.bin"), data).unwrap();
    let before = files_under(&d.path("backup"));
    let (code, out, _) = run(&["--check", "src", "backup"], &d.0);
    assert_eq!(code, 2, "{out}");
    assert!(
        out.contains("Missing from the destination (1)") && out.contains("src/empty"),
        "{out}"
    );
    assert!(
        out.contains("Different at the destination (1)") && out.contains("src/sub/deep/b.bin"),
        "{out}"
    );
    assert_eq!(files_under(&d.path("backup")), before);
}

#[test]
fn move_deletes_originals_only_after_they_are_verified() {
    let d = Dir::with_tree();
    // One file is already at the destination with other contents: it must survive on both sides.
    d.write("archive/src/a.txt", b"something else");
    let (code, out, _) = run(&["--move", "src", "archive"], &d.0);
    assert_eq!(code, 2, "{out}");
    assert!(
        d.path("src/a.txt").exists(),
        "the conflicting original must be kept"
    );
    assert_eq!(
        fs::read(d.path("archive/src/a.txt")).unwrap(),
        b"something else"
    );
    assert!(!d.path("src/empty").exists());
    assert!(
        !d.path("src/sub").exists(),
        "emptied source folders are removed"
    );
    assert_eq!(
        fs::read(d.path("archive/src/sub/name with spaces.txt")).unwrap(),
        b"spaces"
    );
    assert!(out.contains("Deleted 3 originals"), "{out}");
}

#[test]
fn dry_run_and_bad_input_change_nothing() {
    let d = Dir::with_tree();
    let (code, out, _) = run(&["-n", "src", "backup"], &d.0);
    assert_eq!(code, 0);
    assert!(
        out.contains("Would handle 4 files") && out.contains("Nothing was changed"),
        "{out}"
    );
    assert!(!d.path("backup").exists());

    let (code, _, err) = run(&["only-one-path"], &d.0);
    assert_eq!(code, 1, "a mistyped command is 1, never 2: {err}");
    assert_eq!(run(&["--help"], &d.0).0, 0);
    let (code, _, err) = run(&["missing", "backup"], &d.0);
    assert_eq!(code, 1);
    assert!(err.contains("does not exist"), "{err}");
    let (code, _, err) = run(&["src", "src/inside"], &d.0);
    assert_eq!(code, 1);
    assert!(err.contains("into itself"), "{err}");
    assert!(!d.path("backup").exists() && !d.path("src/inside").exists());
}

#[test]
fn json_summary_is_machine_readable() {
    let d = Dir::with_tree();
    let (code, out, _) = run(&["--json", "src/a.txt", "copy.txt"], &d.0);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("\"ok\": true") && out.contains("\"copied\": 1"),
        "{out}"
    );
    assert_eq!(fs::read(d.path("copy.txt")).unwrap(), b"hello\n");
}
