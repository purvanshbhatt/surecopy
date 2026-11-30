//! surecopy: cp that proves the copy.

mod engine;

use clap::Parser;
use engine::{Check, Item, Kind, Options, Outcome, Plan};
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "surecopy",
    version,
    about = "cp that proves the copy: every file is read back and compared before it gets its name",
    override_usage = "surecopy [OPTIONS] <SOURCE>... <DEST>",
    after_help = "Examples:\n  surecopy photos /mnt/backup          makes /mnt/backup/photos; run it again to carry on after a failure\n  surecopy --check photos /mnt/backup  copy nothing, report what is missing or different\n  surecopy --move video.mkv /mnt/nas/  delete the original only after the copy is verified"
)]
struct Cli {
    /// What to copy, then where to. A folder goes inside DEST under its own name
    #[arg(required = true, num_args = 2.., value_name = "PATHS")]
    paths: Vec<PathBuf>,
    /// Put what is inside each SOURCE folder straight into DEST, without the folder itself
    #[arg(long)]
    contents: bool,
    /// Replace files at the destination that differ (default: leave them and report)
    #[arg(long)]
    overwrite: bool,
    /// Skip re-reading files already at the destination when size and time match
    #[arg(long)]
    quick: bool,
    /// Delete each source after its copy has been verified
    #[arg(long = "move")]
    move_: bool,
    /// Copy nothing: compare source and destination and report
    #[arg(long, conflicts_with_all = ["move_", "overwrite"])]
    check: bool,
    /// Show what would be done and stop
    #[arg(short = 'n', long)]
    dry_run: bool,
    /// Write a SHA-256 list of the copied files (readable by `sha256sum -c`)
    #[arg(long, value_name = "FILE")]
    manifest: Option<PathBuf>,
    /// Start even when the destination looks too small
    #[arg(long)]
    no_space_check: bool,
    /// Name every file as it is handled
    #[arg(short, long)]
    verbose: bool,
    /// No progress line
    #[arg(short, long)]
    quiet: bool,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
}

fn size(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "kB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} bytes")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn count(n: usize, one: &str) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    format!("{out} {one}{}", if n == 1 { "" } else { "s" })
}

fn span(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h {}m", s / 3600, s % 3600 / 60)
    } else if s >= 60 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{:.1}s", d.as_secs_f64())
    }
}

/// One line on the terminal, redrawn in place. Work is counted in bytes
/// handled; every file is handled twice (written, then read back).
struct Progress {
    on: bool,
    total: u64,
    done: u64,
    start: Instant,
    drawn: Instant,
}

impl Progress {
    fn new(total: u64, on: bool) -> Self {
        let now = Instant::now();
        Progress {
            on,
            total,
            done: 0,
            start: now,
            drawn: now - Duration::from_secs(1),
        }
    }

    fn add(&mut self, n: u64, name: &str) {
        self.done += n;
        if !self.on || self.drawn.elapsed() < Duration::from_millis(100) {
            return;
        }
        self.drawn = Instant::now();
        let secs = self.start.elapsed().as_secs_f64().max(0.001);
        let rate = self.done as f64 / secs;
        let left = self.total.saturating_sub(self.done) as f64 / rate.max(1.0);
        let pct = (self.done * 100)
            .checked_div(self.total)
            .map_or(100, |p| p.min(100));
        let short: String = name
            .chars()
            .rev()
            .take(40)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        eprint!(
            "\r\x1b[K{pct:>3}%  {} of {}  {}/s  {} left  {short}",
            size(self.done / 2),
            size(self.total / 2),
            size((rate / 2.0) as u64),
            span(Duration::from_secs_f64(left)),
        );
        let _ = std::io::stderr().flush();
    }

    fn clear(&self) {
        if self.on {
            eprint!("\r\x1b[K");
        }
    }
}

#[derive(Default)]
struct Tally {
    copied: usize,
    copied_bytes: u64,
    identical: usize,
    present: usize,
    links: usize,
    moved: usize,
    conflicts: Vec<String>,
    failed: Vec<(String, String)>,
    skipped: Vec<String>,
    missing: Vec<String>,
    different: Vec<String>,
    manifest: Vec<(String, String)>,
}

