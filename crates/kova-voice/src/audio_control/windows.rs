//! Only control the default playback device. Keep its handle until restore
//! so switching outputs during capture cannot unmute a different device.
use windows::Win32::Media::Audio::{
    Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::Result;

pub(super) struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

pub(super) fn init_thread() -> ComGuard {
    let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if result.is_err() {
        tracing::warn!(
            hresult = result.0,
            "could not initialize COM for audio control"
        );
    }
    ComGuard(result.is_ok())
}

fn speakers() -> Result<IAudioEndpointVolume> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        // Match CPAL's default render endpoint and the native AEC reference.
        let output = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        output.Activate(CLSCTX_ALL, None)
    }
}

trait Output {
    fn muted(&self) -> Result<bool>;
    fn set_muted(&self, mute: bool) -> Result<()>;
}

impl Output for IAudioEndpointVolume {
    fn muted(&self) -> Result<bool> {
        unsafe { self.GetMute().map(|v| v.as_bool()) }
    }

    fn set_muted(&self, mute: bool) -> Result<()> {
        unsafe { self.SetMute(mute, std::ptr::null()) }
    }
}

#[derive(Default)]
pub(super) struct Backend {
    muted: Option<IAudioEndpointVolume>,
}

fn mute_output<T: Output>(output: T) -> Result<Option<T>> {
    if output.muted()? {
        return Ok(None);
    }
    output.set_muted(true)?;
    Ok(Some(output))
}

fn restore_output<T: Output>(owned: &mut Option<T>) {
    if let Some(output) = owned.take()
        && output.set_muted(false).is_err()
        && let Err(error) = output.set_muted(false)
    {
        tracing::warn!(%error, "could not restore the Windows playback device");
    }
}

impl super::Backend for Backend {
    fn mute(&mut self) -> bool {
        if self.muted.is_none() {
            match speakers().and_then(mute_output) {
                Ok(owned) => self.muted = owned,
                Err(error) => tracing::warn!(%error, "could not mute the Windows playback device"),
            }
        }
        self.muted.is_some()
    }

    fn restore(&mut self) {
        restore_output(&mut self.muted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct Fake(Rc<Cell<bool>>);

    impl Output for Fake {
        fn muted(&self) -> Result<bool> {
            Ok(self.0.get())
        }

        fn set_muted(&self, mute: bool) -> Result<()> {
            self.0.set(mute);
            Ok(())
        }
    }

    #[test]
    fn restores_only_the_original_output_and_preserves_existing_mute() {
        for initial in [false, true] {
            let original = Rc::new(Cell::new(initial));
            let mut owned = mute_output(Fake(original.clone())).unwrap();
            assert_eq!(owned.is_some(), !initial);
            assert!(original.get());
            restore_output(&mut owned);
            restore_output(&mut owned);
            assert_eq!(original.get(), initial);
        }
    }

    #[test]
    #[ignore = "requires a Windows playback device, read only"]
    fn read_default_playback_mute() {
        let _com = init_thread();
        speakers().unwrap().muted().unwrap();
    }
}
