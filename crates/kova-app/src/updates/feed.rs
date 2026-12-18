use super::{Channel, target as target_name};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Url, blocking::Client, redirect::Policy};
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::Deserialize;
use std::{io::Read, time::Duration};

pub(super) const MAX_SIZE: u64 = if cfg!(windows) { 1024 } else { 512 } * 1024 * 1024;
const MAX_METADATA: u64 = 32 * 1024;
const REPOSITORY: &str = "/James-Wolfley/kova/releases/";
const INDEX: &str = "https://api.github.com/repos/James-Wolfley/kova/releases?per_page=100";
const INDEX_LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct Entry {
    draft: bool,
    prerelease: bool,
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
}

fn dev_version(v: &Version) -> bool {
    v.build.is_empty() && v.pre.is_empty()
}

fn newest_dev(entries: &[Entry], name: &str) -> Option<Version> {
    entries
        .iter()
        .filter(|e| {
            e.prerelease
                && !e.draft
                && e.assets
                    .iter()
                    .any(|a| a.name == name && a.state == "uploaded")
        })
        .filter_map(|e| Version::parse(e.tag_name.strip_prefix('v')?).ok())
        .filter(dev_version)
        .max()
}

fn dev_manifest() -> Result<Option<(Version, Url)>> {
    let asset = format!("kova-{}.json", target_name());
    let mut bytes = Vec::new();
    download(&https(INDEX)?, INDEX_LIMIT, 30)?
        .take(INDEX_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= INDEX_LIMIT,
        "Oversized GitHub release list"
    );
    let entries: Vec<Entry> = serde_json::from_slice(&bytes)?;
    let Some(version) = newest_dev(&entries, &asset) else {
        return Ok(None);
    };
    // Never follow arbitrary links supplied by the index.
    let url = https(&format!(
        "https://github.com{REPOSITORY}download/v{version}/{asset}"
    ))?;
    Ok(Some((version, url)))
}

#[derive(Debug)]
struct MissingAsset;

impl std::fmt::Display for MissingAsset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("No published GitHub release asset for this build")
    }
}
impl std::error::Error for MissingAsset {}

// Release staging checks for the complete URL in each production executable.
const PUBLIC_FEED: Option<&str> = public_feed(
    cfg!(target_arch = "x86_64"),
    cfg!(windows),
    kova_voice::HAS_ORPHEUS,
    kova_voice::HAS_ORPHEUS_CUDA,
);

const fn public_feed(x64: bool, windows: bool, orpheus: bool, cuda: bool) -> Option<&'static str> {
    if !x64 || !orpheus || cuda {
        None
    } else if windows {
        Some(
            "https://github.com/James-Wolfley/kova/releases/latest/download/kova-windows-x86_64-vulkan.json",
        )
    } else {
        Some(
            "https://github.com/James-Wolfley/kova/releases/latest/download/kova-linux-x86_64.json",
        )
    }
}

fn github_asset(url: &Url) -> bool {
    url.host_str() == Some("github.com")
        && url.port().is_none()
        && url.path().strip_prefix(REPOSITORY).is_some_and(|path| {
            path.starts_with("latest/download/") || path.starts_with("download/")
        })
}

