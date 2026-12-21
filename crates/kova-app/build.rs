use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    println!("cargo:rustc-check-cfg=cfg(bundled_licenses)");
    println!("cargo:rerun-if-env-changed=KOVA_LINUX_NOTICES");
    if target_os == "linux" && env::var_os("KOVA_LINUX_NOTICES").is_some() {
        println!("cargo:rustc-cfg=bundled_licenses");
    }

    // Rune's Windows event loop runs on the executable's main thread. The
    // default 1 MiB MSVC stack overflowed while creating the debug overlay.
    // Reserve address space only; Windows commits pages as needed.
    if env::var_os("CARGO_FEATURE_UI").is_some() && target_os == "windows" && target_env == "msvc" {
        println!("cargo:rustc-link-arg-bin=kova=/STACK:8388608");
    }

    // Embed the icon in the executable for Explorer, shortcuts and taskbar
    // pins, including builds without the UI. Both link.exe and lld-link accept
    // the compiled resource directly.
    if target_os == "windows" && target_env == "msvc" {
        embed_icon();
    }
}

fn embed_icon() {
    println!("cargo:rerun-if-changed=assets/kova.rc");
    println!("cargo:rerun-if-changed=assets/kova.ico");
    println!("cargo:rerun-if-env-changed=RC");

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("missing CARGO_MANIFEST_DIR"));
    let assets_dir = manifest_dir.join("assets");
    let rc_path = assets_dir.join("kova.rc");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("missing OUT_DIR"));
    let res_path = out_dir.join("kova-icon.res");

    compile_resource(&rc_path, &res_path)
        .unwrap_or_else(|error| panic!("failed to compile Windows icon resource: {error}"));
    println!("cargo:rustc-link-arg-bin=kova={}", res_path.display());
}

fn compile_resource(rc_path: &Path, res_path: &Path) -> Result<(), String> {
    let assets_dir = rc_path
        .parent()
        .ok_or("resource path has no parent directory")?;
    let candidates = rc_candidates();
    let mut attempted = Vec::new();

    for candidate in &candidates {
        attempted.push(candidate.to_string_lossy().into_owned());
        // Run in the assets directory because the .rc file names "kova.ico"
        // relative to itself.
        let output = Command::new(candidate)
            .current_dir(assets_dir)
            .arg("/fo")
            .arg(res_path)
            .arg(rc_path)
            .output();

        match output {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!(
                    "`{}` failed with {}:\n{stdout}{stderr}",
                    candidate.to_string_lossy(),
                    output.status
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "failed to launch `{}`: {error}",
                    candidate.to_string_lossy()
                ));
            }
        }
    }

    Err(format!(
        "no Windows resource compiler found (tried: {}); install LLVM or the Windows SDK, or set RC",
        attempted.join(", ")
    ))
}

fn rc_candidates() -> Vec<PathBuf> {
    if let Some(explicit) = env::var_os("RC").filter(|value| !value.is_empty()) {
        return vec![resolve_relative_program(PathBuf::from(explicit))];
    }

    let mut candidates = Vec::new();
    if cfg!(windows) {
        candidates.push(PathBuf::from("rc.exe"));
        candidates.extend(windows_sdk_rc_candidates());
        candidates.push(PathBuf::from("llvm-rc"));
        candidates.push(PathBuf::from("llvm-rc.exe"));
    } else {
        candidates.push(PathBuf::from("llvm-rc"));
    }
    candidates
}

fn resolve_relative_program(program: PathBuf) -> PathBuf {
    if program.is_relative() && program.components().count() > 1 {
        if let Ok(cwd) = env::current_dir() {
            return cwd.join(program);
        }
    }
    program
}

fn windows_sdk_rc_candidates() -> Vec<PathBuf> {
    let arch = match env::var("PROCESSOR_ARCHITECTURE").as_deref() {
        Ok("ARM64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };
    let mut candidates = Vec::new();

    if let Some(sdk_dir) = env::var_os("WindowsSdkDir") {
        let sdk_dir = PathBuf::from(sdk_dir);
        if let Some(version) = env::var_os("WindowsSDKVersion") {
            let version = version.to_string_lossy();
            let version = version.trim_end_matches(['\\', '/']);
            if !version.is_empty() {
                candidates.push(sdk_dir.join("bin").join(version).join(arch).join("rc.exe"));
            }
        }
        push_sdk_bin_candidates(&sdk_dir.join("bin"), arch, &mut candidates);
    }

    // A plain shell does not set WindowsSdkDir/WindowsSDKVersion, so also look
    // in the standard Windows Kits layout.
    for root_var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(root) = env::var_os(root_var) {
            push_sdk_bin_candidates(
                &PathBuf::from(root)
                    .join("Windows Kits")
                    .join("10")
                    .join("bin"),
                arch,
                &mut candidates,
            );
        }
    }

    candidates.retain(|path| path.is_file());
    candidates
}

fn push_sdk_bin_candidates(bin_dir: &Path, arch: &str, candidates: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(bin_dir) else {
        return;
    };
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    versions.sort();
    for version in versions.into_iter().rev() {
        let rc = version.join(arch).join("rc.exe");
        if rc.is_file() {
            candidates.push(rc);
        }
    }
}
