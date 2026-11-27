//! Coarse, allowlisted facts only; exact host properties never enter a summary.
use serde::{Deserialize, Serialize};
use std::{process::Command, sync::OnceLock};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacClass {
    pub chip: Chip,
    pub memory_gb: MemoryClass,
    pub macos_major: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Chip {
    M1,
    #[serde(rename = "M1 Pro")]
    M1Pro,
    #[serde(rename = "M1 Max")]
    M1Max,
    #[serde(rename = "M1 Ultra")]
    M1Ultra,
    M2,
    #[serde(rename = "M2 Pro")]
    M2Pro,
    #[serde(rename = "M2 Max")]
    M2Max,
    #[serde(rename = "M2 Ultra")]
    M2Ultra,
    M3,
    #[serde(rename = "M3 Pro")]
    M3Pro,
    #[serde(rename = "M3 Max")]
    M3Max,
    #[serde(rename = "M3 Ultra")]
    M3Ultra,
    M4,
    #[serde(rename = "M4 Pro")]
    M4Pro,
    #[serde(rename = "M4 Max")]
    M4Max,
    #[serde(rename = "M4 Ultra")]
    M4Ultra,
    M5,
    #[serde(rename = "M5 Pro")]
    M5Pro,
    #[serde(rename = "M5 Max")]
    M5Max,
    #[serde(rename = "M5 Ultra")]
    M5Ultra,
    #[serde(rename = "other")]
    Other,
}
impl Chip {
    #[must_use]
    pub fn classify(brand: &str) -> Self {
        let name = brand.trim().strip_prefix("Apple ").unwrap_or(brand.trim());
        serde_json::from_value(serde_json::Value::String(name.to_owned())).unwrap_or(Self::Other)
    }
}
const MEMORY: [u16; 10] = [8, 16, 18, 24, 32, 36, 48, 64, 96, 128];
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct MemoryClass(u16);
impl TryFrom<u16> for MemoryClass {
    type Error = &'static str;
    fn try_from(value: u16) -> Result<Self, Self::Error> {
        if MEMORY.contains(&value) {
            Ok(Self(value))
        } else {
            Err("unknown memory class")
        }
    }
}
impl From<MemoryClass> for u16 {
    fn from(value: MemoryClass) -> Self {
        value.0
    }
}
impl MemoryClass {
    #[must_use]
    pub fn classify(bytes: u64) -> Self {
        let gb = bytes / (1024 * 1024 * 1024);
        Self(
            MEMORY
                .into_iter()
                .rev()
                .find(|v| u64::from(*v) <= gb)
                .unwrap_or(8),
        )
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHealth {
    pub vm_start_ms: Option<u64>,
    pub limen_failed: Option<bool>,
    pub vm_failed: Option<bool>,
    pub force_stopped: Option<bool>,
    pub memory_pressure_events: Option<u32>,
    pub out_of_memory_events: Option<u32>,
    pub shader_wait_us: Option<u64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResolutionClass {
    UpTo1080p,
    P1440,
    K4OrMore,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefreshClass {
    UpTo60,
    UpTo120,
    Over120,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowClass {
    Fullscreen,
    Windowed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerClass {
    Battery,
    PluggedIn,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conditions {
    pub resolution: Option<ResolutionClass>,
    pub refresh: Option<RefreshClass>,
    pub window: Option<WindowClass>,
    pub power: Option<PowerClass>,
    pub low_power_mode: Option<bool>,
    pub thermal_pressure: Option<bool>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingChanges {
    pub graphics: u32,
    pub compilation: u32,
    pub display: u32,
}

fn sysctl(name: &str) -> Option<String> {
    let result = Command::new("/usr/sbin/sysctl")
        .args(["-n", name])
        .output()
        .ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8_lossy(&result.stdout).trim().to_owned())
}
#[must_use]
pub fn mac_class() -> Option<MacClass> {
    static CLASS: OnceLock<Option<MacClass>> = OnceLock::new();
    CLASS
        .get_or_init(|| {
            let chip = Chip::classify(&sysctl("machdep.cpu.brand_string")?);
            let memory_gb = MemoryClass::classify(sysctl("hw.memsize")?.parse().ok()?);
            let major = sysctl("kern.osproductversion")?
                .split('.')
                .next()?
                .parse()
                .ok()?;
            Some(MacClass {
                chip,
                memory_gb,
                macos_major: major,
            })
        })
        .clone()
}

#[must_use]
pub fn conditions() -> Conditions {
    let mut result = Conditions::default();
    if let Ok(output) = Command::new("/usr/bin/pmset").args(["-g", "batt"]).output()
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        result.power = if text.contains("AC Power") {
            Some(PowerClass::PluggedIn)
        } else if text.contains("Battery Power") {
            Some(PowerClass::Battery)
        } else {
            None
        };
    }
    #[cfg(target_os = "macos")]
    {
        let info = objc2_foundation::NSProcessInfo::processInfo();
        result.low_power_mode = Some(info.isLowPowerModeEnabled());
        result.thermal_pressure =
            Some(info.thermalState() != objc2_foundation::NSProcessInfoThermalState::Nominal);
    }
    result
}

/// Read the coarse kernel pressure level directly, without spawning a sampler.
/// Unsupported kernels remain unknown; exact memory counters never leave here.
pub(crate) fn memory_pressure() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{c_char, c_int, c_void};
        unsafe extern "C" {
            fn sysctlbyname(
                name: *const c_char,
                old: *mut c_void,
                len: *mut usize,
                new: *mut c_void,
                newlen: usize,
            ) -> c_int;
        }
        let mut value = 0u32;
        let mut size = std::mem::size_of::<u32>();
        // SAFETY: a fixed kernel key, correctly sized writable scalar, no writes.
        let result = unsafe {
            sysctlbyname(
                c"kern.memorystatus_vm_pressure_level".as_ptr(),
                std::ptr::from_mut(&mut value).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if result == 0 && size == 4 {
            return Some(value > 1);
        }
    }
    None
}

#[allow(clippy::unnecessary_wraps)] // Non-macOS hosts must report unknown, never a false measurement.
pub(crate) fn thermal_pressure() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        Some(
            objc2_foundation::NSProcessInfo::processInfo().thermalState()
                != objc2_foundation::NSProcessInfoThermalState::Nominal,
        )
    }
    #[cfg(not(target_os = "macos"))]
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hardware_is_coarse_and_unknown_chips_never_escape() {
        assert_eq!(Chip::classify("Apple M5 Max"), Chip::M5Max);
        assert_eq!(Chip::classify("Apple Unreleased Serial ABC"), Chip::Other);
        assert_eq!(
            u16::from(MemoryClass::classify(31 * 1024 * 1024 * 1024)),
            24
        );
        assert_eq!(
            u16::from(MemoryClass::classify(512 * 1024 * 1024 * 1024)),
            128
        );
        assert!(serde_json::from_str::<MemoryClass>("31").is_err());
        assert!(serde_json::from_str::<Chip>("\"Apple M5 Max serial\"").is_err());
        assert!(serde_json::from_str::<Conditions>("{\"serial\":\"x\"}").is_err());
    }
}