fn first_existing(p: &Path) -> PathBuf {
    let mut cur = engine::resolve(p);
    while !cur.exists() {
        if !cur.pop() {
            break;
        }
    }
    cur
}

/// Bytes that will have to be written: files not at the destination yet, or
/// there with a different size.
fn bytes_needed(plan: &Plan) -> u64 {
    plan.items
        .iter()
        .filter_map(|i| match i.kind {
            Kind::File { size } => match fs::symlink_metadata(&i.dest) {
                Ok(m) if m.is_file() && m.len() == size => None,
                _ => Some(size),
            },
            _ => None,
        })
        .sum()
}

fn handle(item: &Item, cli: &Cli, tally: &mut Tally, progress: &mut Progress) {
    let rel = item.rel.clone();
    match item.kind {
        Kind::Dir => {
            if !cli.check {
                if let Err(e) = fs::create_dir_all(&item.dest) {
                    tally.failed.push((
                        rel,
                        format!("cannot create the folder: {}", engine::plain(&e)),
                    ));
                }
            }
        }
        Kind::Special => tally.skipped.push(rel),
        Kind::Symlink if cli.check => {
            let same = fs::read_link(&item.src)
                .ok()
                .is_some_and(|t| fs::read_link(&item.dest).ok() == Some(t));
            if same {
                tally.identical += 1;
            } else if fs::symlink_metadata(&item.dest).is_ok() {
                tally.different.push(rel);
            } else {
                tally.missing.push(rel);
            }
        }
        Kind::Symlink => match engine::copy_symlink(&item.src, &item.dest, cli.overwrite) {
            Ok(Outcome::Conflict) => tally.conflicts.push(rel),
            Ok(out) => {
                tally.links += usize::from(matches!(out, Outcome::Copied { .. }));
                if cli.verbose {
                    progress.clear();
                    println!("link     {rel}");
                }
                remove_source(item, cli, tally);
            }
            Err(e) => tally.failed.push((rel, e)),
        },
        Kind::File { size } => {
            let budget = size * 2;
            let mut used = 0u64;
            let mut tick = |n: u64| {
                let n = n.min(budget - used);
                used += n;
                progress.add(n, &rel);
            };
            if cli.check {
                let result = engine::check_file(&item.src, &item.dest, &mut tick);
                progress.add(budget - used, &rel);
                match result {
                    Ok(Check::Same) => tally.identical += 1,
                    Ok(Check::Missing) => tally.missing.push(rel),
                    Ok(Check::Different) => tally.different.push(rel),
                    Err(e) => tally.failed.push((rel, e)),
                }
                return;
            }
            let opts = Options {
                overwrite: cli.overwrite,
                quick: cli.quick,
                hook: None,
            };
            let result = engine::copy_file(&item.src, &item.dest, &opts, &mut tick);
            progress.add(budget - used, &rel);
            let word = match &result {
                Ok(Outcome::Copied { .. }) => "copied",
                Ok(Outcome::Identical { .. }) => "same",
                Ok(Outcome::Present) => "present",
                Ok(Outcome::Conflict) => "differs",
                Err(_) => "FAILED",
            };
            if cli.verbose {
                progress.clear();
                println!("{word:<8} {rel}");
            }
            match result {
                Ok(Outcome::Copied { bytes, hash }) => {
                    tally.copied += 1;
                    tally.copied_bytes += bytes;
                    tally.manifest.push((hash, rel));
                    remove_source(item, cli, tally);
                }
                Ok(Outcome::Identical { hash }) => {
                    tally.identical += 1;
                    tally.manifest.push((hash, rel));
                    remove_source(item, cli, tally);
                }
                // Not re-read, so not proven: the source is never deleted on this basis.
                Ok(Outcome::Present) => tally.present += 1,
                Ok(Outcome::Conflict) => tally.conflicts.push(rel),
                Err(e) => tally.failed.push((rel, e)),
            }
        }
    }
}

fn remove_source(item: &Item, cli: &Cli, tally: &mut Tally) {
    if !cli.move_ {
        return;
    }
    match fs::remove_file(&item.src) {
        Ok(()) => tally.moved += 1,
        Err(e) => tally.failed.push((
            item.rel.clone(),
            format!(
                "copied and verified, but the original could not be deleted: {}",
                engine::plain(&e)
            ),
        )),
    }
}

