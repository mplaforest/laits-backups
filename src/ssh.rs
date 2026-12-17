//! SSH helpers. We shell out to the system OpenSSH client rather than linking
//! libssh2, so there are no C build dependencies and the host's own ssh
//! configuration and crypto policy apply.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::config::{Server, config_dir, keys_dir, known_hosts_path, private_key_path};

/// Generate a new ed25519 keypair for `id` with no passphrase.
/// Writes `<keys_dir>/<id>` (private, 0600) and `<keys_dir>/<id>.pub`.
pub fn generate_key(id: &str) -> Result<(), String> {
    fs::create_dir_all(keys_dir()).map_err(|e| format!("creating keys dir: {e}"))?;
    restrict_dir(&config_dir())?;
    restrict_dir(&keys_dir())?;

    let path = private_key_path(id);
    if path.exists() {
        return Err(format!("key already exists at {}", path.display()));
    }

    let status = Command::new("ssh-keygen")
        .args(["-t", "ed25519", "-N", "", "-C", "laits-backup", "-q", "-f"])
        .arg(&path)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| format!("running ssh-keygen (is OpenSSH installed?): {e}"))?;

    if !status.success() {
        return Err(format!("ssh-keygen exited with {status}"));
    }
    Ok(())
}

/// The public key text the user must place in the target's authorized_keys.
pub fn read_public_key(id: &str) -> Result<String, String> {
    let path = private_key_path(id).with_extension("pub");
    fs::read_to_string(&path)
        .map(|s| s.trim().to_string())
        .map_err(|e| format!("reading {}: {e}", path.display()))
}

/// Remove the keypair files for `id`. Missing files are not an error.
pub fn remove_key(id: &str) -> Result<(), String> {
    let private = private_key_path(id);
    let public = private.with_extension("pub");
    for p in [&private, &public] {
        if p.exists() {
            fs::remove_file(p).map_err(|e| format!("removing {}: {e}", p.display()))?;
        }
    }
    Ok(())
}

/// Attempt a non-interactive login with the server's generated key.
/// Returns Ok(()) only if authentication succeeds and the remote command exits 0.
pub fn test_connection(server: &Server) -> Result<(), String> {
    // `exit 0` works under both sh and cmd.exe, so this also suits
    // Windows targets that run OpenSSH.
    let output = base_command(server)?
        .arg("exit 0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("running ssh (is OpenSSH installed?): {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            Err(format!("ssh exited with {}", output.status))
        } else {
            Err(stderr)
        }
    }
}

/// An `ssh` invocation for `server` with the key, host key file and batch
/// options set. The caller appends the remote command.
fn base_command(server: &Server) -> Result<Command, String> {
    validate_destination(&server.host, &server.user)?;

    let key = private_key_path(&server.id);
    if !key.exists() {
        return Err(format!("private key missing: {}", key.display()));
    }
    fs::create_dir_all(config_dir()).map_err(|e| e.to_string())?;

    let mut cmd = Command::new("ssh");
    cmd.arg("-i")
        .arg(&key)
        .args(["-o", "IdentitiesOnly=yes"])
        .args(["-o", "BatchMode=yes"])
        .args(["-o", "ConnectTimeout=10"])
        .args(["-o", "StrictHostKeyChecking=accept-new"])
        .arg("-o")
        .arg(format!("UserKnownHostsFile={}", known_hosts_path().display()))
        .arg("-p")
        .arg(server.port.to_string())
        .arg(format!("{}@{}", server.user, server.host));
    Ok(cmd)
}

/// Output of a remote command and its exit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRun {
    pub stdout: String,
    pub stderr: String,
    /// `None` when the remote process was killed by a signal.
    pub exit_code: Option<i32>,
}

