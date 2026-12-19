//! SSH tunnels: reach a database server through an SSH host.
//!
//! A tunnel listens on a random local port and forwards every connection
//! made to it through the SSH session to the database host and port, as
//! seen from the SSH server. The database driver then simply connects to
//! `127.0.0.1:<local port>`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use russh::client;
use russh::keys::{self, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SshAuth {
    #[default]
    Password,
    PrivateKey,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    #[serde(with = "crate::secret::serde_secret")]
    pub password: String,
    /// Path to a private key file (OpenSSH, PEM or PuTTY format).
    pub key_path: String,
    /// Passphrase for an encrypted key; empty if the key has none.
    #[serde(with = "crate::secret::serde_secret")]
    pub key_passphrase: String,
}

impl Default for SshConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 22,
            user: String::new(),
            auth: SshAuth::Password,
            password: String::new(),
            key_path: String::new(),
            key_passphrase: String::new(),
        }
    }
}

impl SshConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if self.host.trim().is_empty() {
            return Err("SSH host is required.".into());
        }
        if self.user.trim().is_empty() {
            return Err("SSH user is required.".into());
        }
        if self.auth == SshAuth::PrivateKey && self.key_path.trim().is_empty() {
            return Err("Choose an SSH private key file.".into());
        }
        Ok(())
    }
}

/// Checks the server's host key: against `~/.ssh/known_hosts` first, then
/// against TableRustin's own file. A host seen for the first time is
/// trusted and remembered in TableRustin's file; a changed key is refused.
pub struct HostCheck {
    host: String,
    port: u16,
    own_known_hosts: PathBuf,
    problem: Arc<Mutex<Option<String>>>,
}

impl HostCheck {
    fn check(&self, key: &keys::PublicKey) -> Result<bool, String> {
        let changed = |line: usize, file: &Path| {
            format!(
                "The SSH host key of {}:{} has changed (line {line} of {}). This may mean someone \
                 is intercepting the connection. If the server was reinstalled, remove that line.",
                self.host,
                self.port,
                file.display()
            )
        };
        if let Some(home) = directories::BaseDirs::new() {
            let system = home.home_dir().join(".ssh").join("known_hosts");
            if system.exists() {
                match keys::check_known_hosts_path(&self.host, self.port, key, &system) {
                    Ok(true) => return Ok(true),
                    Ok(false) => {}
                    Err(keys::Error::KeyChanged { line }) => return Err(changed(line, &system)),
                    Err(_) => {} // An unreadable file is not a reason to refuse.
                }
            }
        }
        match keys::check_known_hosts_path(&self.host, self.port, key, &self.own_known_hosts) {
            Ok(true) => Ok(true),
            Err(keys::Error::KeyChanged { line }) => Err(changed(line, &self.own_known_hosts)),
            Ok(false) | Err(_) => {
                keys::known_hosts::learn_known_hosts_path(
                    &self.host,
                    self.port,
                    key,
                    &self.own_known_hosts,
                )
                .map_err(|e| format!("Could not record the SSH host key: {e}"))?;
                Ok(true)
            }
        }
    }
}

impl client::Handler for HostCheck {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = match server_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(cert) => cert.public_key().clone().into(),
        };
        match self.check(&key) {
            Ok(ok) => Ok(ok),
            Err(msg) => {
                *self.problem.lock().unwrap() = Some(msg);
                Ok(false)
            }
        }
    }
}

/// An open tunnel. Dropping it stops forwarding and closes the session.
pub struct Tunnel {
    pub local_port: u16,
    accept_task: JoinHandle<()>,
    session: Arc<client::Handle<HostCheck>>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.accept_task.abort();
        let session = self.session.clone();
        // Best effort: tell the server we are leaving.
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = session
                    .disconnect(russh::Disconnect::ByApplication, "", "en")
                    .await;
            });
        }
    }
}

impl Tunnel {
    pub fn is_closed(&self) -> bool {
        self.session.is_closed()
    }
}

/// An authenticated SSH session, its host key checked.
pub type Session = client::Handle<HostCheck>;

