# ham

See what fills your Mac's disk, from the command line.

`ham` is the free, open-source tool behind HamsterDisk. It scans, shows what grew,
moves what can be rebuilt to the Trash, and moves folders to an external SSD
so that they keep working from their old place.

| Folder | What it is |
|---|---|
| `core` | Rust library: scanner, safety rules, cleaning, moving and growth |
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

## What grew

```bash
ham grew                     # scan your home folder, and compare it with last week
ham grew ~/code              # the same for one folder
```

Each run scans the folder and saves the names and sizes of its folders and files of 5 MB
or more, so that a later run has something to compare with. It compares with the scan of
a week ago, or with the oldest one until there is one. At most one scan a day is kept,
and nothing older than needed. The records are in
`~/Library/Application Support/HamsterDisk/scans.db`, below 1 MB each on most Macs, and
never leave it.

These are not growth, and are left out: a folder that was renamed or moved to the Trash,
one that `ham` moved to a drive or back, and one that only one of the two scans had
permission to read. Copies made in Finder count in full, although APFS stores them only
once.

## Clean

```bash
ham clean --dry-run          # show what would go, from your whole home folder
ham clean ~/code             # the same for one folder, then ask, then move
ham clean --undo             # put the items of the last clean back
ham clean --active           # also clean projects worked on in the last 30 days
ham clean --history          # list every clean that can still be undone
```

Only items labeled Safe are moved: caches, logs and build output that a rule in
`core/src/rules.rs` knows. In `~/Library/Caches` that means caches of known tools, because
some apps keep more than a cache there. Each kind of item says what stops working without
it, and whether cleaning it is worth it. Folders of projects that somebody worked on in
the last 30 days are left out. Folders such
as `node_modules` count only in a Git repository, because installed programs have them
too and can't rebuild them. Items that a program is using are left out, and so
are all caches in the data folder of an app that is running. `ham` names those apps, so you
can quit them and run it again. It never quits an app itself. Every item is
checked again right before it is moved. Space is freed when you empty the Trash.

## Move to an SSD (beta)

```bash
ham stash ~/code/big-project            # show the move, ask, copy, check, switch over
ham stash --confirm ~/code/big-project  # it works: delete the original, free the space
ham fetch ~/code/big-project            # move it back, with all changes made meanwhile
ham status                              # moved folders, and whether they can be reached
ham repair                              # reconnect them after the drive was away
```

1. The folder is copied to `HamsterDisk/<number>/data` on the drive.
2. Every file is read back from the drive and compared by its hash.
3. If the original changed meanwhile, the changes are copied and checked too.
4. The original is renamed, and a link takes its place in one step.
5. The original stays until you say `--confirm`. Only that deletes it for good.

Each step is written down before it is taken, so an interrupted move can go on or be
undone. `ham repair` finds a folder by the drive's ID, a macOS bookmark, the ID file
`move.json`, or its contents. It never merges two folders: if there is a new one at
the old place, it asks.

The drive must use APFS. While in beta, these kinds of folders can move:

- projects, as a whole
- your own folders, such as one in Movies or Documents
- package caches: npm, Gradle, Cargo, Go and Maven
- AI models of Hugging Face and LM Studio
- Xcode archives and device support

npm is told about the new place through its own `cache` setting instead of a link.
Ollama, Docker and Xcode's DerivedData have such a setting too, but only their own
apps can change it, so `ham` tells you where it is.

All deletes, renames and links go through `core/src/change.rs`, which checks the
"never touch" list again each time.

The tests use only temporary folders and temporary disk images.

To scan protected folders, turn on Full Disk Access for your terminal in
System Settings > Privacy & Security.

## License

GPL-3.0-only. The HamsterDisk name and logo are not covered by it.
