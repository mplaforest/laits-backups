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

## Testing

- `cargo test` runs unit tests.
- `scripts/e2e.sh` starts a throwaway sshd on 127.0.0.1:2222 and checks key
  install and login. It uses a scratch HOME and does not touch the real config.

## Status

Linux targets only. Windows backup method is not decided yet.