fn allowed_redirect(previous: &[Url], next: &Url) -> bool {
    !previous.is_empty()
        && previous.len() <= 3
        && previous.iter().all(github_asset)
        && https(next.as_str()).is_ok()
        && next.port().is_none()
        && (github_asset(next) || next.host_str() == Some("release-assets.githubusercontent.com"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    payload: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    version: String,
    target: String,
    expires: u64,
    size: u64,
    sha256: String,
    url: String,
}

pub(super) struct Release {
    pub version: Version,
    pub size: u64,
    pub sha256: String,
    pub url: Url,
    pub expires: u64,
}

pub(super) struct Feed {
    url: Url,
    key: [u8; 32],
}

fn https(value: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "Expected an HTTPS release URL without credentials or fragment"
    );
    Ok(url)
}

impl Feed {
    pub fn configured() -> Result<Self> {
        let (url, key) = match (
            option_env!("KOVA_UPDATE_URL"),
            option_env!("KOVA_UPDATE_PUBLIC_KEY"),
        ) {
            (None, None) => (
                PUBLIC_FEED.context("Public updates require an x86-64 Vulkan build")?,
                include_str!("../update-key.txt").trim(),
            ),
            (Some(url), Some(key)) => (url, key),
            _ => anyhow::bail!("Custom feeds require both a URL and public key"),
        };
        let url = https(url)?;
        ensure!(
            PUBLIC_FEED.is_some() || !github_asset(&url),
            "Local editions require a separate update feed"
        );
        Ok(Self {
            url,
            key: STANDARD
                .decode(key)?
                .try_into()
                .ok()
                .context("Invalid Ed25519 public key")?,
        })
    }

    pub fn latest(&self, channel: Channel) -> Result<Option<Release>> {
        let (expected, url) = match channel {
            Channel::Release => (None, self.url.clone()),
            Channel::Dev => {
                ensure!(
                    super::dev_available(),
                    "Dev requires an official Vulkan build"
                );
                let Some((version, url)) = dev_manifest()? else {
                    return Ok(None);
                };
                (Some(version), url)
            }
        };
        let mut bytes = Vec::new();
        let input = match download(&url, MAX_METADATA, 30) {
            Err(e) if expected.is_none() && e.is::<MissingAsset>() => return Ok(None),
            other => other?,
        };
        input.take(MAX_METADATA + 1).read_to_end(&mut bytes)?;
        self.verify_for(&bytes, super::now(), expected.as_ref())
            .map(Some)
    }

    #[cfg(test)]
    fn verify(&self, bytes: &[u8], now: u64) -> Result<Release> {
        self.verify_for(bytes, now, None)
    }

    fn verify_for(&self, bytes: &[u8], now: u64, dev_tag: Option<&Version>) -> Result<Release> {
        ensure!(
            bytes.len() as u64 <= MAX_METADATA,
            "Oversized release metadata"
        );
        let envelope: Envelope = serde_json::from_slice(bytes)?;
        let payload = STANDARD.decode(envelope.payload)?;
        UnparsedPublicKey::new(&ED25519, self.key)
            .verify(&payload, &STANDARD.decode(envelope.signature)?)
            .map_err(|_| anyhow::anyhow!("Invalid release signature"))?;
        let m: Manifest = serde_json::from_slice(&payload)?;
        ensure!(m.schema == "kova-release-v1", "Unknown release format");
        ensure!(m.target == target_name(), "Wrong release target");
        ensure!(
            now > 0 && m.expires > now && m.expires - now <= 91 * 86400,
            "Expired release metadata or invalid clock"
        );
        ensure!((1..=MAX_SIZE).contains(&m.size), "Invalid binary size");
        ensure!(
            m.sha256.len() == 64 && m.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid SHA-256"
        );
        let version = Version::parse(&m.version)?;
        match dev_tag {
            Some(tag) => ensure!(
                dev_version(&version) && tag == &version,
                "Signed version does not match the Dev tag"
            ),
            None => ensure!(
                version.pre.is_empty() && version.build.is_empty(),
                "Expected stable version"
            ),
        }
        Ok(Release {
            version,
            size: m.size,
            sha256: m.sha256.to_ascii_lowercase(),
            url: https(&m.url)?,
            expires: m.expires,
        })
    }
}

pub(super) fn download(url: &Url, limit: u64, seconds: u64) -> Result<impl Read> {
    let response = Client::builder()
        .https_only(true)
        .user_agent(concat!("Kova/", env!("CARGO_PKG_VERSION")))
        .referer(false)
        .redirect(Policy::custom(|attempt| {
            if allowed_redirect(attempt.previous(), attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .timeout(Duration::from_secs(seconds))
        .build()?
        .get(url.clone())
        .send()
        .map_err(reqwest::Error::without_url)?;
    if response.status() == 404 && github_asset(url) {
        return Err(MissingAsset.into());
    }
    let response = response
        .error_for_status()
        .map_err(reqwest::Error::without_url)?;
    ensure!(
        response.status() == 200 && response.content_length().is_none_or(|n| n <= limit),
        "Unexpected response status or size"
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::{
        rand::SystemRandom,
        signature::{Ed25519KeyPair, KeyPair},
    };
    use serde_json::json;

    #[cfg(windows)]
    #[test]
    #[ignore = "runs the trusted Vulkan package at KOVA_TEST_WINDOWS_VULKAN_ZIP"]
    fn signed_portable_update_and_live_rollback() -> Result<()> {
        use super::super::{digest, now, portable};
        use std::{fs, path::PathBuf, process::Command};

        assert_eq!(target_name(), "windows-x86_64-vulkan");
        let zip = PathBuf::from(std::env::var_os("KOVA_TEST_WINDOWS_VULKAN_ZIP").unwrap());
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("app");
        let state = temp.path().join("state");
        fs::create_dir(&root)?;
        let dir = state
            .join("updates")
            .join(portable::installation_id(&root)?);
        fs::create_dir_all(&dir)?;
        let exe = root.join("kova.exe");
        fs::copy(std::env::current_exe()?, &exe)?;
        let old = digest(&exe)?;
        let mut archive = zip::ZipArchive::new(fs::File::open(&zip)?)?;
        for name in [
            "onnxruntime.dll",
            "onnxruntime_providers_shared.dll",
            "sherpa-onnx-c-api.dll",
            "sherpa-onnx-cxx-api.dll",
        ] {
            std::io::copy(
                &mut archive.by_name(name)?,
                &mut fs::File::create(root.join(name))?,
            )?;
        }
        let key = Ed25519KeyPair::from_seed_unchecked(&[5; 32]).unwrap();
        let url = "https://localhost/";
        let feed = Feed {
            url: https(url)?,
            key: key.public_key().as_ref().try_into().unwrap(),
        };
        let payload = serde_json::to_vec(&json!({
            "schema":"kova-release-v1","version":"1.2.3","target":target_name(),
            "expires":now()+3600,"size":zip.metadata()?.len(),"sha256":digest(&zip)?,"url":url
        }))?;
        let signed = serde_json::to_vec(&json!({
            "payload": STANDARD.encode(&payload),
            "signature": STANDARD.encode(key.sign(&payload))
        }))?;
        let release = feed.verify(&signed, now())?;
        portable::remember_executable();
        portable::apply(&dir, &root, &release, fs::File::open(zip)?, false)?;
        assert_ne!(digest(&exe)?, old);
        let status = Command::new(&exe)
            .current_dir(&root)
            .env("KOVA_STATE_DIR", &state)
            .env("KOVA_CONFIG_DIR", temp.path().join("config"))
            .env("KOVA_RUNTIME_DIR", temp.path().join("runtime"))
            .env("KOVA_DATA_DIR", temp.path().join("data"))
            .args(["update", "status"])
            .output()?;
        assert!(status.status.success());
        assert!(
            String::from_utf8(status.stdout)?
                .contains("windows-x86_64-vulkan | feed configured: true")
        );
        assert!(
            Command::new(&exe)
                .current_dir(&root)
                .env("KOVA_STATE_DIR", state)
                .env("KOVA_CONFIG_DIR", temp.path().join("config"))
                .env("KOVA_RUNTIME_DIR", temp.path().join("runtime"))
                .env("KOVA_DATA_DIR", temp.path().join("data"))
                .args(["update", "rollback"])
                .status()?
                .success()
        );
        assert_eq!(digest(&exe)?, old);
        assert!(!root.join("install-tts-engines.py").exists());
        Ok(())
    }

    #[test]
    fn dev_index_selects_highest_uploaded_matching_prerelease() {
        let entry = |tag, draft, prerelease, name, state| {
            json!({
                "tag_name":tag,"draft":draft,"prerelease":prerelease,"assets":[{"name":name,"state":state}]
            })
        };
        let rows: Vec<Entry> = serde_json::from_value(json!([
            entry("v1.0.0-alpha.10", false, true, "linux", "uploaded"),
            entry("v1.0.0-alpha.9", false, true, "linux", "uploaded"),
            entry("v2.0.0-alpha.1", true, true, "linux", "uploaded"),
            entry("v2.0.0-beta.1", false, false, "linux", "uploaded"),
            entry("v2.0.0", false, true, "linux", "uploaded"),
            entry("v2.0.1", false, false, "linux", "uploaded"),
            entry("v2.0.2", true, true, "linux", "uploaded"),
            entry("v2.0.3", false, true, "linux", "starter"),
            entry("v2.0.4", false, true, "other", "uploaded"),
            entry("v3.0.0-dev.8", false, true, "linux", "starter"),
            entry("v4.0.0-dev.8", false, true, "other", "uploaded"),
            entry("v5.0.0-dev.9+test", false, true, "linux", "uploaded")
        ]))
        .unwrap();
        assert_eq!(
            newest_dev(&rows, "linux").unwrap().to_string(),
            "2.0.0"
        );
        assert!(newest_dev(&rows, "missing").is_none());
    }

    #[test]
    fn only_allow_github_release_redirects() {
        let first = https(&format!(
            "https://github.com{REPOSITORY}latest/download/kova-linux-x86_64.json"
        ))
        .unwrap();
        let tag = https(&format!(
            "https://github.com{REPOSITORY}download/v1.0.0/kova-linux-x86_64.json"
        ))
        .unwrap();
        let cdn = https("https://release-assets.githubusercontent.com/example?token=test").unwrap();
        assert!(allowed_redirect(std::slice::from_ref(&first), &tag));
        assert!(allowed_redirect(&[first.clone(), tag], &cdn));
        assert!(!allowed_redirect(&[cdn], &first));
        for bad in [
            "http://release-assets.githubusercontent.com/a",
            "https://github.com/other/project/releases/download/a",
            "https://release-assets.githubusercontent.com.example.org/",
            "https://user@github.com/",
            "https://release-assets.githubusercontent.com:444/",
        ] {
            assert!(!allowed_redirect(
                std::slice::from_ref(&first),
                &Url::parse(bad).unwrap()
            ));
        }
    }

    #[test]
    fn only_vulkan_editions_use_public_updates() {
        for (windows, target) in [(false, "linux-x86_64"), (true, "windows-x86_64-vulkan")] {
            assert!(public_feed(true, windows, false, false).is_none());
            assert!(public_feed(true, windows, true, true).is_none());
            assert!(public_feed(false, windows, true, false).is_none());
            assert_eq!(
                public_feed(true, windows, true, false).unwrap(),
                format!("https://github.com{REPOSITORY}latest/download/kova-{target}.json")
            );
        }
        if option_env!("KOVA_UPDATE_URL").is_none()
            && option_env!("KOVA_UPDATE_PUBLIC_KEY").is_none()
        {
            assert_eq!(
                Feed::configured().is_ok(),
                matches!(
                    target_name().as_str(),
                    "linux-x86_64" | "windows-x86_64-vulkan"
                )
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires Python 3.11+, a native C compiler and OpenSSL 3+"]
    fn release_tool_round_trip() -> Result<()> {
        use std::{fs, process::Command};

        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let key = root.join("key.pem");
        let source = root.join("fixture.c");
        let binary = root.join("release");
        let installed = root.join("kova");
        fs::write(
            &source,
            "#include <stdio.h>\nint main(){puts(\"kova 1.2.3\");}\n",
        )?;
        ensure!(
            Command::new("cc")
                .arg(source)
                .arg("-o")
                .arg(&binary)
                .status()?
                .success()
        );
        ensure!(
            Command::new("openssl")
                .args(["genpkey", "-algorithm", "Ed25519", "-out"])
                .arg(&key)
                .status()?
                .success()
        );
        let public = Command::new("openssl")
            .args(["pkey", "-in"])
            .arg(&key)
            .args(["-pubout", "-outform", "DER"])
            .output()?;
        ensure!(public.status.success() && public.stdout.len() == 44);
        let feed = Feed {
            url: https("https://localhost/")?,
            key: public.stdout[12..].try_into()?,
        };
        let signed = Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/release-manifest.py"
            ))
            .arg("--key")
            .arg(key)
            .arg("--binary")
            .arg(&binary)
            .args([
                "--url",
                feed.url.as_str(),
                "--backend",
                super::super::backend(),
            ])
            .output()?;
        ensure!(
            signed.status.success(),
            "{}",
            String::from_utf8_lossy(&signed.stderr)
        );
        let release = feed.verify(&signed.stdout, super::super::now())?;
        assert_eq!(release.version, Version::new(1, 2, 3));
        fs::write(&installed, "original")?;
        super::super::install::apply(
            root,
            &installed,
            &fs::File::open(&installed)?,
            &release,
            fs::File::open(&binary)?,
        )?;
        assert_eq!(fs::read(&installed)?, fs::read(&binary)?);
        super::super::install::rollback(root, &installed)?;
        assert_eq!(fs::read(&installed)?, b"original");
        Ok(())
    }

    #[test]
    fn signed_metadata_binds_target_version_artifact_and_expiry() {
        let key = Ed25519KeyPair::from_pkcs8(
            Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                .unwrap()
                .as_ref(),
        )
        .unwrap();
        let url = "https://localhost/";
        let feed = Feed {
            url: https(url).unwrap(),
            key: key.public_key().as_ref().try_into().unwrap(),
        };
        let manifest = json!({"schema":"kova-release-v1","version":"1.2.3",
            "target":target_name(),
            "expires":100,"size":123,"sha256":"0".repeat(64),"url":url});
        let signed = |value: &serde_json::Value| {
            let payload = serde_json::to_vec(value).unwrap();
            serde_json::to_vec(&json!({
                "payload": STANDARD.encode(&payload),
                "signature": STANDARD.encode(key.sign(&payload))
            }))
            .unwrap()
        };
        let good = signed(&manifest);
        let mut preview = manifest.clone();
        preview["version"] = json!("1.2.3-alpha.1");
        let alpha = signed(&preview);
        let tag = Version::parse("1.2.3").unwrap();
        assert!(feed.verify_for(&good, 99, Some(&tag)).is_ok());
        assert!(feed.verify_for(&alpha, 99, Some(&tag)).is_err());
        assert!(
            feed.verify_for(&good, 99, Some(&Version::parse("1.2.4").unwrap()))
                .is_err()
        );
        assert!(feed.verify(&alpha, 99).is_err());
        assert_eq!(
            feed.verify(&good, 99).unwrap().version,
            Version::new(1, 2, 3)
        );
        assert!(feed.verify(&good, 100).is_err());
        assert!(
            feed.verify(&serde_json::to_vec(&manifest).unwrap(), 99)
                .is_err()
        );
        let other = Ed25519KeyPair::from_pkcs8(
            Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                .unwrap()
                .as_ref(),
        )
        .unwrap();
        let untrusted = Feed {
            url: feed.url.clone(),
            key: other.public_key().as_ref().try_into().unwrap(),
        };
        assert!(untrusted.verify(&good, 99).is_err());
        for (field, value) in [
            ("url", json!("file:///")),
            ("target", json!("wrong")),
            ("version", json!("1.0.0-rc")),
            ("size", json!(0)),
        ] {
            let mut changed = manifest.clone();
            changed[field] = value;
            assert!(feed.verify(&signed(&changed), 99).is_err());
        }
        let mut forged: serde_json::Value = serde_json::from_slice(&good).unwrap();
        let mut changed = manifest;
        changed["version"] = json!("9.9.9");
        forged["payload"] = json!(STANDARD.encode(serde_json::to_vec(&changed).unwrap()));
        assert!(
            feed.verify(&serde_json::to_vec(&forged).unwrap(), 99)
                .is_err()
        );
    }
}
