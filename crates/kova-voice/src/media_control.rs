//! A separate worker so a slow media player cannot hold up output restoration.
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::Backend;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::Backend;

impl crate::audio_control::Backend for Backend {
    fn mute(&mut self) -> bool {
        self.pause();
        // Restore consults the exact sessions that accepted Pause.
        true
    }
    fn restore(&mut self) {
        Backend::restore(self);
    }
}
