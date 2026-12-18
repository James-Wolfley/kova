use super::*;

const GIB: u64 = 1 << 30;

// Reserve room beyond the model weights for inference and the desktop.
const STANDARD: u64 = 3 * GIB;

fn fish_memory(quant: FishS2Quant) -> u64 {
    GIB * match quant {
        FishS2Quant::Q4KM => 5,
        FishS2Quant::Q5KM => 6,
        FishS2Quant::Q6K => 7,
        FishS2Quant::Q8_0 => 8,
    }
}

/// Builds without llama.cpp can still use the independent Fish sidecar.
/// It requests Vulkan device 0, so never borrow another adapter's capabilities.
pub(super) fn vulkan_device_zero(report: &str) -> Option<(String, u64)> {
    let (_, devices) = report.split_once("GPU0:")?;
    let device = devices.split("GPU1:").next()?;
    let field = |key: &str| {
        device.lines().find_map(|line| {
            let (k, v) = line.split_once('=')?;
            (k.trim() == key).then(|| v.trim())
        })
    };
    if field("deviceType")? != "PHYSICAL_DEVICE_TYPE_DISCRETE_GPU"
        || field("storageBuffer16BitAccess")? != "true"
        || !device
            .lines()
            .any(|l| l.contains("queueFlags") && l.contains("QUEUE_COMPUTE_BIT"))
    {
        return None;
    }
    let heaps = device.split("memoryTypes[").next()?;
    let bytes = heaps
        .split("memoryHeaps[")
        .skip(1)
        .filter_map(|heap| {
            if !heap.contains("MEMORY_HEAP_DEVICE_LOCAL_BIT") {
                return None;
            }
            heap.lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                if key.trim() != "size" {
                    return None;
                }
                value.split_whitespace().next()?.parse::<u64>().ok()
            })
        })
        .max()?;
    (bytes > 0).then_some((field("deviceName")?.into(), bytes))
}

#[derive(Clone, Copy)]
pub(super) struct Advice {
    vram: Option<u64>,
    kokoro: bool,
    orpheus: bool,
    fish: bool,
}

impl Advice {
    pub(super) fn for_state(state: &UiState) -> Self {
        Self {
            vram: state
                .panel
                .system
                .hardware
                .as_ref()
                .and_then(|hw| hw.gpu.as_ref())
                .map(|(_, size)| *size),
            kokoro: kova_voice::HAS_KOKORO,
            orpheus: kova_voice::HAS_ORPHEUS,
            fish: state.snapshot.native_engines.s2_installed,
        }
    }

    fn standard(self) -> bool {
        self.orpheus && self.vram >= Some(STANDARD)
    }

    fn best_fish(self) -> Option<FishS2Quant> {
        FishS2Quant::ALL
            .into_iter()
            .find(|&q| self.fish && self.vram >= Some(fish_memory(q)))
    }

