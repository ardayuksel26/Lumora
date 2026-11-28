//! Device enumeration and lookup by name.

use cpal::traits::{DeviceTrait, HostTrait};

#[derive(Debug, Clone, Default)]
pub struct AudioDevices {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub default_input: Option<String>,
    pub default_output: Option<String>,
}

pub(crate) fn device_name(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| d.to_string())
}

pub fn list_devices() -> AudioDevices {
    let host = cpal::default_host();
    let mut out = AudioDevices::default();
    if let Ok(devs) = host.input_devices() {
        out.inputs = devs.map(|d| device_name(&d)).collect();
    }
    if let Ok(devs) = host.output_devices() {
        out.outputs = devs.map(|d| device_name(&d)).collect();
    }
    out.default_input = host.default_input_device().map(|d| device_name(&d));
    out.default_output = host.default_output_device().map(|d| device_name(&d));
    out
}

/// `None` or an unknown name resolves to the system default (unknown names are logged).
pub(crate) fn find_input(name: Option<&str>) -> Option<cpal::Device> {
    let host = cpal::default_host();
    if let Some(n) = name {
        if let Ok(mut devs) = host.input_devices() {
            if let Some(d) = devs.find(|d| device_name(d) == n) {
                return Some(d);
            }
        }
        tracing::warn!("input device '{n}' not found, using default");
    }
    host.default_input_device()
}

pub(crate) fn find_output(name: Option<&str>) -> Option<cpal::Device> {
    let host = cpal::default_host();
    if let Some(n) = name {
        if let Ok(mut devs) = host.output_devices() {
            if let Some(d) = devs.find(|d| device_name(d) == n) {
                return Some(d);
            }
        }
        tracing::warn!("output device '{n}' not found, using default");
    }
    host.default_output_device()
}
