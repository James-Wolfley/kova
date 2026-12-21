//! The download runs setup from a private temporary directory. Only the
//! selected permanent copy starts a daemon, registers login or applies updates.
use super::publish;
use crate::updates::{
    digest,
    portable::{DATA, REQUIRED},
};
use anyhow::{Context, Result, ensure};
use kova_core::{KovaPaths, paths::Locations};
use std::{
    env, fs,
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};

fn setup_source() -> Option<PathBuf> {
    env::var_os("KOVA_SETUP_SOURCE").map(PathBuf::from)
}

#[test]
#[ignore = "requires a disposable Windows profile, setup payload and cached dictation models"]
fn isolated_setup_payload() -> Result<()> {
    use super::*;
    use kova_core::paths::Locations;
    let root = PathBuf::from(env::var_os("KOVA_TEST_ROOT").context("Missing sandbox")?);
    ensure!(
        root.is_absolute() && root.starts_with(dirs::data_local_dir().unwrap().join("KovaTest"))
    );
    for key in ["CONFIG", "STATE", "DATA", "RUNTIME"] {
        let path =
            PathBuf::from(env::var_os(format!("KOVA_{key}_DIR")).context("Missing override")?);
        ensure!(path.starts_with(&root));
    }
    ensure!(setup_source() == Some(root.join("Kova.exe")) && root.join("Kova.exe").is_file());
    let portable = env::var("KOVA_TEST_MODE")? == "portable";
    ensure!(portable || env::var("KOVA_USE_LOCATIONS").as_deref() == Ok("1"),
        "Set KOVA_USE_LOCATIONS=1 to test custom settings in this sandbox");
    let mut locations = Locations {
        bin: root.join("My Application"),
        settings: root.join("My Settings"),
        chat: root.join("My Chat"),
    };
    let paths = if portable {
        let p = KovaPaths::portable_paths().unwrap();
        activate_portable(&p)?;
        p
    } else {
        let p = KovaPaths::resolve();
        let occupied = root.join("Occupied");
        fs::create_dir(&occupied)?;
        fs::write(occupied.join("unrelated.txt"), "keep")?;
        locations.bin = occupied;
        assert!(preflight(&p, &locations).is_err());
        locations.bin = root.join("My Application");
        p
    };
    let original = KovaConfig::load(&paths)?;
    let mut config = original.clone();
    config.dictation.mode = Mode::Dictation;
    config.autostart = false;
    config.panel.foreground_only = true;
    if !portable {
        config.set_models_folder(root.join("My Models"));
    }
    ensure!(
        models(&config)
            .iter()
            .all(|m| m.is_installed(&config.tts.models_dir)),
        "Missing cached models"
    );
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        install(
            Plan {
                original,
                config,
                accepted: true,
                fresh: false,
                connection: Connection::Saved,
                cancelled: Default::default(),
            },
            paths.clone(),
            locations.clone(),
            false,
            None,
            Default::default(),
            Default::default(),
            |s| println!("{s}"),
            |_| {},
        )
        .await?;
        let dest = KovaPaths::resolve();
        assert_eq!(dest.is_portable(), portable);
        if portable {
            assert!(!Locations::file().exists());
        } else {
            assert_eq!(Locations::installed(), locations);
            assert_eq!(dest.config_dir, locations.settings);
            assert_eq!(dest.chat_log(), locations.chat.join("chat.jsonl"));
        }
        assert!(application(&dest)?.is_file());
        #[cfg(feature = "ui")]
        assert!(installed_panel(&dest).is_err());
        ipc::send_request(&dest, &ControlRequest::ArmSetupCompletion).await?;
        let response = ipc::send_request(&dest, &ControlRequest::FinishSetup).await?;
        ensure!(
            !matches!(response, ControlResponse::Error { .. }),
            "{response:?}"
        );
        assert!(!KovaConfig::load(&dest)?.panel.setup_pending);
        #[cfg(feature = "ui")]
        assert_eq!(installed_panel(&dest)?, Some(application(&dest)?));
        ipc::send_request(&dest, &ControlRequest::Quit).await?;
        Ok(())
    })
}

fn folder(paths: &KovaPaths, locations: &Locations) -> PathBuf {
    if paths.is_portable() {
        paths.data_dir.parent().unwrap().join("app")
    } else {
        locations.bin.clone()
    }
}

