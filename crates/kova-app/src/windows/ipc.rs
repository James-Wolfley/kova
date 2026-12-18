//! The runtime file advertises a PID while its daemon holds the file open.
//! Check the server PID before writing any requests to the local pipe.
use super::*;
use std::{
    fs::File,
    io::{self, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::{
    Foundation::{ERROR_PIPE_BUSY, LocalFree},
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_READ, SECURITY_IDENTIFICATION},
    System::Pipes::GetNamedPipeServerProcessId,
};

fn name(pid: u32) -> String {
    format!(r"\\.\pipe\kova-{pid}")
}

fn bind(first: bool) -> io::Result<NamedPipeServer> {
    // Protected DACL: only the object owner can open another handle.
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the descriptor is allocated by Windows, valid for this synchronous
    // CreateNamedPipe call and released with LocalFree on either result.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            windows_sys::w!("D:P(A;;GA;;;OW)"),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let result = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name(std::process::id()), (&raw mut attrs).cast());
        LocalFree(descriptor);
        result
    }
}

pub async fn serve_ipc(
    paths: &KovaPaths,
    handler: std::sync::Arc<dyn ControlHandler>,
) -> Result<()> {
    std::fs::create_dir_all(&paths.runtime_dir)?;
    let mut listener = bind(true)?;
    let mut endpoint = File::options()
        .create(true)
        .truncate(true)
        .write(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(paths.control_socket())
        .context("cannot publish pipe (another daemon running?)")?;
    write!(endpoint, "{}", std::process::id())?;
    tokio::spawn(async move {
        let _endpoint = endpoint;
        loop {
            let result = listener.connect().await;
            let next = match bind(false) {
                Ok(next) => next,
                Err(e) => {
                    warn!("cannot create IPC listener: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                }
            };
            let stream = std::mem::replace(&mut listener, next);
            if result.is_ok() {
                let h = handler.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_connection(stream, h).await {
                        debug!("pipe disconnected: {e}");
                    }
                });
            }
        }
    });
    Ok(())
}

pub async fn connect(path: &Path) -> io::Result<NamedPipeClient> {
    let pid = std::fs::read_to_string(path)?
        .parse::<u32>()
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let mut options = ClientOptions::new();
    options.security_qos_flags(SECURITY_IDENTIFICATION);
    for _ in 0..50 {
        let client = match options.open(name(pid)) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                continue;
            }
            other => other?,
        };
        let mut actual = 0;
        // SAFETY: client owns this live handle, actual is a writable DWORD.
        if unsafe { GetNamedPipeServerProcessId(client.as_raw_handle(), &mut actual) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if actual != pid {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        return Ok(client);
    }
    Err(io::ErrorKind::TimedOut.into())
}
