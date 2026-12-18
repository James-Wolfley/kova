//! Windows storage shared by the private server and executable installer.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Component, Path, Prefix},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW,
    },
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
};

pub(crate) fn plain(path: &Path) -> Result<fs::Metadata> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Unexpected managed reparse point: {}",
        path.display()
    );
    Ok(meta)
}

pub(crate) fn private_dir(path: &Path, create: bool) -> Result<()> {
    ensure!(
        path.is_absolute()
            && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            && !path.components().any(|c| c == Component::ParentDir),
        "Expected an absolute local drive path: {}",
        path.display()
    );
    // Inspect each existing component before creating anything through it.
    for dir in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if create && !dir.try_exists()? {
            fs::create_dir(dir)?;
        }
        ensure!(
            plain(dir)?.is_dir(),
            "Expected directory: {}",
            dir.display()
        );
    }
    if create {
        protect(path).with_context(|| format!("Protect managed directory {}", path.display()))?;
    }
    Ok(())
}

fn protect(path: &Path) -> io::Result<()> {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut descriptor = std::ptr::null_mut();
    // Protected DACL inherited by files and directories. Only the owner and
    // SYSTEM have access. The descriptor lives through the synchronous call.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            windows_sys::w!("D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)"),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let ok = SetFileSecurityW(
            name.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        );
        let result = if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        LocalFree(descriptor);
        result
    }
}

pub(crate) fn lock_file(root: &Path) -> Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root.join(".lock"))?;
    ensure!(file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0);
    Ok(file)
}
