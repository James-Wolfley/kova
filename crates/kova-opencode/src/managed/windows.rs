use super::*;
use std::{
    ffi::OsString,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ChildExt,
    },
    path::PathBuf,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, WAIT_TIMEOUT},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW},
        SystemInformation::GetSystemWindowsDirectoryW,
        Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread, WaitForSingleObject},
    },
};

fn system_root() -> Result<PathBuf> {
    let mut buf = [0u16; 260];
    // SAFETY: buf is writable for the advertised length.
    let n = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    ensure!(n > 0 && n < buf.len(), "Cannot locate Windows directory");
    Ok(PathBuf::from(OsString::from_wide(&buf[..n])))
}

pub(super) fn check_policy() -> Result<()> {
    // OpenCode 2.6.0 checks the system drive and the 64-bit registry view.
    reject_inherited(&system_root()?.join(r"\ProgramData\opencode"))?;
    let mut bytes = 0;
    // SAFETY: query only the size. Never read or log the policy contents.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows_sys::w!("SOFTWARE\\Policies\\opencode"),
            windows_sys::w!("Config"),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            null_mut(),
            &mut bytes,
        )
    };
    ensure!(
        status == ERROR_FILE_NOT_FOUND,
        "Inherited or inaccessible OpenCode registry policy (status {status})"
    );
    Ok(())
}

pub(super) struct Server {
    job: OwnedHandle,
    child: std::process::Child,
    _lock: Arc<File>,
}

impl Server {
    pub(super) fn running(&self) -> bool {
        // SAFETY: the child owns this process handle for the duration of the call.
        unsafe { WaitForSingleObject(self.child.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }

    pub(super) async fn shutdown(&mut self) {
        // SAFETY: this unnamed job contains only our child and its descendants.
        unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
        let _ = timeout(Duration::from_secs(2), async {
            while self.running() {
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await;
    }
}

fn job() -> Result<OwnedHandle> {
    // SAFETY: default security, unnamed and non-inheritable. OwnedHandle closes
    // the sole handle on cancellation, daemon exit or any subsequent error.
    unsafe {
        let raw = CreateJobObjectW(null_mut(), null_mut());
        if raw.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(job)
    }
}

pub(super) fn launch(
    mut command: Command,
    lock: Arc<File>,
    tx: mpsc::Sender<Announcement>,
) -> Result<(Server, u32)> {
    let windows = system_root()?;
    let system = windows.join("System32");
    let job = job().context("Creating managed OpenCode job")?;
    let mut child = command
        .env("SystemRoot", &windows)
        .env("WINDIR", &windows)
        .env("COMSPEC", system.join("cmd.exe"))
        .env("PATH", std::env::join_paths([&system, &windows])?)
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
        .as_std_mut()
        .spawn()
        .context("Launching managed OpenCode")?;
    // SAFETY: assign before the primary thread can run or create descendants.
    // A failed assignment leaves a suspended process outside the job.
    unsafe {
        if AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            return Err(error).context("Assigning managed OpenCode job");
        }
        if ResumeThread(child.main_thread_handle().as_raw_handle()) == u32::MAX {
            return Err(io::Error::last_os_error()).context("Resuming managed OpenCode");
        }
    }
    let pid = child.id();
    let stdout = tokio::process::ChildStdout::from_std(child.stdout.take().unwrap())?;
    let stderr = tokio::process::ChildStderr::from_std(child.stderr.take().unwrap())?;
    tokio::spawn(drain(stdout, tx.clone()));
    tokio::spawn(drain(stderr, tx));
    Ok((
        Server {
            job,
            child,
            _lock: lock,
        },
        pid,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_probe() -> Result<()> {
        if std::env::var_os("KOVA_JOB_PROBE").is_none() {
            return Ok(());
        }
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_none());
        assert!(std::env::var_os("OPENCODE_SERVER_PASSWORD").is_none());
        let root = std::env::current_dir()?;
        for &(key, dir) in DIRS {
            assert_eq!(
                PathBuf::from(std::env::var_os(key).unwrap()),
                root.join(dir)
            );
        }
        std::fs::write("ready", b"")?;
        std::thread::sleep(Duration::from_secs(60));
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_job_exits_and_unlocks_root() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("private server");
        let lock = prepare(&root)?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .env_clear()
            .args(["--exact", "managed::windows::tests::job_probe"])
            .current_dir(&root)
            .env("KOVA_JOB_PROBE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for &(key, name) in DIRS {
            command.env(key, root.join(name));
        }
        let (tx, _rx) = mpsc::channel(4);
        let (server, _) = launch(command, Arc::new(lock), tx)?;
        timeout(Duration::from_secs(10), async {
            while !root.join("ready").exists() {
                assert!(server.running());
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        let Server {
            job,
            mut child,
            _lock,
        } = server;
        drop(job);
        timeout(Duration::from_secs(3), async {
            while child.try_wait().unwrap().is_none() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        drop(_lock);
        prepare(&root)?;
        Ok(())
    }
}
