use reqwest::{Client, Url, header, redirect::Policy};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RELEASE_API: &str =
    "https://api.github.com/repos/AshleyJackson/sellmyinference-agent/releases/latest";
const MAX_ASSET_BYTES: usize = 100 * 1024 * 1024;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<ReleaseAsset>,
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
}

fn asset_name_for(os: &str, arch: &str) -> Result<&'static str, String> {
    match (os, arch) {
        ("linux", "x86_64") => Ok("smi-agent-linux-x86_64"),
        ("macos", "x86_64") => Ok("smi-agent-macos-x86_64"),
        ("macos", "aarch64") => Ok("smi-agent-macos-aarch64"),
        ("windows", "x86_64") => Ok("smi-agent-windows-x86_64.exe"),
        _ => Err(format!("updates are not published for {os}-{arch}")),
    }
}

fn checksum_for<'a>(manifest: &'a str, asset_name: &str) -> Result<&'a str, String> {
    for line in manifest.lines() {
        let mut fields = line.split_whitespace();
        let Some(checksum) = fields.next() else {
            continue;
        };
        let Some(name) = fields.next() else {
            continue;
        };
        if name.trim_start_matches('*') == asset_name {
            if checksum.len() == 64 && checksum.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Ok(checksum);
            }
            return Err("release checksum is invalid".into());
        }
    }
    Err("release has no checksum for this platform".into())
}

fn asset_url(release: &Release, name: &str) -> Result<Url, String> {
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .ok_or_else(|| format!("latest release has no {name} asset"))?;
    let url = Url::parse(&asset.browser_download_url)
        .map_err(|_| "latest release has an invalid asset URL".to_string())?;
    let expected_path = format!(
        "/AshleyJackson/sellmyinference-agent/releases/download/{}/",
        release.tag_name
    );
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || !url.path().starts_with(&expected_path)
    {
        return Err("latest release returned an unexpected asset URL".into());
    }
    Ok(url)
}

async fn download(client: &Client, url: Url) -> Result<Vec<u8>, String> {
    let mut response = client
        .get(url)
        .header(header::ACCEPT, "application/octet-stream")
        .send()
        .await
        .map_err(|_| "could not download the latest agent release".to_string())?;
    if !response.status().is_success() {
        return Err("could not download the latest agent release".into());
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_ASSET_BYTES as u64)
    {
        return Err("release asset exceeds the size limit".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "could not read the latest agent release".to_string())?
    {
        if chunk.len() > MAX_ASSET_BYTES.saturating_sub(bytes.len()) {
            return Err("release asset exceeds the size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn checksum(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn stage_path(executable: &Path) -> Result<PathBuf, String> {
    let parent = executable
        .parent()
        .ok_or_else(|| "cannot locate the installed agent directory".to_string())?;
    let filename = executable
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "cannot identify the installed agent".to_string())?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is invalid".to_string())?
        .as_nanos();
    Ok(parent.join(format!(".{filename}.update-{}-{stamp}", std::process::id())))
}

pub async fn update() -> Result<(), String> {
    let asset_name = asset_name_for(env::consts::OS, env::consts::ARCH)?;
    let client = Client::builder()
        .user_agent(concat!("smi-agent/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::limited(5))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "cannot initialize the update client".to_string())?;

    let response = client
        .get(RELEASE_API)
        .header(header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| "cannot check GitHub Releases".to_string())?;
    if !response.status().is_success() {
        return Err("cannot check GitHub Releases".into());
    }
    let release: Release = response
        .json()
        .await
        .map_err(|_| "GitHub returned invalid release metadata".to_string())?;

    let manifest = download(&client, asset_url(&release, "SHA256SUMS")?).await?;
    let manifest = std::str::from_utf8(&manifest)
        .map_err(|_| "release checksum file is invalid".to_string())?;
    let expected = checksum_for(manifest, asset_name)?;
    let binary = download(&client, asset_url(&release, asset_name)?).await?;
    if checksum(&binary) != expected.to_ascii_lowercase() {
        return Err("downloaded agent failed SHA-256 verification".into());
    }

    let executable =
        env::current_exe().map_err(|_| "cannot locate the installed agent".to_string())?;
    if fs::read(&executable)
        .ok()
        .is_some_and(|current| checksum(&current) == expected.to_ascii_lowercase())
    {
        println!("smi-agent is already current ({})", release.tag_name);
        return Ok(());
    }

    let staged = stage_path(&executable)?;
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .map_err(|_| "cannot stage the agent update".to_string())?;
        file.write_all(&binary)
            .and_then(|_| file.sync_all())
            .map_err(|_| "cannot write the staged agent update".to_string())?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
                .map_err(|_| "cannot set executable permissions on the update".to_string())?;
        }
        self_replace::self_replace(&staged).map_err(|_| {
            "cannot replace the installed agent; stop its service and retry".to_string()
        })?;
        Ok(())
    })();
    let _ = fs::remove_file(&staged);
    if result.is_ok() {
        println!(
            "Updated to {}. Restart the agent service to run the new binary.",
            release.tag_name
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_release_assets_for_supported_platforms() {
        assert_eq!(
            asset_name_for("linux", "x86_64").unwrap(),
            "smi-agent-linux-x86_64"
        );
        assert_eq!(
            asset_name_for("macos", "aarch64").unwrap(),
            "smi-agent-macos-aarch64"
        );
        assert_eq!(
            asset_name_for("macos", "x86_64").unwrap(),
            "smi-agent-macos-x86_64"
        );
        assert_eq!(
            asset_name_for("windows", "x86_64").unwrap(),
            "smi-agent-windows-x86_64.exe"
        );
        assert!(asset_name_for("linux", "riscv64").is_err());
    }

    #[test]
    fn parses_only_a_well_formed_matching_checksum() {
        let manifest = "a".repeat(64) + "  smi-agent-linux-x86_64\n";
        assert_eq!(
            checksum_for(&manifest, "smi-agent-linux-x86_64").unwrap(),
            "a".repeat(64)
        );
        assert!(checksum_for(&manifest, "smi-agent-windows-x86_64.exe").is_err());
        assert!(
            checksum_for(
                &format!("{}  smi-agent-linux-x86_64\n", "z".repeat(64)),
                "smi-agent-linux-x86_64"
            )
            .is_err()
        );
    }
}
