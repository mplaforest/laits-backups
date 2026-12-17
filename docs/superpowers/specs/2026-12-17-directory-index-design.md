# Directory index daemon: design

Status: draft, awaiting approval (2026-12-17)

## Intent

Opening a folder in the backup picker currently runs `find` over SSH on every
expand, so browsing is slow. Move directory listings into a local MariaDB
database that a background daemon keeps current, so the picker reads from the
database and opens immediately. The daemon also notices new directories as
they appear on each host.

## Goals

- The picker lists directories from the database, not from live SSH calls, for
  paths within the indexed depth.
- A daemon scans every connected host on a schedule and records what it finds.
- New directories show up in the database on the next scan.

## Non-goals

- Indexing individual files. Only directories are indexed.
- Detecting new files. A new file does not change the index unless it creates
  a new directory.
- Indexing below depth 4. Deeper paths keep the live query the picker uses now.
- Windows support. The existing Linux-only target stays.
- Changing how backups are run. This change only covers browsing.

## Anti-goals

- A scan must never delete index rows because a host was unreachable or a scan
  failed part-way. Rows are only marked gone after a scan of that mount finishes.
- The daemon must not hold SSH sessions open between scans.
- Database credentials must not be stored in `servers.json`.

## Scope of a scan

- Mount points come from the existing `df` query (`list_mounts`), with the same
  pseudo-filesystem exclusions.
- Paths `/proc`, `/sys`, `/dev` and `/run` are skipped. The existing
  `SKIPPED_PATHS` list covers this.
- For each mount point, one remote command walks directories down to depth 4
  from that mount point, using `find -xdev` so it stays on that filesystem and
  does not enter other mounts. Output is NUL-separated, as the picker's current
  query already is.

## Approaches considered

1. **Second binary in this repo, shared modules, MariaDB on this machine.**
   Reuses `ssh.rs`, `config.rs` and `browse.rs`. Keeps one codebase. Chosen.
2. **Put the daemon in the laits-agent project.** That project already runs
   scheduled work, but it is a separate product. Mixing a backup picker's
   index into it couples two projects. Rejected.
3. **SQLite instead of MariaDB.** Simpler to run, but the user asked for the
   machine's MariaDB. Rejected.

## Design

### Crate layout

- Add `src/lib.rs` exposing `config`, `ssh`, `browse`, and a new `index` module.
  `main.rs` (the GUI) uses the library.
- Add `src/bin/laits-backupd.rs`, the daemon. It uses the same library.

### Database

- Database `laits_backup` on the local MariaDB, with a dedicated user limited to
  that database.
- Credentials in `~/.config/laits-backup/db.conf`, mode 0600. Not in
  `servers.json`.
- Tables (created by the daemon at start with `CREATE TABLE IF NOT EXISTS`):
  - `dirs`: `server_id`, `path`, `path_hash` (SHA-256 of path, primary key with
    `server_id`), `parent_path`, `depth`, `first_seen`, `last_seen`,
    `gone_at` (NULL while present).
  - `mounts`: `server_id`, `mount`, `last_seen`, `gone_at`.
  - `scans`: `id`, `server_id`, `started_at`, `finished_at`, `status`
    (`ok`, `partial`, `failed`), `error`, `dirs_seen`.

### Daemon behavior

- Loop over connected servers from `servers.json`, one host at a time.
- Per host: run the `df` mount query, then one walk per mount point. Parse the
  output and upsert rows, setting `last_seen`.
- After a mount's walk succeeds, mark rows for that mount that were not seen in
  this walk as gone (`gone_at = now`). A failed or partial walk does not mark
  anything gone.
- Interval: every 60 minutes by default, configurable in `db.conf`. My call.
- Single instance: an exclusive `flock` on a lock file in the config directory.
  My call.
- Errors are written to `scans` and logged to stderr. One unreachable host does
  not stop the loop.

### GUI changes

- The picker's child listing reads `dirs` for the parent path, excluding rows
  with `gone_at` set.
- If a host has no index yet, or the path is deeper than 4 levels, the picker
  falls back to the current live `find`. My call.
- The picker shows the time of the last successful scan for the host.

### Testing

- Unit tests: parsing `find -print0` output, depth and parent calculation,
  upsert and gone-marking logic against a test database.
- Integration: the existing throwaway-sshd harness in `scripts/e2e.sh` plus a
  test database. Create a directory on the test host, run one scan, and check
  that it appears. Remove it, scan again, and check that it is marked gone.

## Open items

- **Installing and starting MariaDB.** The service is currently inactive. The
  build step will need to start it and create the database and user. That
  changes system state, so I'll confirm with you before starting it.
- **Deep paths** (beyond depth 4) keep the live query. If you want them
  indexed later, the depth limit is a single setting.
- **New files** are not detected by this design, per the directory-only scope.
