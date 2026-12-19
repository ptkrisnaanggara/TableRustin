//! Installs TableRustin's backup service so scheduled backups run while
//! the app is closed: a systemd user unit on Linux (an autostart entry
//! where systemd is missing), a LaunchAgent on macOS and a Run key on
//! Windows. The service is the app's own binary with `--backup-service`.

use std::path::PathBuf;
use std::process::Command;

use anyhow::{bail, Context, Result};

/// The argument that starts the service instead of the window.
pub const SERVICE_ARG: &str = "--backup-service";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceStatus {
    /// Starts with the computer / at login.
    pub installed: bool,
    /// A service process is running scheduled backups right now.
    pub running: bool,
    /// Where it is installed, e.g. the unit file.
    pub detail: String,
}

fn exe() -> Result<PathBuf> {
    std::env::current_exe().context("could not find the TableRustin program")
}

/// `TABLERUSTIN_CONFIG_DIR`, passed on so the service reads the same files.
fn config_override() -> Option<String> {
    std::env::var("TABLERUSTIN_CONFIG_DIR").ok()
}

#[cfg_attr(windows, allow(dead_code))]
fn home() -> PathBuf {
    directories::BaseDirs::new()
        .map(|d| d.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// No console window flashing up on Windows.
fn quiet(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

fn run(cmd: &mut Command) -> Result<String> {
    let out = quiet(cmd)
        .output()
        .with_context(|| format!("could not run {:?}", cmd.get_program()))?;
    if !out.status.success() {
        bail!(
            "{:?} failed: {}",
            cmd.get_program(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Starts the service right away, detached from the app.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn spawn_now() -> Result<()> {
    let mut cmd = Command::new(exe()?);
    cmd.arg(SERVICE_ARG)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so closing the app's terminal leaves it.
        cmd.process_group(0);
    }
    cmd.spawn().context("could not start the backup service")?;
    Ok(())
}

pub fn status() -> ServiceStatus {
    let running = super::jobs::service_running();
    let (installed, detail) = platform::installed();
    ServiceStatus {
        installed,
        running,
        detail,
    }
}

pub fn install() -> Result<String> {
    platform::install()
}

pub fn uninstall() -> Result<String> {
    platform::uninstall()
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use super::*;

    const UNIT: &str = "tablerustin-backup.service";

    fn unit_path() -> PathBuf {
        directories::BaseDirs::new()
            .map(|d| d.config_dir().to_path_buf())
            .unwrap_or_else(|| home().join(".config"))
            .join("systemd/user")
            .join(UNIT)
    }

    fn autostart_path() -> PathBuf {
        directories::BaseDirs::new()
            .map(|d| d.config_dir().to_path_buf())
            .unwrap_or_else(|| home().join(".config"))
            .join("autostart/tablerustin-backup.desktop")
    }

    fn systemd_available() -> bool {
        Command::new("systemctl")
            .args(["--user", "show-environment"])
            .output()
            .is_ok_and(|o| o.status.success())
    }

    fn quote(s: &str) -> String {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }

    pub fn installed() -> (bool, String) {
        if unit_path().exists() {
            let enabled = Command::new("systemctl")
                .args(["--user", "is-enabled", UNIT])
                .output()
                .is_ok_and(|o| o.status.success());
            return (enabled, format!("systemd user service {UNIT}"));
        }
        if autostart_path().exists() {
            return (
                true,
                format!("autostart entry {}", autostart_path().display()),
            );
        }
        (false, String::new())
    }

    pub fn install() -> Result<String> {
        let exe = exe()?;
        let exe = exe.display().to_string();
        if systemd_available() {
            let env = config_override()
                .map(|d| {
                    format!(
                        "Environment={}\n",
                        quote(&format!("TABLERUSTIN_CONFIG_DIR={d}"))
                    )
                })
                .unwrap_or_default();
            let unit = format!(
                "[Unit]\n\
                 Description=TableRustin scheduled backups\n\
                 Wants=network-online.target\n\
                 After=network-online.target\n\n\
                 [Service]\n\
                 Type=simple\n\
                 ExecStart={} {SERVICE_ARG}\n\
                 {env}\
                 Restart=on-failure\n\
                 RestartSec=30\n\n\
                 [Install]\n\
                 WantedBy=default.target\n",
                quote(&exe)
            );
            let path = unit_path();
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, unit)?;
            run(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
            run(Command::new("systemctl").args(["--user", "enable", "--now", UNIT]))?;
            return Ok(format!("Installed as the systemd user service {UNIT}."));
        }
        // No systemd: start at login through the desktop's autostart.
        let env = config_override()
            .map(|d| format!("env TABLERUSTIN_CONFIG_DIR={} ", quote(&d)))
            .unwrap_or_default();
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=TableRustin Backups\n\
             Comment=Runs scheduled TableRustin backups\n\
             Exec={env}{} {SERVICE_ARG}\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
            quote(&exe)
        );
        let path = autostart_path();
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, entry)?;
        // A second copy exits by itself if one is already running.
        spawn_now()?;
        Ok(format!("Added {} and started the service.", path.display()))
    }

    pub fn uninstall() -> Result<String> {
        let mut done = Vec::new();
        if unit_path().exists() {
            let _ = run(Command::new("systemctl").args(["--user", "disable", "--now", UNIT]));
            std::fs::remove_file(unit_path())?;
            let _ = run(Command::new("systemctl").args(["--user", "daemon-reload"]));
            done.push("removed the systemd service".to_string());
        }
        if autostart_path().exists() {
            std::fs::remove_file(autostart_path())?;
            done.push("removed the autostart entry".to_string());
            stop_running_service();
        }
        if done.is_empty() {
            Ok("The service was not installed.".into())
        } else {
            Ok(format!("Uninstalled: {}.", done.join(", ")))
        }
    }

    /// Stops a service started outside systemd.
    fn stop_running_service() {
        let _ = Command::new("pkill")
            .args(["-f", &format!("tablerustin {SERVICE_ARG}")])
            .status();
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    const LABEL: &str = "dev.tablerustin.backup";

    fn plist_path() -> PathBuf {
        home()
            .join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist"))
    }

    fn xml(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    pub fn installed() -> (bool, String) {
        let p = plist_path();
        (p.exists(), format!("LaunchAgent {}", p.display()))
    }

    pub fn install() -> Result<String> {
        let exe = exe()?.display().to_string();
        let env = config_override()
            .map(|d| {
                format!(
                    "  <key>EnvironmentVariables</key>\n  <dict>\n    <key>TABLERUSTIN_CONFIG_DIR</key>\n    <string>{}</string>\n  </dict>\n",
                    xml(&d)
                )
            })
            .unwrap_or_default();
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n\
             \x20 <key>Label</key>\n  <string>{LABEL}</string>\n\
             \x20 <key>ProgramArguments</key>\n  <array>\n    <string>{}</string>\n    <string>{SERVICE_ARG}</string>\n  </array>\n\
             {env}\
             \x20 <key>RunAtLoad</key>\n  <true/>\n\
             \x20 <key>KeepAlive</key>\n  <true/>\n\
             \x20 <key>ProcessType</key>\n  <string>Background</string>\n\
             </dict>\n</plist>\n",
            xml(&exe)
        );
        let path = plist_path();
        std::fs::create_dir_all(path.parent().unwrap())?;
        let _ = run(Command::new("launchctl").arg("unload").arg(&path));
        std::fs::write(&path, plist)?;
        run(Command::new("launchctl").args(["load", "-w"]).arg(&path))?;
        Ok(format!("Installed the LaunchAgent {LABEL}."))
    }

    pub fn uninstall() -> Result<String> {
        let path = plist_path();
        if !path.exists() {
            return Ok("The service was not installed.".into());
        }
        let _ = run(Command::new("launchctl").args(["unload", "-w"]).arg(&path));
        std::fs::remove_file(&path)?;
        Ok("Removed the LaunchAgent.".into())
    }
}

#[cfg(windows)]
mod platform {
    use super::*;

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "TableRustinBackups";

    pub fn installed() -> (bool, String) {
        let ok = quiet(Command::new("reg").args(["query", KEY, "/v", VALUE]))
            .output()
            .is_ok_and(|o| o.status.success());
        (ok, "starts when you sign in to Windows".into())
    }

    pub fn install() -> Result<String> {
        if config_override().is_some() {
            bail!("The service cannot be installed while TABLERUSTIN_CONFIG_DIR is set.");
        }
        let cmd = format!("\"{}\" {SERVICE_ARG}", exe()?.display());
        run(Command::new("reg").args(["add", KEY, "/v", VALUE, "/t", "REG_SZ", "/d", &cmd, "/f"]))?;
        // A second copy exits by itself if one is already running.
        spawn_now()?;
        Ok("The backup service now starts when you sign in.".into())
    }

    pub fn uninstall() -> Result<String> {
        let _ = run(Command::new("reg").args(["delete", KEY, "/v", VALUE, "/f"]));
        let script = format!(
            "Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -like '*{SERVICE_ARG}*' }} | Invoke-CimMethod -MethodName Terminate"
        );
        let _ = quiet(Command::new("powershell").args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ]))
        .status();
        Ok("The backup service no longer starts at sign-in.".into())
    }
}
