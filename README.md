# laits-backup

Rust GUI for managing backup targets over SSH (egui/eframe).

## Usage

1. Servers > Add Server... (name, host, user, port). This generates an ed25519 key.
2. Copy the shown public key into the target's `~/.ssh/authorized_keys` for that user.
3. Servers > Pending Setup > <name> > Test connection.
4. On success the server appears under Servers and can be selected.

Servers > Delete Server removes the entry and its private key. Remove the
public key from the remote `authorized_keys` by hand.

Data lives in `~/.config/laits-backup/` (`servers.json`, `keys/`, `known_hosts`).

## Directory index

Browsing reads each host's directories from a MariaDB database that
`laits-backupd` keeps up to date, instead of querying the host on every
expand. Paths deeper than 4 levels below a mount point, and hosts that have
not been scanned yet, still use a live query.

Setup (one time, on the machine that runs the daemon):

1. Create the database and a user limited to it:

   ```sql
   CREATE DATABASE laits_backup;
   CREATE USER 'laits_backup'@'localhost' IDENTIFIED BY 'choose-a-password';
   GRANT ALL ON laits_backup.* TO 'laits_backup'@'localhost';
   ```

2. Write `~/.config/laits-backup/db.conf` and make it private
   (`chmod 600`):

   ```
   url=mysql://laits_backup:choose-a-password@localhost:3306/laits_backup
   interval_minutes=60
   ```

   `interval_minutes` is optional and defaults to 60. Unknown keys are an
   error.

3. Run the daemon: `cargo run --bin laits-backupd`. It scans every connected
   server once at start and then every `interval_minutes`, one host at a
   time. It creates its tables on first run. Only one instance can run; a
   second one exits with "another laits-backupd is running".

The index records directories only, not files. A directory missing from a
scan is marked gone only if that scan finished cleanly; an unreadable
subdirectory keeps the rows beneath it.

## Testing

- `cargo test` runs unit tests.
- `scripts/e2e.sh` starts a throwaway sshd on 127.0.0.1:2222 and checks key
  install and login. It uses a scratch HOME and does not touch the real config.
  With `LAITS_TEST_DB_URL` set to a database URL it also runs the directory
  index tests, which need an empty-or-scratch database.

## Status

Linux targets only. Windows backup method is not decided yet.
