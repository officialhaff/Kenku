use serde::Serialize;

use cpal::traits::HostTrait;

#[derive(Debug, Clone, Serialize)]
pub struct DeviceInfo {
    pub name: String,
    pub is_default: bool,
    /// True for virtual devices (VB-Audio cable, Voicemeeter, ...), so the UI can
    /// offer them as "send the processed voice to another application".
    pub is_virtual: bool,
}

#[derive(Debug, Serialize)]
pub struct DeviceList {
    pub inputs: Vec<DeviceInfo>,
    pub outputs: Vec<DeviceInfo>,
}

/// Names that identify a virtual loopback device rather than real hardware.
const VIRTUAL_HINTS: [&str; 8] = [
    "vb-audio",
    "vb-cable",
    "virtual cable",
    "voicemeeter",
    "virtual audio",
    "cable output",
    "cable in",
    "soundid reference",
];

/// True when the endpoint name looks like a virtual (loopback) device.
pub fn is_virtual_device(name: &str) -> bool {
    let lower = name.to_lowercase();
    VIRTUAL_HINTS.iter().any(|hint| lower.contains(hint))
}

/// Enumerates input (capture) and output (playback) audio devices.
pub fn list_devices() -> DeviceList {
    let host = cpal::default_host();

    let default_input = host.default_input_device().map(|d| d.to_string());
    let default_output = host.default_output_device().map(|d| d.to_string());

    let inputs = host
        .input_devices()
        .map(|devices| {
            devices
                .map(|device| {
                    let name = device.to_string();
                    DeviceInfo {
                        is_default: Some(&name) == default_input.as_ref(),
                        is_virtual: is_virtual_device(&name),
                        name,
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let outputs = host
        .output_devices()
        .map(|devices| {
            devices
                .map(|device| {
                    let name = device.to_string();
                    DeviceInfo {
                        is_default: Some(&name) == default_output.as_ref(),
                        is_virtual: is_virtual_device(&name),
                        name,
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    DeviceList { inputs, outputs }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_virtual_devices() {
        assert!(is_virtual_device("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(is_virtual_device("Динамики (VB-Audio Virtual Cable)"));
        assert!(is_virtual_device("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(is_virtual_device("VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)"));
        assert!(!is_virtual_device("Динамики (3- USB Audio CODEC )"));
        assert!(!is_virtual_device("Realtek Digital Output (Realtek(R) Audio)"));
    }
}