    pub(super) fn label(self, backend: TtsBackendKind, quant: FishS2Quant) -> &'static str {
        match backend {
            TtsBackendKind::Kokoro if !self.kokoro => "Unavailable in this build",
            TtsBackendKind::Kokoro if !self.standard() => "Recommended CPU",
            TtsBackendKind::Kokoro => "CPU",
            TtsBackendKind::Orpheus if !self.orpheus => "Unavailable in this build",
            TtsBackendKind::Orpheus if self.standard() => "Recommended · Standard",
            TtsBackendKind::Orpheus => "Needs 3 GiB dedicated VRAM",
            TtsBackendKind::FishS2 if !self.fish => "Needs s2 runtime",
            TtsBackendKind::FishS2 if self.vram >= Some(fish_memory(quant)) => "High quality",
            TtsBackendKind::FishS2 => "Check Vulkan VRAM",
            TtsBackendKind::RemoteOpenAi => "",
        }
    }

    pub(super) fn summary(self) -> String {
        self.summary_for_platform(cfg!(windows))
    }

    fn summary_for_platform(self, windows: bool) -> String {
        let mut message = if self.standard() {
            "Suggested by VRAM: Orpheus.".to_owned()
        } else if self.kokoro {
            "Recommended: Kokoro on CPU.".to_owned()
        } else {
            "No standard local voice confirmed.".to_owned()
        };
        if let Some(q) = self.best_fish() {
            message.push_str(&format!(
                " High quality: Fish S2 {}.",
                q.as_str().to_uppercase()
            ));
        } else if !self.fish && self.vram >= Some(fish_memory(FishS2Quant::Q4KM)) {
            message.push_str(" Fish S2 requires the s2 runtime.");
        }
        if windows {
            message.push_str("\nGTX 10 or Radeon RX 6000+: Vulkan build. RTX 20: CUDA build with a compatible driver.");
        }
        if self.orpheus || self.fish {
            message.push_str(" Slower synthesis may buffer longer before playback.");
        }
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommendations_separate_windows_build_choice_from_playback_speed() {
        let mut advice = Advice {
            vram: None,
            kokoro: true,
            orpheus: true,
            fish: false,
        };
        for vram in [None, Some(3 * GIB), Some(24 * GIB)] {
            advice.vram = vram;
            let windows = advice.summary_for_platform(true);
            assert!(windows.contains("GTX 10 or Radeon RX 6000+: Vulkan build"));
            assert!(windows.contains("RTX 20: CUDA build with a compatible driver"));
            let linux = advice.summary_for_platform(false);
            assert!(!linux.contains("CUDA build"));
            for summary in [windows, linux] {
                assert!(summary.contains("may buffer longer"));
            }
        }
        advice.orpheus = false;
        assert!(!advice.summary_for_platform(true).contains("buffer"));
    }

    #[test]
    fn recommendations_require_runtime_and_headroom() {
        let mut advice = Advice {
            vram: None,
            kokoro: true,
            orpheus: true,
            fish: true,
        };
        for (bytes, standard, fish) in [
            (None, false, None),
            (Some(STANDARD - 1), false, None),
            (Some(STANDARD), true, None),
            (Some(5 * GIB - 1), true, None),
            (Some(5 * GIB), true, Some(FishS2Quant::Q4KM)),
            (Some(6 * GIB), true, Some(FishS2Quant::Q5KM)),
            (Some(7 * GIB), true, Some(FishS2Quant::Q6K)),
            (Some(8 * GIB), true, Some(FishS2Quant::Q8_0)),
        ] {
            advice.vram = bytes;
            assert_eq!(advice.standard(), standard);
            assert_eq!(advice.best_fish(), fish);
            assert_eq!(advice.summary().contains("Kokoro"), !standard);
        }
        advice.orpheus = false;
        advice.fish = false;
        assert!(!advice.standard());
        assert_eq!(advice.best_fish(), None);
        assert!(advice.summary().contains("Kokoro"));
        advice.kokoro = false;
        assert!(!advice.summary().contains("Recommended"));
    }

    #[test]
    fn recommendations_ignore_shared_memory_and_secondary_devices() {
        let report = "GPU0:
            deviceName = Test
            deviceType = PHYSICAL_DEVICE_TYPE_DISCRETE_GPU
            queueFlags = QUEUE_COMPUTE_BIT
            storageBuffer16BitAccess = true
            memoryHeaps[0]:
                size = 34359738368
            memoryHeaps[1]:
                size = 4294967296 (4 GiB)
                MEMORY_HEAP_DEVICE_LOCAL_BIT
            GPU1:
            memoryHeaps[0]:
                size = 17179869184
                MEMORY_HEAP_DEVICE_LOCAL_BIT";
        assert_eq!(vulkan_device_zero(report), Some(("Test".into(), 4 * GIB)));
        for invalid in ["INTEGRATED_GPU", "CPU", "VIRTUAL_GPU"] {
            assert!(vulkan_device_zero(&report.replace("DISCRETE_GPU", invalid)).is_none());
        }
        assert!(vulkan_device_zero(&report.replace("true", "false")).is_none());
        assert!(vulkan_device_zero(&report.replace("4294967296", "N/A")).is_none());
    }
}
