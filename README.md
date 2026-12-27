# ham

**Small SSD? Stash it.** `ham` shows what fills your Mac's disk and gives you the space back, from the command line.

![ham clean in a terminal, listing 28 GB of caches and build files that can go to the Trash](images/terminal.webp)

- **Clean** what can be rebuilt: caches, logs and build output. It goes to the Trash, and you can undo it.
- **See what grew** since last week.
- **Uninstall** apps together with what they left behind.
- **Move** big folders to an external SSD. They keep working from their old place. This part is in beta.

`ham` is free forever and open source, with nothing held back.

## Prefer a window?

[![The HamsterDisk app: folders as bubbles, and a list of what goes to the Trash](images/app.webp)](https://hamsterdisk.com)

This is **HamsterDisk**, coming soon: a separate paid app built on the same engine. It adds the comfort: bubbles to dive
into, wormholes to other drives, and a hamster. See **[hamsterdisk.com](https://hamsterdisk.com)**.

## What is in here

| Folder | What it is |
|---|---|
| `core` | Rust library: scanner, safety rules, cleaning, uninstalling, moving and growth |
| `cli` | The `ham` command, built on `core` |

## Install

You need a Mac, [Rust](https://rustup.rs) and Apple's Command Line Tools (`xcode-select --install`).

```bash
git clone https://github.com/HamsterDisk/ham.git
cd ham
cargo install --locked --path cli
ham scan ~/Downloads
```

This puts `ham` in `~/.cargo/bin`. To remove it: `cargo uninstall hamsterdisk-cli`.

To run it without installing, and to run the tests:

```bash
cargo run --release -p hamsterdisk-cli -- scan ~/Downloads
cargo run --release -p hamsterdisk-cli -- scan --deep ~/Downloads
cargo test --workspace
```

On a Mac with an Intel chip, add `--release`: a check in the debug build of the
`objc2` crate stops there by mistake.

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

## Uninstall an app

```bash
ham uninstall "Some App"                # move only the app to the Trash, after asking
ham uninstall "Some App" --leftovers    # also what it left behind, after showing all of it
ham uninstall "Some App" --leftovers --dry-run  # only show it
ham uninstall "Some App" --also <path>  # also an item that has no tick
ham uninstall "Some App" --keep <path>  # leave an item where it is
ham uninstall --undo                    # put the last app and its data back
ham uninstall --waiting                 # decide about data that waited for its drive
```

Name the app as in Finder, by its bundle ID, or by its path. An app that is in the Trash
already works too: then only what it left behind is listed.

With `--leftovers`:

- Items with the bundle ID of the app, or of a part of it, are ticked. This includes app
  data, so read the list first. It says for each kind what is lost.
- Items where only the name or the start of the ID fits are shown without a tick.
- What another installed app uses too stays. So does everything if there is a second copy
  of the app.
- The private data of the app in `~/Library/Containers` is shown without a tick and without
  its size, because macOS asks you before a program may look inside. To move it too, name it
  with `--also`.
- `~/Library/Group Containers` and the rest of the "never touch" list stay. They are listed,
  so that you can remove them in Finder.

Always:

- The app has to quit first. `ham` never quits it.
- Apps from the App Store and from installers may belong to an administrator. Then move
  the app to the Trash in Finder, and run `ham uninstall` again if you want to remove the rest.

If the app has data that `ham wormhole` moved to a drive, that goes to the Trash of the drive.
If the drive is not connected, the data waits, and `ham` asks you again when you run it with
the drive connected.

## Move to an SSD (beta)

Moving folders is in beta. Keep a backup of what you move, and run `--confirm`, which deletes
the original, only when you have seen that everything works.

```bash
ham wormhole ~/code/big-project            # show the move, ask, copy, check, switch over
ham wormhole --confirm ~/code/big-project  # it works: delete the original, free the space
ham fetch ~/code/big-project               # move it back, with all changes made meanwhile
ham status                                 # moved folders, and whether they can be reached
ham repair                                 # reconnect them after the drive was away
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
- the folder of an app in `~/Library/Application Support` or `~/Library/Caches`, as a whole. Folders of macOS
  and of apps that sync with a cloud stay

npm is told about the new place through its own `cache` setting instead of a link.
Ollama, Docker, Steam, the Android SDK and Xcode's DerivedData have such a setting too, but only
their own apps can change it, so `ham` tells you where it is.

All deletes, renames and links go through `core/src/change.rs`, which checks the
"never touch" list again each time.

The tests use only temporary folders and temporary disk images.

To scan protected folders, turn on Full Disk Access for your terminal in
System Settings > Privacy & Security.

## License

GPL-3.0-only, see [LICENSE](LICENSE). The HamsterDisk name, the logo and the pictures in `images` are not covered by it.
