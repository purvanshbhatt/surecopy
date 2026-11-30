# ADR-001: Verify every file by reading it back, before it gets its name

**Status:** Accepted
**Date:** 2026-11-29
**Deciders:** Purvansh Bhatt

## Context

`cp` reports success when the kernel accepts the data. It does not check what reached the device, it leaves a truncated file under the real name when it fails halfway, and it replaces existing files without a word. People copying things they cannot lose (photos to a new drive, evidence to a working copy, a backup before reinstalling) work around this with `rsync -c`, `sha256sum` on both sides, or by hoping.

Several newer copy tools exist. Most compete on speed and offer verification as an option.

## Decision

Verification is not an option. For every file:

1. Read the source once, hashing (SHA-256) while writing to a hidden temporary file next to the destination.
2. Flush the temporary file to the device (`fsync`) and, on Linux, ask the kernel to drop its cached pages for it.
3. Check the source did not change in the meantime.
4. Read the temporary file back and hash it. If the hashes differ, delete it and report the file as failed.
5. Rename it to its real name (atomic on one filesystem), then flush the folder.

A destination file that already exists is hashed and compared. Identical: nothing to do. Different: left alone unless `--overwrite`.

## Options considered

| | A. Read back before rename (chosen) | B. Hash while copying only | C. Trust the filesystem (`cp`) |
|---|---|---|---|
| Catches a bad cable, card or drive | Yes | No: it hashes what was sent, not what was stored | No |
| Half-written file under the real name | Never | Depends | Yes, on failure |
| Cost | Every byte read twice, hashed twice | One pass | One pass, can use reflinks |
| Works on any filesystem | Yes | Yes | Yes |

## Trade-offs

- It is slower than `cp` by design: at least two passes over the data, and no reflink or `copy_file_range` shortcuts, because those skip the bytes we want to check.
- The read-back is only as honest as the cache drop. On Linux the kernel is asked to forget the pages first. On other systems, and on filesystems that ignore the hint, the read-back may be served from memory, which still catches corruption in the copy path but not a device that stored the wrong bytes.
- One file at a time. Parallel copying helps on fast SSDs and hurts on the USB drives and SD cards this tool is mostly for.
- Destination rules differ from `cp -r` on purpose: a folder always lands inside the destination under its own name, so running the command again continues the same copy and never nests a second copy inside the first.

## Consequences

- A run that ends with exit code 0 means every file was read back and matched.
- Re-running after any failure is safe and is the way to resume.
- Ownership, extended attributes, ACLs, hard links and sparse regions are not preserved. Modification times and permission bits are.
- Exit code 2 is reserved for "some files were not copied", so usage errors use 1.

## Layout

- `src/engine.rs`: where things go (`plan`), copying one file (`copy_file`), links, `check_file`, and the unit tests.
- `src/main.rs`: command line, progress line, free-space check, `--move`, manifest, summary.
- `tests/cli.rs`: end-to-end tests that run the built program on real folders.
