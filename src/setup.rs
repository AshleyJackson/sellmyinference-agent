use super::{Config, Error};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

type Settings = BTreeMap<String, String>;

fn path() -> Option<PathBuf> {
    if let Some(path) = env::var_os("SMI_CONFIG_FILE") {
        return Some(path.into());
    }
    let base = if cfg!(windows) {
        env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
    };
    base.map(|p| p.join("smi-agent").join("config.json"))
}

pub fn read() -> Result<Settings, Error> {
    let Some(path) = path() else {
        return Ok(Settings::new());
    };
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Settings::new()),
        Err(_) => return Err("cannot read agent configuration"),
    };
    serde_json::from_slice(&data)
        .map_err(|_| "invalid agent configuration; run `smi-agent install --force` to replace")
}

fn line() -> Result<String, Error> {
    let mut value = String::new();
    if io::stdin()
        .read_line(&mut value)
        .map_err(|_| "cannot read setup input")?
        == 0
    {
        return Err("setup cancelled before saving");
    }
    Ok(value.trim_end_matches(['\n', '\r']).to_owned())
}

pub fn worker_config(path: &Path) -> Result<Config, Error> {
    let data = fs::read(path).map_err(|_| "cannot read service configuration")?;
    let settings: Settings =
        serde_json::from_slice(&data).map_err(|_| "invalid service configuration")?;
    Config::from_settings(|k| settings.get(k).cloned())
}

pub fn install(force: bool, service: bool) -> Result<(), String> {
    let dest = path().ok_or("set SMI_CONFIG_FILE or configure a user home directory")?;
    if dest.exists() && !force {
        if !service {
            return Err("configuration already exists; use install --force to replace it".into());
        }
        worker_config(&dest)?;
        println!("Reusing {}.", dest.display());
    } else {
        configure(&dest, force)?;
        println!("Saved {}.", dest.display());
    }
    if service {
        super::service::install(&dest).map_err(|e|format!("service setup failed: {e}. Configuration retained; rerun `smi-agent install` to retry."))?;
    }
    Ok(())
}

fn configure(dest: &Path, force: bool) -> Result<(), Error> {
    let mut settings = Settings::new();
    eprintln!("Paste the instance token from Seller instances (input hidden):");
    let token = if io::stdin().is_terminal() {
        rpassword::read_password().map_err(|_| "cannot read hidden token")?
    } else {
        line()?
    };
    settings.insert("SMI_INSTANCE_TOKEN".into(), token);
    for (key, label, default) in [
        (
            "SMI_ROUTER_URL",
            "Router origin",
            "https://inf.sellmyinference.com",
        ),
        (
            "SMI_WANTED_MODELS_URL",
            "Wanted-model catalog URL",
            "https://sellmyinference.com/api/models/wanted",
        ),
        (
            "SMI_LOCAL_URL",
            "Local inference URL; leave blank to auto-detect",
            "",
        ),
        (
            "SMI_MODEL",
            "Preferred model ID; leave blank to auto-select",
            "",
        ),
    ] {
        eprint!("{label} [{default}]: ");
        let input = line()?;
        let value = if input.is_empty() {
            default
        } else {
            input.trim()
        };
        if !value.is_empty() {
            settings.insert(key.into(), value.to_owned());
        }
    }
    Config::from_settings(|k| settings.get(k).cloned())?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut dirs = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.recursive(true)
        .create(parent)
        .map_err(|_| "cannot create configuration directory")?;
    let mut staged =
        tempfile::NamedTempFile::new_in(parent).map_err(|_| "cannot stage configuration")?;
    serde_json::to_writer_pretty(staged.as_file_mut(), &settings)
        .map_err(|_| "cannot write configuration")?;
    staged
        .flush()
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|_| "cannot flush configuration")?;
    if force {
        staged.persist(dest)
    } else {
        staged.persist_noclobber(dest)
    }
    .map_err(|_| "cannot save configuration")?;
    Ok(())
}
