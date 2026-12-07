//! What the audio back-end knows about the microphones, speakers and virtual
//! cables on this PC.
//!
//! The list is built from `cpal` (WASAPI on Windows), so it is exactly the set of
//! endpoints the engine can open: offering a device the pipeline would then fail
//! on would only produce an error message. On top of the name every entry carries
//! what actually answers the usual questions - how many channels the endpoint has
//! (a mono microphone behind a stereo endpoint is the classic "my voice is only
//! in the left ear" case), the rate and sample format Windows mixes that endpoint
//! at, and which driver/connection it belongs to.
//!
//! Two things cannot be seen from here and are worth knowing:
//!
//! * WASAPI only enumerates endpoints that are **enabled and plugged in**; a
//!   disabled or unplugged interface is simply not in the list. Everything else
//!   Windows has ever seen lives in the registry - `scripts/audio-endpoints.ps1`
//!   prints it, states and channel counts included.
//! * The channel count is the *endpoint's*, not the number of inputs behind it. An
//!   interface that sends input 1 into the left channel of a stereo pair reports
//!   2 channels with one of them silent - that is what `InputChannelMode` in
//!   `engine.rs` is for.

use cpal::traits::{DeviceTrait, HostTrait};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct DeviceInfo {
    pub name: String,
    pub is_default: bool,
    /// True for virtual devices (VB-Audio cable, Voicemeeter, ...), so the UI can
    /// offer them as "send the processed voice to another application".
    pub is_virtual: bool,
    /// Stable endpoint id (`{0.0.1.00000000}.{guid}` on WASAPI). The name can be
    /// renamed in the Windows sound settings, the id cannot, so this is what a
    /// saved choice can be matched against when the name changes.
    pub id: String,
    /// Channels of the format Windows mixes this endpoint at (`0` when the
    /// back-end could not describe it).
    pub channels: u16,
    /// Sample rate Windows mixes at, i.e. what the engine will capture from it.
    pub sample_rate: u32,
    /// Sample format of that mix (`f32`, `i16`, ...).
    pub sample_format: String,
    /// The endpoint's adapter/driver (`Audient iD14`, `VB-Audio Virtual Cable`),
    /// taken from the Windows property store.
    pub driver: Option<String>,
    /// `USB`, `Built-In`, `Virtual`, ... - tells an interface from a webcam.
    pub interface: String,
    /// `Microphone`, `Speaker`, `Headset`, ... from the endpoint's form factor.
    pub device_type: String,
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
                .map(|device| info(&device, &default_input, device.default_input_config().ok()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let outputs = host
        .output_devices()
        .map(|devices| {
            devices
                .map(|device| {
                    let config = device.default_output_config().ok();
                    info(&device, &default_output, config)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    DeviceList { inputs, outputs }
}

/// One entry of the list.
///
/// The format is the endpoint's *default* configuration (`GetMixFormat`), not the
/// result of `supported_*_configs()`: in shared mode the mix format is the only
/// channel count WASAPI accepts anyway, while probing the supported list costs one
/// `IsFormatSupported` call per sample rate and format - roughly fifty COM calls
/// per endpoint, a visible pause behind a button labelled "reload the device
/// list".
fn info(
    device: &cpal::Device,
    default: &Option<String>,
    config: Option<cpal::SupportedStreamConfig>,
) -> DeviceInfo {
    let name = device.to_string();
    // The description is what carries the driver and the connection type. It is
    // missing for a device that just disappeared, so everything it feeds is
    // optional.
    let description = device.description().ok();

    DeviceInfo {
        id: device
            .id()
            .map(|id| id.to_string())
            .unwrap_or_else(|_| String::new()),
        is_default: default.as_deref() == Some(name.as_str()),
        is_virtual: is_virtual_device(&name),
        channels: config.as_ref().map(|c| c.channels()).unwrap_or(0),
        sample_rate: config.as_ref().map(|c| c.sample_rate()).unwrap_or(0),
        sample_format: config
            .as_ref()
            .map(|c| format!("{:?}", c.sample_format()).to_lowercase())
            .unwrap_or_default(),
        driver: description
            .as_ref()
            .and_then(|d| d.driver())
            .map(|driver| driver.to_string()),
        interface: description
            .as_ref()
            .map(|d| d.interface_type().to_string())
            .unwrap_or_default(),
        device_type: description
            .as_ref()
            .map(|d| d.device_type().to_string())
            .unwrap_or_default(),
        name,
    }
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

    /// Enumeration must not panic and must only claim a format it really got: the
    /// UI draws the mono/stereo picker from `channels` and the tooltip from
    /// `sample_rate`, so a half-filled entry would be a lie.
    #[test]
    fn enumerated_devices_report_a_complete_format() {
        let list = list_devices();
        eprintln!(
            "inputs: {:?}",
            list.inputs
                .iter()
                .map(|d| (&d.name, d.channels, d.sample_rate))
                .collect::<Vec<_>>()
        );
        eprintln!(
            "outputs: {:?}",
            list.outputs
                .iter()
                .map(|d| (&d.name, d.channels, d.sample_rate))
                .collect::<Vec<_>>()
        );

        for device in list.inputs.iter().chain(list.outputs.iter()) {
            if device.channels == 0 {
                // The back-end refused to describe it: nothing may be shown.
                assert_eq!(device.sample_rate, 0, "{}: rate without channels", device.name);
                assert!(
                    device.sample_format.is_empty(),
                    "{}: format without channels",
                    device.name
                );
                continue;
            }
            assert!(
                device.sample_rate >= 8_000,
                "{}: {} Hz",
                device.name,
                device.sample_rate
            );
            assert!(
                !device.sample_format.is_empty(),
                "{}: no sample format",
                device.name
            );
        }
    }
}

