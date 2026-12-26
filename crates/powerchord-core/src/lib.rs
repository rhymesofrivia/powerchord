pub mod acer;
pub mod backend;
pub mod battery;
pub mod chord;
pub mod clock;
pub mod config;
pub mod cooling;
pub mod control;
pub mod cpu;
pub mod device;
pub mod diagnostics;
pub mod display;
pub mod fan;
pub mod gpu;
pub mod gpu_power;
mod gpu_usage;
pub mod linux;
pub mod mock;
pub mod nvml;
mod public_names;
pub mod sensors;
pub mod platform;
mod process;
pub mod telemetry;
#[cfg(test)]
mod testutil;

pub use acer::{normalize_hex6, AcerNitroExtension, GenericLaptopExtension, VendorExtension};
pub use backend::{CoreError, HardwareBackend};
pub use battery::{BatterySummary, BatteryUnit, ChargeLimitInfo, ChargeLimitKind};
pub use chord::{ChordId, ChordProfile, CpuEpp, DgpuPolicy, FanMode, PlatformProfile};
pub use clock::{Clock, SystemClock};
pub use config::{
    AutomationConfig, KeyboardConfig, PowerChordConfig, RgbEffect, ThemeId, UsbOffCharging,
};
pub use cooling::{restore_firmware_fans, FanControlState, FanControlStatus, FanRestoreOutcome};
pub use control::{
    control_id, ControlRange, ControlReport, ControlState, ControlStatus, ControlValue,
};
pub use cpu::{CpuPowerConstraint, CpuPowerDomain};
pub use device::{DeviceCapabilities, DeviceInfo};
pub use diagnostics::{DiagnosticsReport, FanInterfaceReport, GpuReport};
pub use display::{
    is_internal_panel_name, parse_hyprland_monitors_json, parse_kscreen_json,
    parse_sway_outputs_json, parse_xrandr_output, plan_hyprland_hz, plan_kscreen_hz,
    plan_sway_hz, plan_xrandr_hz, DisplayBackendKind, DisplayCommandPlan, DisplayManager,
    DisplayModeInfo, InternalPanelInfo,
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
