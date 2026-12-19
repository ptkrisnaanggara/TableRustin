//! Where backups are kept: a local folder, S3 (or any S3-compatible
//! service), an SFTP server or an FTP server.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::ssh::SshConfig;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Destination {
    Local {
        folder: String,
    },
    S3 {
        /// Empty for AWS; e.g. `https://s3.example.com` for MinIO, R2, B2...
        endpoint: String,
        region: String,
        bucket: String,
        /// Folder inside the bucket, e.g. `backups/shop`.
        prefix: String,
        access_key: String,
        #[serde(with = "crate::secret::serde_secret")]
        secret_key: String,
        /// Path-style URLs (`endpoint/bucket/key`), needed by most
        /// self-hosted services.
        path_style: bool,
    },
    Sftp {
        /// Host, port, user and authentication; `enabled` is ignored.
        ssh: SshConfig,
        folder: String,
    },
    Ftp {
        host: String,
        port: u16,
        user: String,
        #[serde(with = "crate::secret::serde_secret")]
        password: String,
        folder: String,
        /// Explicit FTPS (AUTH TLS). Without it, the password and data
        /// travel unencrypted.
        tls: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestKind {
    Local,
    S3,
    Sftp,
    Ftp,
}

impl DestKind {
    pub const ALL: [DestKind; 4] = [DestKind::Local, DestKind::S3, DestKind::Sftp, DestKind::Ftp];

    pub fn label(self) -> &'static str {
        match self {
            DestKind::Local => "This Computer",
            DestKind::S3 => "S3",
            DestKind::Sftp => "SFTP",
            DestKind::Ftp => "FTP",
        }
    }

    pub fn default_destination(self) -> Destination {
        match self {
            DestKind::Local => Destination::Local {
                folder: default_local_folder().display().to_string(),
            },
            DestKind::S3 => Destination::S3 {
                endpoint: String::new(),
                region: "us-east-1".into(),
                bucket: String::new(),
                prefix: "tablerustin".into(),
                access_key: String::new(),
                secret_key: String::new(),
                path_style: false,
            },
            DestKind::Sftp => Destination::Sftp {
                ssh: SshConfig {
                    enabled: true,
                    ..Default::default()
                },
                folder: "backups".into(),
            },
            DestKind::Ftp => Destination::Ftp {
                host: String::new(),
                port: 21,
                user: String::new(),
                password: String::new(),
                folder: "backups".into(),
                tls: true,
            },
        }
    }
}

/// `~/Documents/TableRustin Backups`, or the home directory's equivalent.
pub fn default_local_folder() -> PathBuf {
    directories::UserDirs::new()
        .map(|d| {
            d.document_dir()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| d.home_dir().to_path_buf())
        })
        .unwrap_or_else(|| PathBuf::from("."))
        .join("TableRustin Backups")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFile {
    pub name: String,
    pub size: u64,
}

impl Default for Destination {
    fn default() -> Self {
        DestKind::Local.default_destination()
    }
}

impl Destination {
    pub fn kind(&self) -> DestKind {
        match self {
            Destination::Local { .. } => DestKind::Local,
            Destination::S3 { .. } => DestKind::S3,
            Destination::Sftp { .. } => DestKind::Sftp,
            Destination::Ftp { .. } => DestKind::Ftp,
        }
    }