/// Run `command` on the server. Connection and authentication failures are
/// errors; any other exit is returned to the caller with its status.
pub fn run_remote_status(server: &Server, command: &str) -> Result<RemoteRun, String> {
    let output = base_command(server)?
        .arg(command)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("running ssh (is OpenSSH installed?): {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let exit_code = output.status.code();
    if matches!(exit_code, Some(255) | None) {
        return Err(if stderr.is_empty() {
            format!("ssh exited with {}", output.status)
        } else {
            stderr
        });
    }
    Ok(RemoteRun { stdout, stderr, exit_code })
}

/// Run `command` on the server and return its stdout. A non-zero exit is
/// tolerated when stdout has data (for example `find` hitting a directory it
/// cannot read); connection and authentication failures are errors. Callers
/// that need to know about partial output use `run_remote_status`.
pub fn run_remote(server: &Server, command: &str) -> Result<String, String> {
    let run = run_remote_status(server, command)?;
    if run.exit_code != Some(0) && run.stdout.is_empty() {
        return Err(if run.stderr.is_empty() {
            format!("remote command exited with {:?}", run.exit_code)
        } else {
            run.stderr
        });
    }
    Ok(run.stdout)
}

/// Quote a value for a POSIX shell (the remote side of ssh).
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Reject values that could be read as ssh options or contain whitespace.
pub fn validate_destination(host: &str, user: &str) -> Result<(), String> {
    for (label, v) in [("host", host), ("user", user)] {
        if v.is_empty() {
            return Err(format!("{label} is required"));
        }
        if v.starts_with('-') || v.chars().any(|c| c.is_whitespace() || c == '@') {
            return Err(format!("{label} contains invalid characters"));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn restrict_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("chmod {}: {e}", dir.display()))
}

#[cfg(not(unix))]
fn restrict_dir(_dir: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_destination_rejects_bad_input() {
        assert!(validate_destination("", "root").is_err());
        assert!(validate_destination("host", "").is_err());
        assert!(validate_destination("-oProxyCommand=x", "root").is_err());
        assert!(validate_destination("host", "us er").is_err());
        assert!(validate_destination("host", "a@b").is_err());
        assert!(validate_destination("backup.example.com", "backup").is_ok());
    }

    /// Needs a running sshd that accepts the generated key. Driven by
    /// scripts/e2e.sh, which sets HOME to a scratch dir so the real config is
    /// not touched.
    #[test]
    #[ignore]
    fn e2e_key_install_then_connect() {
        let host = std::env::var("LAITS_E2E_HOST").expect("LAITS_E2E_HOST");
        let port: u16 = std::env::var("LAITS_E2E_PORT").expect("LAITS_E2E_PORT").parse().unwrap();
        let user = std::env::var("LAITS_E2E_USER").expect("LAITS_E2E_USER");
        let authkeys = std::env::var("LAITS_E2E_AUTHKEYS").expect("LAITS_E2E_AUTHKEYS");

        let id = "e2e-test-key";
        let _ = remove_key(id);
        generate_key(id).expect("generate_key");
        let pubkey = read_public_key(id).expect("read_public_key");
        assert!(pubkey.starts_with("ssh-ed25519 "), "unexpected key: {pubkey}");

        let server = Server {
            id: id.into(),
            name: "e2e".into(),
            host,
            port,
            user,
            connected: false,
        };

        // Before the key is installed, login must fail.
        assert!(test_connection(&server).is_err(), "login should fail before key install");

        // Install the key, as the user would do by hand.
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).create(true).open(&authkeys).unwrap();
        writeln!(f, "{pubkey}").unwrap();
        drop(f);

        test_connection(&server).expect("login should succeed after key install");

        // Directory browsing runs over the same connection.
        let mounts = crate::browse::list_mounts(&server).expect("list_mounts");
        assert!(mounts.iter().any(|m| m == "/"), "no / in mounts: {mounts:?}");
        let children = crate::browse::list_children(&server, "/").expect("list_children");
        assert!(children.iter().any(|c| c == "/usr"), "no /usr: {children:?}");
        remove_key(id).unwrap();
    }
}