/// Connects and authenticates to the SSH host, checking its key against
/// `~/.ssh/known_hosts` and `own_known_hosts`.
pub async fn connect(ssh: &SshConfig, own_known_hosts: &Path) -> Result<Session> {
    if ssh.host.trim().is_empty() {
        bail!("SSH host is required.");
    }
    if ssh.user.trim().is_empty() {
        bail!("SSH user is required.");
    }
    let config = Arc::new(client::Config {
        nodelay: true,
        inactivity_timeout: None,
        keepalive_interval: Some(std::time::Duration::from_secs(30)),
        ..Default::default()
    });
    let problem = Arc::new(Mutex::new(None));
    let handler = HostCheck {
        host: ssh.host.trim().to_string(),
        port: ssh.port,
        own_known_hosts: own_known_hosts.to_path_buf(),
        problem: problem.clone(),
    };
    let addr = (ssh.host.trim().to_string(), ssh.port);
    let connect = client::connect(config, addr, handler);
    let mut session = match tokio::time::timeout(std::time::Duration::from_secs(15), connect).await
    {
        Err(_) => bail!("Timed out connecting to SSH host {}:{}", ssh.host, ssh.port),
        Ok(Err(e)) => {
            if let Some(msg) = problem.lock().unwrap().take() {
                bail!(msg);
            }
            return Err(e)
                .with_context(|| format!("SSH connection to {}:{} failed", ssh.host, ssh.port));
        }
        Ok(Ok(s)) => s,
    };

    let user = ssh.user.trim().to_string();
    let auth = match ssh.auth {
        SshAuth::Password => session.authenticate_password(user, &ssh.password).await?,
        SshAuth::PrivateKey => {
            let path = expand_home(ssh.key_path.trim());
            let passphrase =
                (!ssh.key_passphrase.is_empty()).then_some(ssh.key_passphrase.as_str());
            let key = keys::load_secret_key(&path, passphrase)
                .with_context(|| format!("Could not load SSH key {}", path.display()))?;
            let hash = session.best_supported_rsa_hash().await?.flatten();
            session
                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await?
        }
    };
    if !auth.success() {
        bail!("SSH authentication failed for {}@{}", ssh.user, ssh.host);
    }

    Ok(session)
}

/// Connects and authenticates to the SSH host, then forwards a local port
/// to `target_host:target_port` as reached from that host.
pub async fn open(
    ssh: &SshConfig,
    target_host: &str,
    target_port: u16,
    own_known_hosts: &Path,
) -> Result<Tunnel> {
    ssh.validate().map_err(|e| anyhow!(e))?;
    let session = connect(ssh, own_known_hosts).await?;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let local_port = listener.local_addr()?.port();
    let session = Arc::new(session);
    let target_host = target_host.to_string();
    let forwarder = session.clone();
    let accept_task = tokio::spawn(async move {
        while let Ok((mut socket, peer)) = listener.accept().await {
            let session = forwarder.clone();
            let target_host = target_host.clone();
            tokio::spawn(async move {
                let channel = session
                    .channel_open_direct_tcpip(
                        target_host,
                        u32::from(target_port),
                        peer.ip().to_string(),
                        u32::from(peer.port()),
                    )
                    .await;
                if let Ok(channel) = channel {
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
                }
            });
        }
    });
    Ok(Tunnel {
        local_port,
        accept_task,
        session,
    })
}

/// Expands a leading `~/` to the home directory.
pub fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), directories::BaseDirs::new()) {
        (Some(rest), Some(dirs)) => dirs.home_dir().join(rest),
        _ => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation() {
        let mut s = SshConfig::default();
        assert!(s.validate().is_ok());
        s.enabled = true;
        assert!(s.validate().is_err());
        s.host = "bastion".into();
        s.user = "me".into();
        assert!(s.validate().is_ok());
        s.auth = SshAuth::PrivateKey;
        assert!(s.validate().is_err());
    }

    /// Runs only when `TABLERUSTIN_TEST_SSH` is set, as
    /// `host:port:user:password` (password auth) or `host:port:user:@/path/to/key`.
    /// The test forwards to the SSH server's own port and reads its banner.
    #[tokio::test]
    async fn tunnel_reaches_target() {
        use tokio::io::AsyncReadExt;
        let Ok(spec) = std::env::var("TABLERUSTIN_TEST_SSH") else {
            return;
        };
        let p: Vec<&str> = spec.splitn(4, ':').collect();
        let mut cfg = SshConfig {
            enabled: true,
            host: p[0].into(),
            port: p[1].parse().unwrap(),
            user: p[2].into(),
            ..Default::default()
        };
        match p[3].strip_prefix('@') {
            Some(key) => {
                cfg.auth = SshAuth::PrivateKey;
                cfg.key_path = key.into();
            }
            None => cfg.password = p[3].into(),
        }
        let dir = tempfile::tempdir().unwrap();
        let known = dir.path().join("known_hosts");
        let tunnel = open(&cfg, "127.0.0.1", cfg.port, &known).await.unwrap();
        let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", tunnel.local_port))
            .await
            .unwrap();
        let mut buf = [0u8; 7];
        sock.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"SSH-2.0");
        assert!(std::fs::read_to_string(&known)
            .unwrap()
            .contains("127.0.0.1"));

        // A wrong password is refused.
        if cfg.auth == SshAuth::Password {
            cfg.password.push('x');
            assert!(open(&cfg, "127.0.0.1", cfg.port, &known).await.is_err());
        }
    }
}