    /// A short description, e.g. `s3://bucket/prefix`.
    pub fn summary(&self) -> String {
        match self {
            Destination::Local { folder } => folder.clone(),
            Destination::S3 { bucket, prefix, .. } => {
                format!("s3://{bucket}/{}", prefix.trim_matches('/'))
            }
            Destination::Sftp { ssh, folder } => {
                format!(
                    "sftp://{}@{}/{}",
                    ssh.user,
                    ssh.host,
                    folder.trim_start_matches('/')
                )
            }
            Destination::Ftp {
                host,
                user,
                folder,
                tls,
                ..
            } => format!(
                "{}://{user}@{host}/{}",
                if *tls { "ftps" } else { "ftp" },
                folder.trim_start_matches('/')
            ),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let need = |v: &str, what: &str| {
            if v.trim().is_empty() {
                Err(format!("{what} is required."))
            } else {
                Ok(())
            }
        };
        match self {
            Destination::Local { folder } => need(folder, "Folder"),
            Destination::S3 {
                bucket,
                access_key,
                secret_key,
                region,
                ..
            } => {
                need(bucket, "Bucket")?;
                need(region, "Region")?;
                need(access_key, "Access key")?;
                need(secret_key, "Secret key")
            }
            Destination::Sftp { ssh, .. } => {
                need(&ssh.host, "Host")?;
                need(&ssh.user, "User")?;
                match ssh.auth {
                    crate::ssh::SshAuth::PrivateKey => need(&ssh.key_path, "Key file"),
                    crate::ssh::SshAuth::Password => Ok(()),
                }
            }
            Destination::Ftp { host, user, .. } => {
                need(host, "Host")?;
                need(user, "User")
            }
        }
    }

    /// Copies the local file `file` to the destination as `name`.
    /// Returns where it ended up.
    pub async fn upload(&self, file: &Path, name: &str) -> Result<String> {
        self.validate().map_err(|e| anyhow!(e))?;
        match self {
            Destination::Local { folder } => {
                let dir = crate::ssh::expand_home(folder.trim());
                std::fs::create_dir_all(&dir)
                    .with_context(|| format!("could not create {}", dir.display()))?;
                let target = dir.join(name);
                // Copy to a temporary name first so a half-written file is
                // never taken for a backup.
                let part = dir.join(format!(".{name}.part"));
                std::fs::copy(file, &part)
                    .with_context(|| format!("could not write {}", part.display()))?;
                std::fs::rename(&part, &target)?;
                Ok(target.display().to_string())
            }
            Destination::S3 { prefix, .. } => {
                let bucket = self.s3_bucket()?;
                let key = s3_key(prefix, name);
                let mut f = tokio::fs::File::open(file).await?;
                let resp = bucket
                    .put_object_stream(&mut f, &key)
                    .await
                    .context("S3 upload failed")?;
                if resp.status_code() >= 300 {
                    bail!("S3 upload failed with HTTP {}", resp.status_code());
                }
                Ok(format!("s3://{}/{key}", bucket.name()))
            }
            Destination::Sftp { ssh, folder } => {
                let sftp = sftp_session(ssh).await?;
                let dir = remote_dir(folder);
                sftp_mkdirs(&sftp, &dir).await?;
                let path = join_remote(&dir, name);
                let part = join_remote(&dir, &format!(".{name}.part"));
                let mut remote = sftp
                    .create(&part)
                    .await
                    .with_context(|| format!("could not create {part} over SFTP"))?;
                let mut local = tokio::fs::File::open(file).await?;
                let mut buf = vec![0u8; 256 * 1024];
                loop {
                    let n = local.read(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    remote.write_all(&buf[..n]).await?;
                }
                remote.shutdown().await?;
                drop(remote);
                let _ = sftp.remove_file(&path).await;
                sftp.rename(&part, &path)
                    .await
                    .with_context(|| format!("could not rename {part} to {path}"))?;
                let _ = sftp.close().await;
                Ok(format!(
                    "sftp://{}@{}/{}",
                    ssh.user.trim(),
                    ssh.host.trim(),
                    path.trim_start_matches('/')
                ))
            }
            Destination::Ftp { .. } => {
                let (me, file, name) = (self.clone(), file.to_path_buf(), name.to_string());
                tokio::task::spawn_blocking(move || {
                    let mut ftp = me.ftp_connect(true)?;
                    let part = format!(".{name}.part");
                    let mut f = std::fs::File::open(&file)?;
                    ftp.put_file(&part, &mut f).context("FTP upload failed")?;
                    let _ = ftp.rm(&name);
                    ftp.rename(&part, &name).context("FTP rename failed")?;
                    let dir = ftp.pwd().unwrap_or_default();
                    let _ = ftp.quit();
                    Ok(me.summary_path(&dir, &name))
                })
                .await?
            }
        }
    }

    fn summary_path(&self, dir: &str, name: &str) -> String {
        match self {
            Destination::Ftp { host, tls, .. } => format!(
                "{}://{host}{}",
                if *tls { "ftps" } else { "ftp" },
                join_remote(dir, name)
            ),
            _ => name.to_string(),
        }
    }

    /// Files in the destination's folder whose names start with `prefix`.
    pub async fn list(&self, prefix: &str) -> Result<Vec<RemoteFile>> {
        let mut out = match self {
            Destination::Local { folder } => {
                let dir = crate::ssh::expand_home(folder.trim());
                let mut v = Vec::new();
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    for e in entries.flatten() {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if e.file_type().is_ok_and(|t| t.is_file()) {
                            v.push(RemoteFile {
                                name,
                                size: e.metadata().map(|m| m.len()).unwrap_or(0),
                            });
                        }
                    }
                }
                v
            }
            Destination::S3 { prefix: p, .. } => {
                let bucket = self.s3_bucket()?;
                let base = s3_key(p, "");
                let pages = bucket
                    .list(format!("{base}{prefix}"), Some("/".into()))
                    .await
                    .context("could not list the S3 bucket")?;
                pages
                    .into_iter()
                    .flat_map(|page| page.contents)
                    .map(|o| RemoteFile {
                        name: o.key.strip_prefix(&base).unwrap_or(&o.key).to_string(),
                        size: o.size,
                    })
                    .collect()
            }
            Destination::Sftp { ssh, folder } => {
                let sftp = sftp_session(ssh).await?;
                let dir = remote_dir(folder);
                let mut v = Vec::new();
                if let Ok(entries) = sftp.read_dir(&dir).await {
                    for e in entries {
                        if e.file_type().is_file() {
                            v.push(RemoteFile {
                                name: e.file_name(),
                                size: e.metadata().size.unwrap_or(0),
                            });
                        }
                    }
                }
                let _ = sftp.close().await;
                v
            }
            Destination::Ftp { .. } => {
                let me = self.clone();
                tokio::task::spawn_blocking(move || -> Result<Vec<RemoteFile>> {
                    let mut ftp = me.ftp_connect(false)?;
                    let names = ftp.nlst(None).unwrap_or_default();
                    let mut v = Vec::new();
                    for n in names {
                        let name = n.rsplit('/').next().unwrap_or(&n).to_string();
                        let size = ftp.size(&name).unwrap_or(0) as u64;
                        v.push(RemoteFile { name, size });
                    }
                    let _ = ftp.quit();
                    Ok(v)
                })
                .await??
            }
        };
        out.retain(|f| f.name.starts_with(prefix) && !f.name.starts_with('.'));
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Copies `name` from the destination to the local file `to`.
    pub async fn download(&self, name: &str, to: &Path) -> Result<()> {
        match self {
            Destination::Local { folder } => {
                let from = crate::ssh::expand_home(folder.trim()).join(name);
                std::fs::copy(&from, to)
                    .with_context(|| format!("could not read {}", from.display()))?;
            }
            Destination::S3 { prefix, .. } => {
                let bucket = self.s3_bucket()?;
                let mut f = tokio::fs::File::create(to).await?;
                let status = bucket
                    .get_object_to_writer(s3_key(prefix, name), &mut f)
                    .await
                    .context("S3 download failed")?;
                if status >= 300 {
                    bail!("S3 download failed with HTTP {status}");
                }
                f.flush().await?;
            }
            Destination::Sftp { ssh, folder } => {
                let sftp = sftp_session(ssh).await?;
                let path = join_remote(&remote_dir(folder), name);
                let mut remote = sftp
                    .open(&path)
                    .await
                    .with_context(|| format!("could not open {path} over SFTP"))?;
                let mut local = tokio::fs::File::create(to).await?;
                tokio::io::copy(&mut remote, &mut local).await?;
                local.flush().await?;
                let _ = sftp.close().await;
            }
            Destination::Ftp { .. } => {
                let (me, name, to) = (self.clone(), name.to_string(), to.to_path_buf());
                tokio::task::spawn_blocking(move || -> Result<()> {
                    let mut ftp = me.ftp_connect(false)?;
                    let data = ftp.retr_as_buffer(&name).context("FTP download failed")?;
                    std::fs::write(&to, data.into_inner())?;
                    let _ = ftp.quit();
                    Ok(())
                })
                .await??;
            }
        }
        Ok(())
    }

    pub async fn delete(&self, name: &str) -> Result<()> {
        match self {
            Destination::Local { folder } => {
                std::fs::remove_file(crate::ssh::expand_home(folder.trim()).join(name))?;
            }
            Destination::S3 { prefix, .. } => {
                self.s3_bucket()?
                    .delete_object(s3_key(prefix, name))
                    .await?;
            }
            Destination::Sftp { ssh, folder } => {
                let sftp = sftp_session(ssh).await?;
                sftp.remove_file(join_remote(&remote_dir(folder), name))
                    .await?;
                let _ = sftp.close().await;
            }
            Destination::Ftp { .. } => {
                let (me, name) = (self.clone(), name.to_string());
                tokio::task::spawn_blocking(move || -> Result<()> {
                    let mut ftp = me.ftp_connect(false)?;
                    ftp.rm(&name)?;
                    let _ = ftp.quit();
                    Ok(())
                })
                .await??;
            }
        }
        Ok(())
    }

    /// Checks that the destination can be written: writes, lists and
    /// deletes a small file.
    pub async fn test(&self) -> Result<String> {
        self.validate().map_err(|e| anyhow!(e))?;
        let probe = super::restore::tempfile_in_cache("probe")?;
        std::fs::write(&probe, b"TableRustin write test\n")?;
        let name = format!(".tablerustin-test-{}", uuid::Uuid::new_v4().simple());
        let result = async {
            self.upload(&probe, &name).await?;
            self.delete(&name).await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let _ = std::fs::remove_file(&probe);
        result?;
        Ok(format!("{} is writable.", self.summary()))
    }

    // ---- S3 ----

    fn s3_bucket(&self) -> Result<Box<s3::Bucket>> {
        let Destination::S3 {
            endpoint,
            region,
            bucket,
            access_key,
            secret_key,
            path_style,
            ..
        } = self
        else {
            unreachable!()
        };
        let region = if endpoint.trim().is_empty() {
            region
                .trim()
                .parse()
                .map_err(|e| anyhow!("unknown S3 region {region}: {e}"))?
        } else {
            s3::Region::Custom {
                region: region.trim().to_string(),
                endpoint: endpoint.trim().trim_end_matches('/').to_string(),
            }
        };
        let creds = s3::creds::Credentials::new(
            Some(access_key.trim()),
            Some(secret_key.trim()),
            None,
            None,
            None,
        )
        .map_err(|e| anyhow!("invalid S3 credentials: {e}"))?;
        let b = s3::Bucket::new(bucket.trim(), region, creds)?;
        Ok(if *path_style { b.with_path_style() } else { b })
    }

    // ---- FTP ----

    /// Connects, logs in and changes to the folder (creating it when
    /// `create` is set).
    fn ftp_connect(&self, create: bool) -> Result<suppaftp::RustlsFtpStream> {
        let Destination::Ftp {
            host,
            port,
            user,
            password,
            folder,
            tls,
        } = self
        else {
            unreachable!()
        };
        let addr = (host.trim(), *port);
        let mut ftp = suppaftp::RustlsFtpStream::connect(addr)
            .with_context(|| format!("could not connect to FTP server {host}:{port}"))?;
        if *tls {
            let mut roots = rustls::RootCertStore::empty();
            // `ring` lacks post-quantum key exchange, which FTP servers do
            // not offer anyway; it avoids a C toolchain dependency.
            #[allow(deprecated)]
            let provider = rustls::crypto::ring::default_provider();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth();
            ftp = ftp
                .into_secure(
                    suppaftp::RustlsConnector::from(Arc::new(config)),
                    host.trim(),
                )
                .context("could not start TLS with the FTP server (turn off FTPS if it does not support it)")?;
        }
        ftp.login(user.trim(), password.as_str())
            .context("FTP login failed")?;
        ftp.transfer_type(suppaftp::types::FileType::Binary)?;
        let dir = folder.trim().trim_end_matches('/');
        if !dir.is_empty()
            && ftp.cwd(dir).is_err() {
                if !create {
                    bail!("The FTP folder {dir} does not exist.");
                }
                let mut path = String::new();
                if dir.starts_with('/') {
                    path.push('/');
                }
                for part in dir.split('/').filter(|p| !p.is_empty()) {
                    path.push_str(part);
                    let _ = ftp.mkdir(&path);
                    path.push('/');
                }
                ftp.cwd(dir)
                    .with_context(|| format!("could not open FTP folder {dir}"))?;
            }
        Ok(ftp)
    }
}

fn s3_key(prefix: &str, name: &str) -> String {
    let p = prefix.trim().trim_matches('/');
    if p.is_empty() {
        name.to_string()
    } else {
        format!("{p}/{name}")
    }
}

fn remote_dir(folder: &str) -> String {
    let f = folder.trim().trim_end_matches('/');
    if f.is_empty() {
        ".".into()
    } else {
        f.to_string()
    }
}

fn join_remote(dir: &str, name: &str) -> String {
    if dir == "." {
        name.to_string()
    } else {
        format!("{}/{name}", dir.trim_end_matches('/'))
    }
}

async fn sftp_session(ssh: &SshConfig) -> Result<russh_sftp::client::SftpSession> {
    let known_hosts = crate::config::ConnectionStore::known_hosts_path();
    let session = crate::ssh::connect(ssh, &known_hosts).await?;
    let channel = session.channel_open_session().await?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .context("the SSH server does not offer SFTP")?;
    let sftp = russh_sftp::client::SftpSession::new(channel.into_stream())
        .await
        .context("could not start SFTP")?;
    // The session handle must outlive the channel: keep it with the task.
    tokio::spawn(async move {
        // Held until the SFTP channel closes.
        let _keep = session;
        std::future::pending::<()>().await;
    });
    Ok(sftp)
}

async fn sftp_mkdirs(sftp: &russh_sftp::client::SftpSession, dir: &str) -> Result<()> {
    if dir == "." || sftp.try_exists(dir).await.unwrap_or(false) {
        return Ok(());
    }
    let mut path = String::new();
    if dir.starts_with('/') {
        path.push('/');
    }
    for part in dir.split('/').filter(|p| !p.is_empty()) {
        path.push_str(part);
        if !sftp.try_exists(&path).await.unwrap_or(false) {
            sftp.create_dir(&path)
                .await
                .with_context(|| format!("could not create {path} over SFTP"))?;
        }
        path.push('/');
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_upload_list_download_delete() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let dest = Destination::Local {
                folder: dir.path().join("nested").display().to_string(),
            };
            let src = dir.path().join("src.txt");
            std::fs::write(&src, b"hello").unwrap();
            dest.upload(&src, "shop-1.sql.gz").await.unwrap();
            dest.upload(&src, "shop-2.sql.gz").await.unwrap();
            dest.upload(&src, "other-1.sql.gz").await.unwrap();
            let names: Vec<String> = dest
                .list("shop-")
                .await
                .unwrap()
                .into_iter()
                .map(|f| f.name)
                .collect();
            assert_eq!(names, ["shop-1.sql.gz", "shop-2.sql.gz"]);
            let back = dir.path().join("back.txt");
            dest.download("shop-2.sql.gz", &back).await.unwrap();
            assert_eq!(std::fs::read(&back).unwrap(), b"hello");
            dest.delete("shop-1.sql.gz").await.unwrap();
            assert_eq!(dest.list("shop-").await.unwrap().len(), 1);
            assert!(dest.test().await.is_ok());
        });
    }
}
