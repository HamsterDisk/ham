# ham

See what fills your Mac's disk, from the command line.

`ham` is the free, open-source tool behind HamsterDisk. For now it only scans.
It changes nothing on the scanned disk.

| Folder | What it is |
|---|---|
| `core` | Rust library: scanner and safety rules |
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

The tests use only temporary folders and a temporary disk image.

To scan protected folders, turn on Full Disk Access for your terminal in
System Settings > Privacy & Security.

## License

GPL-3.0-only. The HamsterDisk name and logo are not covered by it.
