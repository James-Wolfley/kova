//! Windows media backend using the Global System Media Transport Controls
//! session manager. Only sessions that are playing when [`Backend::pause`] is
//! called are paused, and only those exact session handles are played again if
//! they are still paused with the same media when [`Backend::restore`] runs.

use std::thread;
use std::time::{Duration, Instant};

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::{HRESULT, HSTRING};

const POLL_INTERVAL: Duration = Duration::from_millis(5);
const MANAGER_TIMEOUT: Duration = Duration::from_secs(2);
const METADATA_TIMEOUT: Duration = Duration::from_millis(750);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(1);
const PAUSE_BUDGET: Duration = Duration::from_millis(1400);
// Keep this below the audio control worker's shutdown wait.
const RESTORE_BUDGET: Duration = Duration::from_secs(3);
const MAX_SESSIONS: u32 = 64;

// AsyncStatus ABI values (Started, Completed, Canceled, Error). The async
// operation types are reached through Windows API return values, so this file
// does not need a direct windows-future dependency.
const ASYNC_STARTED: i32 = 0;
const ASYNC_COMPLETED: i32 = 1;
const ASYNC_CANCELED: i32 = 2;
const ASYNC_ERROR: i32 = 3;

const HRESULT_TIMEOUT: HRESULT = HRESULT(0x8007_05B4_u32 as i32);
const HRESULT_CANCELED: HRESULT = HRESULT(0x8007_04C7_u32 as i32);
const HRESULT_UNEXPECTED: HRESULT = HRESULT(0x8000_FFFF_u32 as i32);

macro_rules! wait_operation {
    ($operation:expr, $deadline:expr) => {{
        let operation = $operation;
        let deadline = $deadline;
        loop {
            match operation.Status() {
                Ok(status) if status.0 == ASYNC_COMPLETED => break operation.GetResults(),
                Ok(status) if status.0 == ASYNC_CANCELED => {
                    break Err(windows::core::Error::from_hresult(HRESULT_CANCELED));
                }
                Ok(status) if status.0 == ASYNC_ERROR => {
                    break match operation.ErrorCode() {
                        Ok(code) => Err(windows::core::Error::from_hresult(code)),
                        Err(error) => Err(error),
                    };
                }
                Ok(status) if status.0 == ASYNC_STARTED => {}
                Ok(_) => {
                    let _ = operation.Cancel();
                    break Err(windows::core::Error::new(
                        HRESULT_UNEXPECTED,
                        "unknown Windows media operation status",
                    ));
                }
                Err(error) => break Err(error),
            }

            let now = Instant::now();
            if now >= deadline {
                let _ = operation.Cancel();
                break Err(windows::core::Error::new(
                    HRESULT_TIMEOUT,
                    "timed out waiting for a Windows media operation",
                ));
            }
            thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(now)));
        }
    }};
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

#[derive(Default)]
pub(crate) struct Backend {
    paused: Vec<PausedSession>,
    apartment: Option<Apartment>,
    #[cfg(test)]
    only_title: Option<String>,
}

struct PausedSession {
    session: GlobalSystemMediaTransportControlsSession,
    identity: MediaIdentity,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct MediaIdentity {
    source_app_id: String,
    title: String,
    subtitle: String,
    artist: String,
    album_artist: String,
    album_title: String,
}

impl MediaIdentity {
    fn has_track_identity(&self) -> bool {
        !self.title.trim().is_empty()
    }

