pub mod acer;
mod automation;
pub mod backend;
pub mod battery;
pub mod chord;
pub mod clock;
pub mod config;
pub mod config_store;
pub mod control;
pub mod cooling;
pub mod cpu;
pub mod device;
pub mod diagnostics;
mod directory;
pub mod display;
pub mod fan;
pub mod gpu;
mod gpu_ownership;
pub mod gpu_power;
mod gpu_usage;
pub mod linux;
pub mod mock;
pub mod nvml;
pub mod platform;
pub mod process;
mod public_names;
pub mod sensors;
pub mod telemetry;
#[cfg(test)]
mod testutil;
mod wifi;

pub use acer::{normalize_hex6, AcerNitroExtension, GenericLaptopExtension, VendorExtension};
pub use backend::{CoreError, HardwareBackend};
pub use battery::{BatterySummary, BatteryUnit, ChargeLimitInfo, ChargeLimitKind, ChargeLimitObservation};
pub use chord::{ChordId, ChordProfile, CpuEpp, DgpuPolicy, FanMode, PlatformProfile};
pub use clock::{Clock, SystemClock};
pub use config::{
    AutomationConfig, KeyboardConfig, PowerChordConfig, RgbEffect, ThemeId, UsbOffCharging,
};
pub use config_store::is_rgb_hex;
pub use cooling::{restore_firmware_fans, FanControlState, FanControlStatus, FanRestoreOutcome};
pub use control::{
    control_id, ControlRange, ControlReport, ControlState, ControlStatus, ControlValue,
};
pub use cpu::{CpuPowerConstraint, CpuPowerDomain};
pub use device::{DeviceCapabilities, DeviceInfo};
pub use diagnostics::{DiagnosticsReport, FanInterfaceReport, GpuReport};
pub use display::{
    is_internal_panel_name, DesktopSession, DisplayBackendKind, DisplayConfig, DisplayReport,
    DisplayReportSlot, DisplaySyncStatus, DisplayTelemetry, ObservedMode, SessionSync, SyncRequest,
};
pub use fan::{FanCommand, FanCurve, FanCurveState, FanPoint};
pub use gpu::{GpuConnector, GpuDevice, GpuRole};
pub use linux::LinuxStandardBackend;
pub use mock::{MockNitro16Backend, MAX_USER_TGP_W, MIN_USER_TGP_W};
pub use sensors::{
    SampleStatus, SensorClass, SensorQuantity, SensorReading, SensorSample, SensorTelemetry,
};
pub use telemetry::{
    DgpuPowerState, DgpuProcess, MockWorkload, SimScenarioState, SystemSnapshot, TelemetrySnapshot,
};
