use kova_core::{RuntimeSnapshot, VoicePhase};

pub fn illumination(phase: VoicePhase, frame: u8) -> (f32, f32) {
    let t = frame as f32 / 16.;
    let intensity = match phase {
        VoicePhase::Listening | VoicePhase::Capturing => {
            0.72 + 0.28 * (t * std::f32::consts::TAU).cos()
        }
        VoicePhase::Speaking => 0.76 + 0.24 * (t * std::f32::consts::TAU * 3.).cos(),
        _ => 1.,
    };
    let offset = if phase == VoicePhase::Thinking {
        t
    } else {
        0.5
    };
    (intensity, offset)
}
pub fn indicator(snap: &RuntimeSnapshot) -> VoicePhase {
    if snap.muted {
        VoicePhase::Muted
    } else if !snap.health.brain.ok {
        VoicePhase::Error
    } else {
        snap.phase
    }
}

#[cfg(unix)]
#[path = "tray_linux.rs"]
mod linux;
#[cfg(unix)]
pub use linux::spawn_tray;