    /// Compares every identity field that was available when the session was
    /// paused. Fields that were unavailable then are ignored so later metadata
    /// enrichment does not prevent an otherwise matching resume.
    fn matches(&self, current: &MediaIdentity, current_metadata_available: bool) -> bool {
        if !self.source_app_id.is_empty() && self.source_app_id != current.source_app_id {
            return false;
        }
        if !self.has_track_identity() || !current_metadata_available {
            return false;
        }

        fn same_field(saved: &str, current: &str) -> bool {
            saved.is_empty() || saved == current
        }

        same_field(&self.title, &current.title)
            && same_field(&self.subtitle, &current.subtitle)
            && same_field(&self.artist, &current.artist)
            && same_field(&self.album_artist, &current.album_artist)
            && same_field(&self.album_title, &current.album_title)
    }
}

#[derive(Clone, Copy, Debug)]
struct PlaybackState {
    status: PlaybackStatus,
    pause_enabled: bool,
    play_enabled: bool,
}

fn can_pause(status: PlaybackStatus, pause_enabled: bool) -> bool {
    status == PlaybackStatus::Playing && pause_enabled
}

fn can_resume(
    status: PlaybackStatus,
    play_enabled: bool,
    saved: &MediaIdentity,
    current: &MediaIdentity,
    current_metadata_available: bool,
) -> bool {
    status == PlaybackStatus::Paused
        && play_enabled
        && saved.matches(current, current_metadata_available)
}

fn normalize(value: &HSTRING) -> String {
    value.to_string_lossy().trim().to_owned()
}

fn capture_identity(
    session: &GlobalSystemMediaTransportControlsSession,
    deadline: Instant,
) -> (MediaIdentity, bool) {
    let source_app_id = session
        .SourceAppUserModelId()
        .map(|value| normalize(&value))
        .unwrap_or_default();
    let mut identity = MediaIdentity {
        source_app_id,
        ..Default::default()
    };

    let operation = match session.TryGetMediaPropertiesAsync() {
        Ok(operation) => operation,
        Err(error) => {
            tracing::debug!(%error, "could not request Windows media metadata");
            return (identity, false);
        }
    };
    let properties = match wait_operation!(operation, deadline) {
        Ok(properties) => properties,
        Err(error) => {
            tracing::debug!(%error, "could not read Windows media metadata");
            return (identity, false);
        }
    };

    identity.title = properties
        .Title()
        .map(|value| normalize(&value))
        .unwrap_or_default();
    identity.subtitle = properties
        .Subtitle()
        .map(|value| normalize(&value))
        .unwrap_or_default();
    identity.artist = properties
        .Artist()
        .map(|value| normalize(&value))
        .unwrap_or_default();
    identity.album_artist = properties
        .AlbumArtist()
        .map(|value| normalize(&value))
        .unwrap_or_default();
    identity.album_title = properties
        .AlbumTitle()
        .map(|value| normalize(&value))
        .unwrap_or_default();
    (identity, true)
}

fn playback_state(
    session: &GlobalSystemMediaTransportControlsSession,
) -> windows::core::Result<PlaybackState> {
    let info = session.GetPlaybackInfo()?;
    let status = info.PlaybackStatus()?;
    let controls = info.Controls()?;
    let pause_enabled = controls.IsPauseEnabled().unwrap_or(false);
    let play_enabled = controls.IsPlayEnabled().unwrap_or(false);
    Ok(PlaybackState {
        status,
        pause_enabled,
        play_enabled,
    })
}

fn step_deadline(overall: Instant, limit: Duration) -> Option<Instant> {
    let now = Instant::now();
    if now >= overall {
        return None;
    }
    Some((now + limit).min(overall))
}

impl Backend {
    #[cfg(test)]
    fn with_only_title(title: &str) -> Self {
        Self {
            only_title: Some(title.to_owned()),
            ..Self::default()
        }
    }

    pub(super) fn pause(&mut self) {
        if self.apartment.is_none() {
            if let Err(error) = unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
                tracing::warn!(%error, "could not initialize Windows media controls");
                return;
            }
            self.apartment = Some(Apartment);
        }
        if !self.paused.is_empty() {
            return;
        }

        let overall = Instant::now() + PAUSE_BUDGET;
        let Some(manager_deadline) = step_deadline(overall, MANAGER_TIMEOUT) else {
            return;
        };
        let operation = match GlobalSystemMediaTransportControlsSessionManager::RequestAsync() {
            Ok(operation) => operation,
            Err(error) => {
                tracing::warn!(%error, "could not request Windows media session manager");
                return;
            }
        };
        let manager = match wait_operation!(operation, manager_deadline) {
            Ok(manager) => manager,
            Err(error) => {
                tracing::warn!(%error, "could not get Windows media session manager");
                return;
            }
        };
        let sessions = match manager.GetSessions() {
            Ok(sessions) => sessions,
            Err(error) => {
                tracing::warn!(%error, "could not enumerate Windows media sessions");
                return;
            }
        };
        let count = match sessions.Size() {
            Ok(count) => count,
            Err(error) => {
                tracing::warn!(%error, "could not count Windows media sessions");
                return;
            }
        };

