use sha2::{Digest, Sha256};
use std::{env, path::Path, process::Command};

fn warning_path(config: &Path) -> std::path::PathBuf {
    let mut path = config.as_os_str().to_owned();
    path.push(".missing-model.txt");
    path.into()
}

pub fn warn_missing(config: &Path, message: &str) {
    use std::{fs, io::Write};
    let path = warning_path(config);
    if fs::read_to_string(&path).is_ok_and(|old| old == message) {
        return;
    }
    eprintln!("smi-agent: warning: {message}");
    // The worker exits between probes; retain just the last warning so unchanged
    // inventories don't fill the journal and headless tasks have readable guidance.
    if let Some(dir) = path.parent()
        && let Ok(mut tmp) = tempfile::NamedTempFile::new_in(dir)
        && tmp.write_all(message.as_bytes()).is_ok()
    {
        let _ = tmp.persist(path);
    }
}

pub fn clear_warning(config: &Path) {
    let _ = std::fs::remove_file(warning_path(config));
}

pub fn install(config: &Path) -> Result<(), String> {
    let config = std::path::absolute(config).map_err(|_| "cannot resolve configuration path")?;
    let exe = env::current_exe().map_err(|_| "cannot locate agent executable")?;
    let path_text = |p: &Path| {
        p.to_str()
            .filter(|s| !s.chars().any(char::is_control))
            .map(str::to_owned)
            .ok_or("service paths must be Unicode and contain no control characters")
    };
    let config = path_text(&config)?;
    let exe = path_text(&exe)?;
    // Each configuration is an independent instance. Never derive a service name from the token.
    let id = format!("smi-agent-{:x}", Sha256::digest(config.as_bytes()));
    let name = &id[..26];
    platform(name, &exe, &config)?;
    println!("Registered {name} for boot and requested immediate startup.");
    Ok(())
}

fn checked(command: &mut Command, action: &str) -> Result<(), String> {
    let status = command.status().map_err(|e| format!("{action}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{action}: {status}"))
    }
}

#[cfg(unix)]
fn identity(flag: &str) -> Result<String, String> {
    let out = Command::new(if cfg!(target_os = "macos") {
        "/usr/bin/id"
    } else {
        "id"
    })
    .arg(flag)
    .output()
    .map_err(|_| "cannot identify service user")?;
    if !out.status.success() {
        return Err("cannot identify service user".into());
    }
    let value = String::from_utf8(out.stdout).map_err(|_| "invalid service user")?;
    Ok(value.trim_end().to_owned())
}

#[cfg(target_os = "linux")]
fn platform(name: &str, exe: &str, config: &str) -> Result<(), String> {
    use std::{fs, io::Write, path::PathBuf};
    if identity("-u")? == "0" {
        return Err(
            "run install as the unprivileged account that will serve inference, not root".into(),
        );
    }
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .ok_or("no user configuration directory")?;
    let dir = base.join("systemd/user");
    fs::create_dir_all(&dir).map_err(|_| "cannot create systemd user unit directory")?;
    let quote = |s: &str| {
        format!(
            "\"{}\"",
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%")
        )
    };
    let unit = format!("{name}.service");
    let mut file =
        tempfile::NamedTempFile::new_in(&dir).map_err(|_| "cannot stage systemd unit")?;
    write!(file,"[Unit]\nDescription=Sell My Inference worker\n\n[Service]\nExecStart={} service-worker {}\nRestart=on-failure\nRestartSec=15\nNoNewPrivileges=yes\n\n[Install]\nWantedBy=default.target\n",quote(&format!(":{exe}")),quote(config)).map_err(|_|"cannot write systemd unit")?;
    file.persist(dir.join(&unit))
        .map_err(|_| "cannot install systemd unit")?;
    let timer = format!("{name}.timer");
    let mut file =
        tempfile::NamedTempFile::new_in(&dir).map_err(|_| "cannot stage systemd timer")?;
    write!(file,"[Unit]\nDescription=Recheck model availability for {name}\n\n[Timer]\nOnUnitInactiveSec=15min\nAccuracySec=1s\nUnit={unit}\n\n[Install]\nWantedBy=timers.target\n").map_err(|_|"cannot write systemd timer")?;
    file.persist(dir.join(&timer))
        .map_err(|_| "cannot install systemd timer")?;
    checked(
        Command::new("loginctl").arg("enable-linger"),
        "enable user lingering (if denied, ask an administrator to run loginctl enable-linger for your user)",
    )?;
    checked(
        Command::new("systemctl").args(["--user", "daemon-reload"]),
        "reload systemd user units",
    )?;
    checked(
        Command::new("systemctl").args(["--user", "enable", &unit]),
        "enable worker at boot",
    )?;
    checked(
        Command::new("systemctl").args(["--user", "enable", "--now", &timer]),
        "enable model recheck timer",
    )?;
    checked(
        Command::new("systemctl").args(["--user", "restart", &unit]),
        "start worker",
    )?;
    println!("Check status: systemctl --user status {unit}");
    Ok(())
}

#[cfg(target_os = "macos")]
fn platform(name: &str, exe: &str, config: &str) -> Result<(), String> {
    use std::{io::Write, process::Stdio};
    if identity("-u")? == "0" {
        return Err("run install as the unprivileged worker account, not root; sudo is requested only to register the daemon".into());
    }
    let xml = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let user = identity("-un")?;
    let label = format!("com.sellmyinference.{name}");
    let plist = format!("/Library/LaunchDaemons/{label}.plist");
    let domain = format!("system/{label}");
    let content = format!(
        "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>Label</key><string>{label}</string><key>UserName</key><string>{}</string><key>ProgramArguments</key><array><string>{}</string><string>service-worker</string><string>{}</string></array><key>RunAtLoad</key><true/><key>StartInterval</key><integer>900</integer><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict><key>ThrottleInterval</key><integer>15</integer></dict></plist>",
        xml(&user),
        xml(exe),
        xml(config)
    );
    let mut writer = Command::new("/usr/bin/sudo")
        .args(["/usr/bin/tee", &plist])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|_| "cannot install LaunchDaemon")?;
    let wrote = writer.stdin.take().unwrap().write_all(content.as_bytes());
    if !writer
        .wait()
        .map_err(|_| "cannot wait for LaunchDaemon installation")?
        .success()
        || wrote.is_err()
    {
        return Err("cannot write LaunchDaemon".into());
    }
    let launch = |args: &[&str], action: &str| {
        checked(
            Command::new("/usr/bin/sudo")
                .arg("/bin/launchctl")
                .args(args),
            action,
        )
    };
    if Command::new("/bin/launchctl")
        .args(["print", &domain])
        .output()
        .is_ok_and(|o| o.status.success())
    {
        launch(&["bootout", &domain], "stop previously registered worker")?;
    }
    launch(&["enable", &domain], "enable worker at boot")?;
    launch(&["bootstrap", "system", &plist], "bootstrap worker")?;
    println!("Check status: launchctl print {domain}");
    Ok(())
}

#[cfg(windows)]
fn platform(name: &str, exe: &str, config: &str) -> Result<(), String> {
    checked(
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("register-task.ps1"),
            ])
            .env("SMI_TASK_NAME", name)
            .env("SMI_TASK_EXE", exe)
            .env("SMI_TASK_CONFIG", config),
        "register Windows startup task (run install from an elevated terminal as the same user)",
    )?;
    println!("Check status: Get-ScheduledTask -TaskName {name}");
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform(_: &str, _: &str, _: &str) -> Result<(), String> {
    Err("unsupported service platform; use install --no-service".into())
}
