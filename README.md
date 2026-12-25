# ham

See what fills your Mac's disk, from the command line.

`ham` is the free, open-source tool behind HamsterDisk. It
scans, and moves what can be rebuilt to the Trash. It never deletes anything itself.

| Folder | What it is |
|---|---|
| `core` | Rust library: scanner, safety rules and cleaning |
| `cli` | The `ham` command, built on `core` |

## Build and run

You need Rust and Apple's Command Line Tools.

```bash
cargo run --release -p hamsterdisk-cli -- scan ~/Downloads
cargo run --release -p hamsterdisk-cli -- scan --deep ~/Downloads
cargo test --workspace
```

A quick scan measures every size. A deep scan (`--deep`) can take longer and also
finds how much space deleting would really free, because APFS clones, snapshots and
hard links can share it, and which folders are marked as caches by a
`CACHEDIR.TAG` file.

## Clean

```bash
ham clean --dry-run          # show what would go, from your whole home folder
ham clean ~/code             # the same for one folder, then ask, then move
ham clean --undo             # put the items of the last clean back
```

Only items labeled Safe are moved: caches, logs and build output that a rule in
`core/src/rules.rs` knows. Items that a program is using are left out. Every item is
checked again right before it is moved. Space is freed when you empty the Trash.
Only `core/src/clean.rs` changes anything on the scanned disk.

The tests use only temporary folders and a temporary disk image.

To scan protected folders, turn on Full Disk Access for your terminal in
System Settings > Privacy & Security.

## License

GPL-3.0-only. The HamsterDisk name and logo are not covered by it.