        let mut paused = Vec::new();
        for index in 0..count.min(MAX_SESSIONS) {
            if Instant::now() >= overall {
                tracing::debug!("timed out before examining every Windows media session");
                break;
            }
            let session = match sessions.GetAt(index) {
                Ok(session) => session,
                Err(error) => {
                    tracing::debug!(%error, "could not read a Windows media session");
                    continue;
                }
            };

            match playback_state(&session) {
                Ok(state) if can_pause(state.status, state.pause_enabled) => {}
                Ok(state) => {
                    tracing::debug!(
                        status = ?state.status,
                        pause_enabled = state.pause_enabled,
                        "skipping Windows media session that is not playing and pauseable"
                    );
                    continue;
                }
                Err(error) => {
                    tracing::debug!(%error, "could not read Windows media playback state");
                    continue;
                }
            }

            let Some(metadata_deadline) = step_deadline(overall, METADATA_TIMEOUT) else {
                break;
            };
            let (identity, available) = capture_identity(&session, metadata_deadline);
            if !available || !identity.has_track_identity() {
                continue;
            }
            #[cfg(test)]
            if !matches_test_filter(&identity, self.only_title.as_deref()) {
                continue;
            }

            // Metadata retrieval can take time; confirm the session is still
            // playing immediately before asking it to pause.
            match playback_state(&session) {
                Ok(state) if can_pause(state.status, state.pause_enabled) => {}
                _ => continue,
            }

            let Some(pause_deadline) = step_deadline(overall, COMMAND_TIMEOUT) else {
                tracing::debug!("timed out before pausing Windows media");
                break;
            };
            let operation = match session.TryPauseAsync() {
                Ok(operation) => operation,
                Err(error) => {
                    tracing::debug!(%error, "Windows media session does not support pause");
                    continue;
                }
            };
            match wait_operation!(operation, pause_deadline) {
                Ok(true) => paused.push(PausedSession { session, identity }),
                Ok(false) => {
                    tracing::debug!("Windows media session declined the pause request");
                }
                Err(error) => {
                    tracing::debug!(%error, "could not pause Windows media session");
                }
            }
        }
        self.paused = paused;
    }

    pub(super) fn restore(&mut self) {
        let paused_sessions = std::mem::take(&mut self.paused);
        if paused_sessions.is_empty() {
            return;
        }

        let overall = Instant::now() + RESTORE_BUDGET;
        for paused in paused_sessions {
            if Instant::now() >= overall {
                tracing::debug!("timed out before restoring every Windows media session");
                continue;
            }

            match playback_state(&paused.session) {
                Ok(state) if state.status == PlaybackStatus::Paused => {}
                Ok(state) => {
                    tracing::debug!(
                        status = ?state.status,
                        "not resuming Windows media session that is no longer paused"
                    );
                    continue;
                }
                Err(error) => {
                    tracing::debug!(%error, "could not read paused Windows media state");
                    continue;
                }
            }

            let Some(metadata_deadline) = step_deadline(overall, METADATA_TIMEOUT) else {
                tracing::debug!("timed out before verifying Windows media identity");
                continue;
            };
            let (current, metadata_available) =
                capture_identity(&paused.session, metadata_deadline);
            if !paused.identity.matches(&current, metadata_available) {
                tracing::debug!("not resuming: Windows media session changed media");
                continue;
            }

            // The user may have played, paused, or changed media while metadata
            // was being read. Recheck immediately before calling TryPlayAsync.
            let state = match playback_state(&paused.session) {
                Ok(state) => state,
                Err(error) => {
                    tracing::debug!(%error, "could not recheck paused Windows media state");
                    continue;
                }
            };
            if !can_resume(
                state.status,
                state.play_enabled,
                &paused.identity,
                &current,
                metadata_available,
            ) {
                tracing::debug!("not resuming Windows media session after state change");
                continue;
            }

            let Some(play_deadline) = step_deadline(overall, COMMAND_TIMEOUT) else {
                tracing::debug!("timed out before resuming Windows media");
                continue;
            };
            let operation = match paused.session.TryPlayAsync() {
                Ok(operation) => operation,
                Err(error) => {
                    tracing::debug!(%error, "Windows media session does not support play");
                    continue;
                }
            };
            match wait_operation!(operation, play_deadline) {
                Ok(true) => tracing::debug!("resumed paused Windows media session"),
                Ok(false) => {
                    tracing::debug!("Windows media session declined the resume request");
                }
                Err(error) => {
                    tracing::debug!(%error, "could not resume Windows media session");
                }
            }
        }
    }
}

