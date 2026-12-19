use super::*;

const GIB: u64 = 1 << 30;

// Conservative total dedicated memory budgets, including inference buffers
// and desktop headroom. Shared system RAM is not a second VRAM heap.
const INPUT: u64 = 2 * GIB;
const OUTPUT: u64 = 4 * GIB;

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
    gpu_input: bool,
}

impl Advice {
    pub(super) fn for_state(state: &UiState) -> Self {
        let vram = state
                .panel
                .system
                .hardware
                .as_ref()
                .and_then(|hw| hw.gpu.as_ref())
                .map(|(_, size)| *size);
        Self::new(vram, cfg!(all(target_os = "linux", feature = "native-voice")))
    }

    pub(super) fn new(vram: Option<u64>, gpu_input: bool) -> Self {
        Self {
            vram,
            gpu_input,
            kokoro: kova_voice::HAS_KOKORO,
            orpheus: kova_voice::HAS_ORPHEUS,
        }
    }

    pub(super) fn input(self) -> SttModel {
        if self.gpu_input && self.vram >= Some(INPUT) {
            SttModel::ParakeetUnified
        } else {
            SttModel::Sherpa
        }
    }

    pub(super) fn output(self) -> TtsBackendKind {
        let reserve = if self.input() == SttModel::Sherpa { 0 } else { INPUT };
        if self.orpheus && self.vram >= Some(OUTPUT + reserve) {
            TtsBackendKind::Orpheus
        } else {
            TtsBackendKind::Kokoro
        }
    }

    pub(super) fn label(self, backend: TtsBackendKind) -> &'static str {
        match backend {
            TtsBackendKind::Kokoro if !self.kokoro => "Unavailable in this build",
            TtsBackendKind::Kokoro if self.output() == backend => "Recommended · Fast replies",
            TtsBackendKind::Kokoro => "Fast replies",
            TtsBackendKind::Orpheus if !self.orpheus => "Unavailable in this build",
            TtsBackendKind::Orpheus if self.output() == backend => "Recommended · Expressive",
            TtsBackendKind::Orpheus => "May be slow",
            TtsBackendKind::RemoteOpenAi => "",
        }
    }

    pub(super) fn summary(self) -> String {
        let memory = match self.vram {
            Some(bytes) => format!("{:.1} GiB dedicated GPU memory", bytes as f64 / GIB as f64),
            None => "No dedicated Vulkan GPU detected".into(),
        };
        if !self.orpheus && !self.kokoro {
            return format!("{memory}. Local voices are unavailable in this build.");
        }
        format!("{memory}. Recommended: {} for input and {} for replies.",
            self.input().label(), self.output().short_label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommendations_budget_for_both_models() {
        use SttModel::{ParakeetUnified, Sherpa};
        use TtsBackendKind::{Kokoro, Orpheus};
        for (bytes, native, input, output) in [
            (None, true, Sherpa, Kokoro),
            (Some(INPUT - 1), true, Sherpa, Kokoro),
            (Some(INPUT), true, ParakeetUnified, Kokoro),
            (Some(6 * GIB - 1), true, ParakeetUnified, Kokoro),
            (Some(6 * GIB), true, ParakeetUnified, Orpheus),
            (Some(4 * GIB), false, Sherpa, Orpheus),
        ] {
            let advice = Advice { kokoro: true, orpheus: true, ..Advice::new(bytes, native) };
            assert_eq!((advice.input(), advice.output()), (input, output));
            assert!(advice.label(output).starts_with("Recommended"));
            assert_eq!(Advice { orpheus: false, ..advice }.output(), Kokoro);
        }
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
        for invalid in ["INTEGRATED_GPU", "Fast replies", "VIRTUAL_GPU"] {
            assert!(vulkan_device_zero(&report.replace("DISCRETE_GPU", invalid)).is_none());
        }
        assert!(vulkan_device_zero(&report.replace("true", "false")).is_none());
        assert!(vulkan_device_zero(&report.replace("4294967296", "N/A")).is_none());
    }
}