pub fn application(paths: &KovaPaths) -> Result<PathBuf> {
    if setup_source().is_some() {
        Ok(folder(paths, &Locations::installed()).join("kova.exe"))
    } else {
        Ok(env::current_exe()?)
    }
}

pub fn preflight(paths: &KovaPaths, locations: &Locations) -> Result<()> {
    if setup_source().is_none() {
        return Ok(());
    }
    let dest = folder(paths, locations);
    ensure!(
        dest.is_absolute() && dest.parent().is_some(),
        "Choose an application folder."
    );
    for p in dest.ancestors() {
        if p.try_exists()? {
            let meta = p.symlink_metadata()?;
            ensure!(
                meta.is_dir() && meta.file_attributes() & 0x400 == 0,
                "Choose an application folder without links or junctions."
            );
        }
    }
    // Repeating the same setup after a failed download or verification is safe.
    // Never merge a distribution into somebody else's program directory.
    if dest.exists() && dest.read_dir()?.next().is_some() {
        let source = env::current_exe()?;
        let root = source.parent().unwrap();
        for name in REQUIRED.into_iter().chain(DATA) {
            let path = dest.join(name);
            if DATA.contains(&name) && !path.try_exists()? && !root.join(name).try_exists()? {
                continue;
            }
            ensure!(
                path.is_file()
                    && path.symlink_metadata()?.file_attributes() & 0x400 == 0
                    && digest(&path)? == digest(&root.join(name))?,
                "Choose an empty application folder or update the existing copy from Kova."
            );
        }
    }
    Ok(())
}

pub fn deploy(paths: &KovaPaths, locations: &Locations) -> Result<()> {
    let Some(stub) = setup_source() else {
        return Ok(());
    };
    preflight(paths, locations)?;
    let dest = folder(paths, locations);
    if !dest.join("kova.exe").exists() {
        let parent = dest.parent().unwrap();
        fs::create_dir_all(parent)?;
        let stage = tempfile::Builder::new()
            .prefix(".kova-install-")
            .tempdir_in(parent)?;
        let exe = env::current_exe()?;
        for name in REQUIRED.into_iter().chain(DATA) {
            let source = exe.parent().unwrap().join(name);
            if DATA.contains(&name) && !source.try_exists()? {
                continue;
            }
            fs::copy(source, stage.path().join(name))?;
        }
        if dest.exists() {
            fs::remove_dir(&dest)?;
        }
        fs::rename(stage.path(), &dest)?;
    }
    if paths.is_portable() {
        let name = stub.file_name().context("Missing launcher name")?;
        publish(
            &dest.parent().unwrap().join("launcher.json"),
            &serde_json::to_vec(&(name.to_string_lossy(), digest(&stub)?))?,
        )?;
    } else if !Locations::isolated() {
        shortcut(&dest.join("kova.exe"), true)?;
    }
    Ok(())
}

// Keep the paths as environment values, outside the script. Never replace
// or remove a Start menu entry belonging to a different application.
pub fn shortcut(exe: &Path, create: bool) -> Result<Option<PathBuf>> {
    let link = dirs::config_dir()
        .context("Missing Start menu")?
        .join("Microsoft/Windows/Start Menu/Programs/Kova.lnk");
    if !create && !link.try_exists()? {
        return Ok(None);
    }
    if link.try_exists()? {
        ensure!(
            link.symlink_metadata()?.file_attributes() & 0x400 == 0,
            "Unexpected Kova shortcut link."
        );
    }
    let status = Command::new(
        PathBuf::from(env::var_os("SystemRoot").context("Missing Windows directory")?)
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    )
    .creation_flags(0x08000000)
    .env("KOVA_TARGET", exe)
    .env("KOVA_LINK", &link)
    .env("KOVA_CREATE", if create { "1" } else { "0" })
    .args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        r#"
            $ErrorActionPreference='Stop'
            $s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:KOVA_LINK)
            if(Test-Path -LiteralPath $env:KOVA_LINK){
                if($s.TargetPath -ne $env:KOVA_TARGET -or $s.Arguments){exit 2}
            } elseif($env:KOVA_CREATE -eq '1'){
                $s.TargetPath=$env:KOVA_TARGET
                $s.WorkingDirectory=[IO.Path]::GetDirectoryName($env:KOVA_TARGET)
                $s.Save()
            }
        "#,
    ])
    .status()?;
    if status.code() == Some(2) && !create {
        return Ok(None);
    }
    ensure!(
        status.success(),
        "Check the Kova shortcut in your Start menu and retry."
    );
    Ok(Some(link))
}