#[cfg(test)]
fn matches_test_filter(identity: &MediaIdentity, filter: Option<&str>) -> bool {
    match filter {
        Some(title) => identity.title == title,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song_identity() -> MediaIdentity {
        MediaIdentity {
            source_app_id: "Spotify.exe".into(),
            title: "Track".into(),
            subtitle: "Episode".into(),
            artist: "Artist".into(),
            album_artist: "Album Artist".into(),
            album_title: "Album".into(),
        }
    }

    #[test]
    fn identity_matches_same_media_and_rejects_changes() {
        let saved = song_identity();
        let current = song_identity();
        assert!(saved.matches(&current, true));
        assert!(!saved.matches(&current, false));

        let different_title = MediaIdentity {
            title: "Other Track".into(),
            ..current.clone()
        };
        assert!(!saved.matches(&different_title, true));

        let different_artist = MediaIdentity {
            artist: "Other Artist".into(),
            ..current.clone()
        };
        assert!(!saved.matches(&different_artist, true));

        let different_app = MediaIdentity {
            source_app_id: "OtherPlayer.exe".into(),
            ..current
        };
        assert!(!saved.matches(&different_app, true));
    }

    #[test]
    fn identity_ignores_fields_unavailable_when_paused() {
        let saved = MediaIdentity {
            title: "Episode".into(),
            ..Default::default()
        };
        let enriched = MediaIdentity {
            source_app_id: "Browser.exe".into(),
            title: "Episode".into(),
            artist: "Host".into(),
            album_title: "Series".into(),
            ..Default::default()
        };
        assert!(saved.matches(&enriched, true));
        assert!(!saved.matches(&enriched, false));

        let changed = MediaIdentity {
            title: "Next Episode".into(),
            ..enriched
        };
        assert!(!saved.matches(&changed, true));
    }

    #[test]
    fn app_identity_alone_cannot_identify_a_track() {
        let saved = MediaIdentity {
            source_app_id: "Music.exe".into(),
            ..Default::default()
        };
        let same = MediaIdentity {
            source_app_id: "Music.exe".into(),
            title: "Loaded Later".into(),
            ..Default::default()
        };
        assert!(!saved.matches(&same, true));

        let different = MediaIdentity {
            source_app_id: "Other.exe".into(),
            ..same
        };
        assert!(!saved.matches(&different, false));

        let unknown = MediaIdentity::default();
        assert!(!unknown.matches(&MediaIdentity::default(), false));
    }

    #[test]
    fn only_playing_pauseable_sessions_can_pause() {
        assert!(can_pause(PlaybackStatus::Playing, true));
        assert!(!can_pause(PlaybackStatus::Playing, false));
        for status in [
            PlaybackStatus::Closed,
            PlaybackStatus::Opened,
            PlaybackStatus::Changing,
            PlaybackStatus::Stopped,
            PlaybackStatus::Paused,
        ] {
            assert!(!can_pause(status, true));
        }
    }

    #[test]
    fn only_paused_resumable_same_media_can_resume() {
        let identity = song_identity();
        let changed = MediaIdentity {
            title: "Other Track".into(),
            ..identity.clone()
        };

        assert!(can_resume(
            PlaybackStatus::Paused,
            true,
            &identity,
            &identity,
            true
        ));
        assert!(!can_resume(
            PlaybackStatus::Playing,
            true,
            &identity,
            &identity,
            true
        ));
        assert!(!can_resume(
            PlaybackStatus::Paused,
            false,
            &identity,
            &identity,
            true
        ));
        assert!(!can_resume(
            PlaybackStatus::Paused,
            true,
            &identity,
            &changed,
            true
        ));
        assert!(!can_resume(
            PlaybackStatus::Paused,
            true,
            &identity,
            &identity,
            false
        ));
    }

    #[test]
    fn restore_without_paused_sessions_does_not_call_windows() {
        let mut backend = Backend::default();
        backend.restore();
        backend.restore();
    }

    #[test]
    fn test_filter_requires_an_exact_title() {
        let identity = MediaIdentity {
            title: "Kova isolated playback 040".into(),
            ..Default::default()
        };
        assert!(matches_test_filter(
            &identity,
            Some("Kova isolated playback 040")
        ));
        assert!(!matches_test_filter(
            &identity,
            Some("Kova isolated playback 04")
        ));
        assert!(!matches_test_filter(
            &identity,
            Some("Kova isolated playback 040 extra")
        ));
    }

    const LIVE_TRACK_TITLE: &str = "Kova isolated playback 040";

    #[test]
    #[ignore = "requires a disposable Windows player playing the exact track `Kova isolated playback 040`"]
    fn live_pause_and_restore_exact_track() {
        let mut backend = Backend::with_only_title(LIVE_TRACK_TITLE);
        backend.pause();

        assert_eq!(
            backend.paused.len(),
            1,
            "expected exactly one playing Windows media session titled {LIVE_TRACK_TITLE:?}; no controls were sent to other sessions"
        );
        let paused = &backend.paused[0];
        assert_eq!(paused.identity.title, LIVE_TRACK_TITLE);
        let session = paused.session.clone();

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match playback_state(&session) {
                Ok(state) if state.status == PlaybackStatus::Paused => break,
                Ok(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                Ok(state) => panic!("session did not pause; status was {:?}", state.status),
                Err(error) => panic!("could not read paused session state: {error}"),
            }
        }

        backend.restore();
        assert!(backend.paused.is_empty());

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match playback_state(&session) {
                Ok(state) if state.status == PlaybackStatus::Playing => break,
                Ok(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                Ok(state) => panic!("session did not resume; status was {:?}", state.status),
                Err(error) => panic!("could not read resumed session state: {error}"),
            }
        }
    }
}
