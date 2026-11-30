# Release checklist: surecopy

Run through this before every tagged release.

## Before

- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass locally
- [ ] CI is green on `main` for Linux, macOS and Windows
- [ ] No known bug that gives a wrong answer silently (a crash is better than a wrong result)
- [ ] `Cargo.toml` version and `CHANGELOG.md` are updated
- [ ] README examples still match what the program prints
- [ ] No real data in the repository: sample files use reserved names (`.example`) and documentation IP ranges only
- [ ] No secrets, keys or tokens in the history (`git log -p | grep -iE "key|token|secret"` reviewed)

## Release

- [ ] Tag: `git tag v<version> && git push origin v<version>`
- [ ] The Release workflow finishes for all three targets
- [ ] Download one archive, check it against its `.sha256` file, run `surecopy --version` and the quick start

## After

- [ ] Release notes on GitHub match the changelog
- [ ] Install from scratch works: `cargo install --git https://github.com/purvanshbhatt/surecopy`
- [ ] Open issues that the release fixes are closed

## Take it back if

- The program reports success on input it handled wrongly
- An install method in the README no longer works
- A sample or test file turns out to contain real data

To take a release back: mark it as a pre-release on GitHub, delete the tag if nobody has installed it yet, fix, and tag a new patch version. Never move an existing tag.