fn list(out: &mut String, title: &str, names: &[String]) {
    if names.is_empty() {
        return;
    }
    out.push_str(&format!("{title}\n"));
    for n in names.iter().take(20) {
        out.push_str(&format!("  {n}\n"));
    }
    if names.len() > 20 {
        out.push_str(&format!("  ... and {} more\n", names.len() - 20));
    }
}

fn summary(t: &Tally, cli: &Cli, took: Duration) -> String {
    let mut out = String::new();
    if cli.check {
        let bad = t.missing.len() + t.different.len() + t.failed.len();
        if bad == 0 {
            out.push_str(&format!(
                "{} checked in {}. Every one is at the destination with the same contents.\n",
                count(t.identical, "file"),
                span(took)
            ));
        } else {
            out.push_str(&format!(
                "{} match. {bad} {} not.\n",
                count(t.identical, "file"),
                if bad == 1 { "does" } else { "do" }
            ));
        }
        list(
            &mut out,
            &format!("Missing from the destination ({}):", t.missing.len()),
            &t.missing,
        );
        list(
            &mut out,
            &format!("Different at the destination ({}):", t.different.len()),
            &t.different,
        );
    } else {
        if t.copied == 0 {
            out.push_str("Nothing needed copying.\n");
        } else {
            let rate = t.copied_bytes as f64 / took.as_secs_f64().max(0.001);
            out.push_str(&format!(
                "Copied {}, {}, in {} ({}/s).\n",
                count(t.copied, "file"),
                size(t.copied_bytes),
                span(took),
                size(rate as u64)
            ));
            out.push_str("Each one was read back from the destination and matched the source.\n");
        }
        if t.links > 0 {
            out.push_str(&format!("Recreated {}.\n", count(t.links, "link")));
        }
        if t.identical > 0 {
            out.push_str(&format!(
                "{} already there with the same contents.\n",
                count(t.identical, "file")
            ));
        }
        if t.present > 0 {
            out.push_str(&format!(
                "{} already there with the same size and time (not re-read: --quick).\n",
                count(t.present, "file")
            ));
        }
        if cli.move_ {
            out.push_str(&format!(
                "Deleted {} after verifying the copy.\n",
                count(t.moved, "original")
            ));
        }
        list(
            &mut out,
            &format!(
                "Left alone because something different is already there ({}). Use --overwrite to replace:",
                t.conflicts.len()
            ),
            &t.conflicts,
        );
    }
    list(
        &mut out,
        &format!("Skipped: devices, sockets and pipes ({}):", t.skipped.len()),
        &t.skipped,
    );
    if !t.failed.is_empty() {
        out.push_str(&format!("Failed ({}):\n", t.failed.len()));
        for (name, why) in t.failed.iter().take(20) {
            out.push_str(&format!("  {name}: {why}\n"));
        }
        if t.failed.len() > 20 {
            out.push_str(&format!("  ... and {} more\n", t.failed.len() - 20));
        }
    }
    out
}

