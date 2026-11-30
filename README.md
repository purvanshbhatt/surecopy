# surecopy

`cp` that proves the copy. Every file is written, read back from the destination, and compared with the source before it gets its real name.

![surecopy copies a folder and verifies it, then on a second run refuses to overwrite a file that was changed at the destination, and --check reports the difference](docs/img/demo.png)

```
$ surecopy photos /mnt/backup
Copied 8 files, 108.0 MB, in 0.4s (290.5 MB/s).
Each one was read back from the destination and matched the source.
```

Run the same command again and it carries on from where it stopped, re-checks what is already there, and never touches a file that differs:

```
$ surecopy photos /mnt/backup
Nothing needed copying.
7 files already there with the same contents.
Left alone because something different is already there (1). Use --overwrite to replace:
  photos/readme.txt
```

## What `cp` does not do

| | `cp -r` | `surecopy` |
|---|---|---|
| Checks what reached the destination | No | Reads every file back and compares SHA-256 |
| Failure halfway through a file | Leaves a truncated file under the real name | The file appears only once it is complete and verified |
| A file already at the destination | Replaced without a word | Compared. Identical: skipped. Different: left alone and reported |
| One file fails | Easy to miss in the output | Carries on, lists every failure at the end, exits with code 2 |
| Running it again | Copies everything again, and puts it in `dest/src` instead of `dest` | Copies only what is missing, to the same place |
| Destination too small | Fails when the device fills up | Checks free space first and refuses to start |
| Ctrl-C | Leaves a partial file | Removes the one unfinished file |
| Proof for later | None | `--manifest` writes a list `sha256sum -c` can check |

## Install

```bash
cargo install --git https://github.com/purvanshbhatt/surecopy
```

Or download a ready-made program, no Rust needed. Linux (x86-64):

```bash
curl -fsSLO https://github.com/purvanshbhatt/surecopy/releases/download/v0.1.0/surecopy-v0.1.0-x86_64-unknown-linux-gnu.tar.gz
tar -xzf surecopy-v0.1.0-x86_64-unknown-linux-gnu.tar.gz ./surecopy
sudo mv surecopy /usr/local/bin/
```

macOS (Apple silicon) and Windows builds, and a `.sha256` for each, are on the [releases page](https://github.com/purvanshbhatt/surecopy/releases).

## Use

```bash
surecopy photos /mnt/backup              # makes /mnt/backup/photos
surecopy a.txt b.txt notes/ /mnt/backup  # several things into one folder
surecopy report.pdf report-final.pdf     # one file under a new name
surecopy --contents photos /mnt/mirror   # what is inside photos, straight into /mnt/mirror

surecopy --check photos /mnt/backup      # copy nothing; report missing or different files
surecopy --move video.mkv /mnt/nas/      # delete the original only after the copy is verified
surecopy photos /mnt/backup --manifest photos.sha256   # keep the hashes
surecopy -n photos /mnt/backup           # show what would happen
```

No `-r` is needed. Folders are always copied whole.

### Where things go

The rules are chosen so the same command always does the same thing:

- A folder goes **inside** the destination, under its own name. The destination is created if needed.
- With `--contents`, what is inside the folder goes straight into the destination.
- Several sources go inside the destination.
- A single file goes inside the destination when that is a folder (or ends in `/`). Otherwise the destination is the new file name.

This differs from `cp -r src dest`, which makes `dest` a copy of `src` the first time and `dest/src` the second time.

### Options

| Option | Meaning |
|---|---|
| `--contents` | Copy what is inside each source folder, without the folder itself |
| `--overwrite` | Replace destination files that differ. The old file stays until the new one is verified |
| `--quick` | Do not re-read files already at the destination when size and time match. Faster on re-runs; those files are reported as not re-read |
| `--move` | Delete each original after its copy is verified. Files skipped by `--quick`, conflicts and failures keep their originals |
| `--check` | Compare only. Exit code 2 when anything is missing or different |
| `-n`, `--dry-run` | Show what would be done |
| `--manifest FILE` | Write `hash  path` lines for every verified file |
| `--no-space-check` | Start even when the destination looks too small |
| `-v`, `--verbose` | Name every file |
| `-q`, `--quiet` | No progress line |
| `--json` | Print the result as JSON |

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Every file is at the destination and was verified (or, with `--quick`, was already there with the same size and time) |
| 1 | Nothing was done: bad command, missing source, not enough room |
| 2 | Finished, and some files were not copied: failures, or different files already at the destination |
| 130 | Interrupted. The unfinished file was removed |

## How one file is copied

1. The source is read once. Each block is hashed and written to a hidden file next to the destination (`.name.surecopy-part`).
2. That file is flushed to the device. On Linux the kernel is then asked to drop its in-memory copy.
3. The source is checked again. If it changed during the copy, the file fails with a message and you run again.
4. The hidden file is read back and hashed. If the two hashes differ, it is deleted and the file is reported as failed.
5. Permissions and modification time are set, and the file is renamed to its real name.

## Speed

It is slower than `cp`, on purpose: every byte is read twice and hashed twice, and it does not use the shortcuts (`reflink`, `copy_file_range`) that skip the data.

Measured on the development machine, 406 MB in 301 files, everything already in memory: `cp -r` took 0.15 s and `surecopy` took 1.2 s. That is the worst case for the comparison. When the device is the slow part, expect roughly twice the time of `cp`, because the data is read back from it.

Use `cp` when speed matters and the copy is easy to redo. Use this when the copy must be right.

## Limits

- **Kept:** contents, folder structure, modification times, permission bits, symbolic links (recreated as links, not followed).
- **Not kept:** owner and group, extended attributes, ACLs, hard links (each becomes a separate file), sparse regions (holes are written out).
- Devices, sockets and pipes are skipped and listed.
- It does not delete anything at the destination that is not in the source. It is a copy tool, not a sync tool.
- One file at a time, no network protocol. For remote copies use `rsync` or `rclone`.
- The read-back comes from the device only where the system honours the request to drop cached data: Linux on ordinary filesystems. Elsewhere it may be served from memory, which still catches errors in the copy path but not a device that stored the wrong bytes. `--check` in a later session (after a remount or reboot) closes that gap.
- A file that is being written to while it is copied fails rather than being copied in an unknown state.
- If the program is killed outright (`kill -9`, power loss), one hidden `.surecopy-part` file can remain. The next run replaces it.
- Symbolic links are recreated on Linux and macOS only.

## Other tools

There are many `cp` replacements. Tools such as `cpx` and `xcp` aim at speed and progress display, and some (`better-cp`, `bcmr`, `ripsync`) can verify as an option. `rsync -c` compares checksums but does not read the written file back. surecopy does one thing: it makes verification the default and refuses to leave anything half-done. If you need speed, parallelism or remote copies, use one of those.

## Licence

MIT