fn run(cli: &Cli) -> Result<ExitCode, String> {
    let (dest, sources) = cli.paths.split_last().expect("clap requires two paths");
    let plan = engine::plan(sources, dest, cli.contents)?;
    let files: Vec<&Item> = plan
        .items
        .iter()
        .filter(|i| matches!(i.kind, Kind::File { .. }))
        .collect();
    let bytes: u64 = files
        .iter()
        .map(|i| {
            if let Kind::File { size } = i.kind {
                size
            } else {
                0
            }
        })
        .sum();

    if cli.dry_run {
        let new = files
            .iter()
            .filter(|i| fs::symlink_metadata(&i.dest).is_err())
            .count();
        if cli.verbose {
            for i in &plan.items {
                println!("{} -> {}", i.src.display(), i.dest.display());
            }
        }
        println!(
            "Would handle {} ({}): {} new, {} already at the destination and to be compared.",
            count(files.len(), "file"),
            size(bytes),
            new,
            files.len() - new
        );
        println!("Nothing was changed.");
        return Ok(ExitCode::SUCCESS);
    }

    if !cli.check && !cli.no_space_check {
        let needed = bytes_needed(&plan);
        let room = first_existing(&plan.base);
        if let Ok(free) = fs4::available_space(&room) {
            if needed > free {
                return Err(format!(
                    "not enough room: {} to write, {} free at {}. Nothing was copied. (--no-space-check starts anyway.)",
                    size(needed),
                    size(free),
                    room.display()
                ));
            }
        }
    }
    if !cli.check {
        fs::create_dir_all(&plan.base).map_err(|e| {
            format!(
                "cannot create {}: {}",
                plan.base.display(),
                engine::plain(&e)
            )
        })?;
    }

    let start = Instant::now();
    let mut tally = Tally::default();
    for (path, why) in &plan.problems {
        tally.failed.push((path.display().to_string(), why.clone()));
    }
    let show = !cli.quiet && !cli.json && std::io::stderr().is_terminal();
    let mut progress = Progress::new(bytes * 2, show);
    for item in &plan.items {
        handle(item, cli, &mut tally, &mut progress);
    }
    progress.clear();

    // Folders last, deepest first: give copies the source's time, and in
    // --move mode remove source folders that are now empty.
    for item in plan.items.iter().rev().filter(|i| i.kind == Kind::Dir) {
        if cli.check {
            break;
        }
        #[cfg(unix)]
        if let (Ok(meta), Ok(dir)) = (fs::metadata(&item.src), fs::File::open(&item.dest)) {
            if let Ok(t) = meta.modified() {
                let _ = dir.set_modified(t);
            }
        }
        if cli.move_ {
            let _ = fs::remove_dir(&item.src);
        }
    }

    if let Some(path) = &cli.manifest {
        let text: String = tally
            .manifest
            .iter()
            .map(|(h, rel)| format!("{h}  {rel}\n"))
            .collect();
        fs::write(path, text)
            .map_err(|e| format!("cannot write {}: {}", path.display(), engine::plain(&e)))?;
    }

    let took = start.elapsed();
    let trouble =
        tally.failed.len() + tally.conflicts.len() + tally.missing.len() + tally.different.len();
    if cli.json {
        let failed: Vec<_> = tally
            .failed
            .iter()
            .map(|(p, why)| serde_json::json!({"path": p, "reason": why}))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": trouble == 0, "seconds": took.as_secs_f64(),
                "copied": tally.copied, "copied_bytes": tally.copied_bytes,
                "identical": tally.identical, "present_not_reread": tally.present,
                "links": tally.links, "originals_deleted": tally.moved,
                "conflicts": tally.conflicts, "missing": tally.missing,
                "different": tally.different, "skipped": tally.skipped, "failed": failed,
            }))
            .map_err(|e| e.to_string())?
        );
    } else {
        print!("{}", summary(&tally, cli, took));
        if let Some(path) = &cli.manifest {
            println!(
                "Wrote {} hashes to {}. Check later with: (cd {} && sha256sum -c {})",
                tally.manifest.len(),
                path.display(),
                plan.base.display(),
                engine::resolve(path).display()
            );
        }
    }
    Ok(if trouble == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}

fn main() -> ExitCode {
    // Exit code 2 means "some files were not copied", so a mistyped command
    // must not also exit with 2.
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(u8::from(e.use_stderr()));
        }
    };
    // Ctrl-C, or the terminal closing: remove the one unfinished copy and stop.
    let _ = ctrlc::set_handler(|| {
        engine::discard_in_progress();
        if std::io::stderr().is_terminal() {
            eprint!("\r\x1b[K");
        }
        eprintln!("Stopped. No half-written file was left behind. Run the same command again to carry on.");
        std::process::exit(130);
    });
    match run(&cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("surecopy: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_counts_and_spans_read_naturally() {
        assert_eq!(size(0), "0 bytes");
        assert_eq!(size(999), "999 bytes");
        assert_eq!(size(1_500), "1.5 kB");
        assert_eq!(size(8_300_000_000), "8.3 GB");
        assert_eq!(count(1, "file"), "1 file");
        assert_eq!(count(1204, "file"), "1,204 files");
        assert_eq!(span(Duration::from_secs(72)), "1m 12s");
        assert_eq!(span(Duration::from_millis(1500)), "1.5s");
    }
}
