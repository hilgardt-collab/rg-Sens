//! CPU data source implementation

use rg_sens_core::{
    DataSource, FieldMetadata, FieldPurpose, FieldType, SourceConfig, SourceMetadata,
};
use rg_sens_types::source_configs::{CoreSelection, CpuField, CpuSourceConfig, FrequencyUnit, TemperatureUnit};
use anyhow::Result;
use once_cell::sync::Lazy;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use sysinfo::{CpuRefreshKind, RefreshKind, System};

use super::shared_sensors;

/// Shared sysinfo::System instance for all CpuSource instances.
/// This significantly reduces memory usage when multiple CPU sources exist
/// (e.g., in combo panels with multiple CPU data slots).
/// Each System instance can use 50-100MB of memory, so sharing is crucial.
static SHARED_CPU_SYSTEM: Lazy<Mutex<System>> = Lazy::new(|| {
    log::info!("Creating shared CPU sysinfo::System instance");
    Mutex::new(System::new_with_specifics(
        RefreshKind::new().with_cpu(CpuRefreshKind::everything()),
    ))
});

/// Information about a discovered CPU temperature sensor
#[derive(Debug, Clone)]
pub struct CpuSensor {
    pub index: usize,
    pub label: String,
}

/// Cached CPU hardware information (discovered once on first access)
struct CpuHardwareInfo {
    sensors: Vec<CpuSensor>,
    core_count: usize,
    /// Pre-computed per-core usage key names (avoids format! allocation in hot path)
    core_usage_keys: Vec<String>,
    /// Per-core frequency key names (`core3_freq`), in the configured unit
    core_freq_keys: Vec<String>,
    /// Per-core level key names (`core3_level`): usage, or frequency when the
    /// source's field is Frequency. The CSS core bars widget reads these,
    /// scaled by `core_max`.
    core_level_keys: Vec<String>,
    /// The highest frequency any core is rated for (cpufreq
    /// `cpuinfo_max_freq`), in MHz; `None` where cpufreq is absent
    max_freq_mhz: Option<f64>,
    /// Pre-computed per-core field metadata (avoids format! allocation in fields())
    core_field_metadata: Vec<FieldMetadata>,
    /// The processor's brand string, tidied ("AMD Ryzen 9 7950X"); empty if unknown
    model: String,
    /// The maker: "amd", "intel", "arm" or "" (from the vendor id)
    vendor: String,
}

/// The brand string without its boilerplate ("16-Core Processor", "(R)",
/// "CPU @ 3.60GHz"), so it fits a label.
fn tidy_cpu_model(brand: &str) -> String {
    let mut s = brand
        .replace("(R)", "")
        .replace("(TM)", "")
        .replace("(tm)", "");
    for cut in [" CPU @", " @ ", " with Radeon", " w/ Radeon"] {
        if let Some(i) = s.find(cut) {
            s.truncate(i);
        }
    }
    let words: Vec<&str> = s
        .split_whitespace()
        .filter(|w| !w.ends_with("-Core") && *w != "Processor" && *w != "CPU")
        .collect();
    words.join(" ")
}

/// The maker from the vendor id or, failing that, the brand.
fn cpu_vendor(vendor_id: &str, brand: &str) -> String {
    let both = format!("{vendor_id} {brand}").to_lowercase();
    if both.contains("authenticamd") || both.contains("amd") {
        "amd".into()
    } else if both.contains("genuineintel") || both.contains("intel") {
        "intel".into()
    } else if both.contains("arm") || both.contains("apple") || both.contains("qualcomm") {
        "arm".into()
    } else {
        String::new()
    }
}

/// The highest rated frequency of any core in MHz, from cpufreq's
/// `cpuinfo_max_freq` (kHz). Read once, at discovery.
fn read_max_freq_mhz(core_count: usize) -> Option<f64> {
    (0..core_count.max(1))
        .filter_map(|i| {
            std::fs::read_to_string(format!(
                "/sys/devices/system/cpu/cpu{i}/cpufreq/cpuinfo_max_freq"
            ))
            .ok()?
            .trim()
            .parse::<f64>()
            .ok()
        })
        .filter(|khz| *khz > 0.0)
        .reduce(f64::max)
        .map(|khz| khz / 1000.0)
}

/// Global cache for CPU hardware info (discovered once at startup)
static CPU_HARDWARE_INFO: Lazy<CpuHardwareInfo> = Lazy::new(|| {
    log::warn!("=== Discovering CPU hardware (one-time initialization) ===");

    // Get sensor info from shared components (already initialized)
    let all_temps = shared_sensors::get_refreshed_temperatures();
    let sensors = discover_cpu_sensors_from_list(&all_temps);

    // Create temporary system to get core count
    let system =
        System::new_with_specifics(RefreshKind::new().with_cpu(CpuRefreshKind::everything()));
    let core_count = system.cpus().len();
    let (model, vendor) = system
        .cpus()
        .first()
        .map(|c| {
            (
                tidy_cpu_model(c.brand()),
                cpu_vendor(c.vendor_id(), c.brand()),
            )
        })
        .unwrap_or_default();

    // Pre-compute per-core usage key names to avoid format! allocation in hot path
    let core_usage_keys: Vec<String> = (0..core_count)
        .map(|i| format!("core{}_usage", i))
        .collect();

    let core_freq_keys: Vec<String> = (0..core_count)
        .map(|i| format!("core{}_freq", i))
        .collect();
    let core_level_keys: Vec<String> = (0..core_count)
        .map(|i| format!("core{}_level", i))
        .collect();

    // Pre-compute per-core field metadata to avoid format! allocation in fields()
    let mut core_field_metadata: Vec<FieldMetadata> = (0..core_count)
        .map(|i| {
            FieldMetadata::new(
                format!("core{}_usage", i),
                format!("Core {} Usage", i),
                format!("CPU core {} usage percentage", i),
                FieldType::Percentage,
                FieldPurpose::Value,
            )
        })
        .collect();
    core_field_metadata.extend((0..core_count).map(|i| {
        FieldMetadata::new(
            format!("core{}_freq", i),
            format!("Core {} Frequency", i),
            format!("CPU core {} frequency", i),
            FieldType::Numerical,
            FieldPurpose::Value,
        )
    }));
    let max_freq_mhz = read_max_freq_mhz(core_count);

    log::warn!(
        "CPU hardware discovery complete: {} sensors, {} cores",
        sensors.len(),
        core_count
    );

    CpuHardwareInfo {
        sensors,
        core_count,
        core_usage_keys,
        core_freq_keys,
        core_level_keys,
        max_freq_mhz,
        core_field_metadata,
        model,
        vendor,
    }
});

/// Discover all CPU temperature sensors from a list of (label, temperature) pairs
fn discover_cpu_sensors_from_list(temps: &[(String, f32)]) -> Vec<CpuSensor> {
    let mut sensors = Vec::new();
    let mut index = 0;

    // Log all available components for debugging
    log::info!("Discovering CPU temperature sensors...");
    log::info!("Total components found: {}", temps.len());

    for (label, temp) in temps {
        log::info!("  Component: {} = {}°C", label, temp);
    }

    // Collect all CPU-related sensors (don't exclude based on priority)
    for (label, _temp) in temps {
        let label_lower = label.to_lowercase();

        // Match AMD Ryzen sensors: Tctl, Tccd1, Tccd2, etc.
        // Match Intel sensors: Package, Core
        // Match generic: CPU
        if label_lower.contains("cpu")
            || label_lower.contains("package")
            || label_lower.contains("tctl")
            || label_lower.contains("tccd")
            || label_lower.contains("tdie")
            || label_lower.contains("core")
            || label_lower.starts_with("k10temp")
        {
            sensors.push(CpuSensor {
                index,
                label: label.clone(),
            });
            log::info!("  Added sensor {}: {}", index, label);
            index += 1;
        }
    }

    log::info!("Total CPU sensors discovered: {}", sensors.len());
    sensors
}

/// CPU data source
///
/// Provides comprehensive CPU information including usage, temperature, frequency,
/// and per-core statistics using sysinfo crate.
///
/// Uses a shared sysinfo::System instance (SHARED_CPU_SYSTEM) to reduce memory usage
/// when multiple CpuSource instances exist (e.g., in combo panels).
pub struct CpuSource {
    metadata: SourceMetadata,
    // Note: No local System field - we use SHARED_CPU_SYSTEM instead
    // This saves ~50-100MB per instance when multiple CPU sources exist
    global_usage: f32,
    per_core_usage: Vec<f32>,
    /// Each core's frequency in MHz
    per_core_freq: Vec<f64>,
    /// The highest core frequency seen, the bars' scale where cpufreq gives
    /// no rated maximum
    seen_freq_max: f64,
    cpu_sensors: Vec<CpuSensor>,
    cpu_temperature: Option<f32>,
    cpu_frequency: f64,
    config: CpuSourceConfig,
    detected_min: Option<f64>,
    detected_max: Option<f64>,
    update_count: usize,

    /// Cached output values - updated in update(), returned by reference in values_ref()
    values: HashMap<String, Value>,
}

impl CpuSource {
    pub fn new() -> Self {
        let metadata = SourceMetadata {
            id: "cpu".to_string(),
            name: "CPU Information".to_string(),
            description: "Comprehensive CPU metrics including usage, temperature, and frequency"
                .to_string(),
            available_keys: vec![
                "caption".to_string(),
                "usage".to_string(),
                "unit".to_string(),
                "temperature".to_string(),
                "temp_unit".to_string(),
                "frequency".to_string(),
                "freq_unit".to_string(),
            ],
            default_interval: Duration::from_millis(1000),
        };

        // Use cached sensor list from global hardware info
        // Note: Temperature readings use shared_sensors module, not a local Components instance
        // Note: We use SHARED_CPU_SYSTEM instead of a local System to save memory
        let cpu_sensors = CPU_HARDWARE_INFO.sensors.clone();

        Self {
            metadata,
            global_usage: 0.0,
            per_core_usage: Vec::new(),
            per_core_freq: Vec::new(),
            seen_freq_max: 0.0,
            cpu_sensors,
            cpu_temperature: None,
            cpu_frequency: 0.0,
            config: CpuSourceConfig::default(),
            detected_min: None,
            detected_max: None,
            update_count: 0,
            values: HashMap::with_capacity(48), // More capacity for per-core fields
        }
    }

    /// Get list of available CPU temperature sensors from cache (no instance needed)
    pub fn get_cached_sensors() -> &'static [CpuSensor] {
        &CPU_HARDWARE_INFO.sensors
    }

    /// Get CPU core count from cache (no instance needed)
    pub fn get_cached_core_count() -> usize {
        CPU_HARDWARE_INFO.core_count
    }

    /// Get list of available CPU temperature sensors
    pub fn get_available_sensors(&self) -> &[CpuSensor] {
        &self.cpu_sensors
    }

    /// Get number of CPU cores (from cached hardware info)
    pub fn get_core_count(&self) -> usize {
        CPU_HARDWARE_INFO.core_count
    }

    /// Set configuration for this CPU source
    ///
    /// This determines which data field to expose (temperature/usage/frequency),
    /// temperature units, and which core to monitor.
    pub fn set_config(&mut self, config: CpuSourceConfig) {
        self.config = config;

        // Reset auto-detection when config changes
        self.update_count = 0;
        self.detected_min = None;
        self.detected_max = None;
    }

    /// Get current configuration
    pub fn get_config(&self) -> &CpuSourceConfig {
        &self.config
    }

    /// Convert temperature from Celsius to the configured unit
    fn convert_temperature(&self, celsius: f32) -> f32 {
        match self.config.temp_unit {
            TemperatureUnit::Celsius => celsius,
            TemperatureUnit::Fahrenheit => celsius * 9.0 / 5.0 + 32.0,
            TemperatureUnit::Kelvin => celsius + 273.15,
        }
    }

    /// Get temperature unit string
    fn get_temperature_unit_string(&self) -> &str {
        match self.config.temp_unit {
            TemperatureUnit::Celsius => "°C",
            TemperatureUnit::Fahrenheit => "°F",
            TemperatureUnit::Kelvin => "K",
        }
    }

    /// Convert frequency from MHz to the configured unit
    fn convert_frequency(&self, mhz: f64) -> f64 {
        match self.config.freq_unit {
            FrequencyUnit::MHz => mhz,
            FrequencyUnit::GHz => mhz / 1000.0,
        }
    }

    /// Get frequency unit string
    fn get_frequency_unit_string(&self) -> &str {
        match self.config.freq_unit {
            FrequencyUnit::MHz => "MHz",
            FrequencyUnit::GHz => "GHz",
        }
    }

    /// Generate automatic caption based on configuration
    fn generate_auto_caption(&self) -> String {
        // Core prefix
        let core_prefix = match &self.config.core_selection {
            CoreSelection::Overall => String::new(),
            CoreSelection::Core(idx) => format!("Core {} ", idx),
        };

        // Field type
        let field_type = match self.config.field {
            CpuField::Usage => "CPU",
            CpuField::Temperature => "Temp",
            CpuField::Frequency => "Freq",
        };

        format!("{}{}", core_prefix, field_type)
    }

    /// Find CPU temperature from shared sensors using configured sensor index
    fn find_cpu_temperature(&self) -> Option<f32> {
        // If no sensors discovered, return None
        if self.cpu_sensors.is_empty() {
            log::warn!("No CPU sensors discovered, cannot read temperature");
            return None;
        }

        // Get the sensor label for the configured index (borrow instead of clone)
        let sensor_index = self.config.sensor_index;
        let target_label: &str = if let Some(sensor) = self.cpu_sensors.get(sensor_index) {
            &sensor.label
        } else if let Some(first_sensor) = self.cpu_sensors.first() {
            // If configured index is out of bounds, use first sensor
            log::warn!(
                "Sensor index {} out of bounds (max: {}), using first sensor",
                sensor_index,
                self.cpu_sensors.len().saturating_sub(1)
            );
            &first_sensor.label
        } else {
            // No sensors available at all (should be caught by earlier check, but be defensive)
            log::error!(
                "No CPU temperature sensors available after check - this should not happen"
            );
            return None;
        };

        log::debug!("Looking for temperature sensor: {}", target_label);

        // Use shared sensors to get the temperature
        shared_sensors::get_temperature_by_label(target_label)
    }
}

impl Default for CpuSource {
    fn default() -> Self {
        Self::new()
    }
}

impl DataSource for CpuSource {
    fn metadata(&self) -> &SourceMetadata {
        &self.metadata
    }

    fn fields(&self) -> Vec<FieldMetadata> {
        let mut fields = vec![
            FieldMetadata::new(
                "caption",
                "Caption",
                "Label identifying this as CPU data",
                FieldType::Text,
                FieldPurpose::Caption,
            ),
            FieldMetadata::new(
                "value",
                "Value (Configured)",
                "The configured value (temperature/usage/frequency based on Data Source settings)",
                FieldType::Numerical,
                FieldPurpose::Value,
            ),
            FieldMetadata::new(
                "unit",
                "Unit",
                "Unit of measurement for the configured value",
                FieldType::Text,
                FieldPurpose::Unit,
            ),
            FieldMetadata::new(
                "usage",
                "Usage (Always)",
                "Overall CPU usage percentage",
                FieldType::Percentage,
                FieldPurpose::Value,
            ),
            FieldMetadata::new(
                "temperature",
                "Temperature",
                "CPU temperature",
                FieldType::Numerical,
                FieldPurpose::Value,
            ),
            FieldMetadata::new(
                "temp_unit",
                "Temperature Unit",
                "Unit of measurement for temperature",
                FieldType::Text,
                FieldPurpose::Unit,
            ),
            FieldMetadata::new(
                "frequency",
                "Frequency",
                "CPU frequency",
                FieldType::Numerical,
                FieldPurpose::Value,
            ),
            FieldMetadata::new(
                "freq_unit",
                "Frequency Unit",
                "Unit of measurement for frequency",
                FieldType::Text,
                FieldPurpose::Unit,
            ),
            FieldMetadata::new(
                "model",
                "Model",
                "The processor's model, e.g. \"AMD Ryzen 9 7950X\"",
                FieldType::Text,
                FieldPurpose::Other,
            ),
            FieldMetadata::new(
                "vendor",
                "Vendor",
                "The processor's maker: amd, intel or arm (empty if unknown)",
                FieldType::Text,
                FieldPurpose::Other,
            ),
        ];

        // Add per-core usage fields from cached metadata (avoids format! allocations)
        fields.extend(CPU_HARDWARE_INFO.core_field_metadata.iter().cloned());

        fields
    }

    fn update(&mut self) -> Result<()> {
        // Use shared System instance to reduce memory usage
        let mut system = SHARED_CPU_SYSTEM
            .lock()
            .map_err(|e| anyhow::anyhow!("CPU system mutex poisoned: {}", e))?;

        // Refresh CPU information
        system.refresh_cpu_all();

        // Update global CPU usage
        self.global_usage = system.global_cpu_usage();

        // Update per-core usage
        self.per_core_usage.clear();
        self.per_core_freq.clear();
        for cpu in system.cpus() {
            self.per_core_usage.push(cpu.cpu_usage());
            let mhz = cpu.frequency() as f64;
            self.per_core_freq.push(mhz);
            self.seen_freq_max = self.seen_freq_max.max(mhz);
        }

        // Get CPU frequency (from first CPU)
        if let Some(cpu) = system.cpus().first() {
            self.cpu_frequency = cpu.frequency() as f64;
        }

        // Drop the lock before doing temperature lookup (which doesn't need System)
        drop(system);

        // Get temperature from shared sensors (they handle refresh internally)
        self.cpu_temperature = self.find_cpu_temperature();

        log::debug!(
            "CPU update complete - cores: {}, temp: {:?}, freq: {}",
            self.per_core_usage.len(),
            self.cpu_temperature,
            self.cpu_frequency
        );

        // Auto-detect limits if enabled (track for first 10 updates)
        if self.config.auto_detect_limits && self.update_count < 10 {
            self.update_count += 1;

            // Get the current value based on configuration
            let current_value: Option<f64> = match self.config.field {
                CpuField::Usage => {
                    let usage = match &self.config.core_selection {
                        CoreSelection::Overall => self.global_usage,
                        CoreSelection::Core(core_idx) => {
                            self.per_core_usage.get(*core_idx).copied().unwrap_or(0.0)
                        }
                    };
                    Some(usage as f64)
                }
                CpuField::Temperature => self
                    .cpu_temperature
                    .map(|t| self.convert_temperature(t) as f64),
                CpuField::Frequency => Some(self.convert_frequency(self.cpu_frequency)),
            };

            // Update detected min/max
            if let Some(value) = current_value {
                self.detected_min = Some(self.detected_min.map_or(value, |min| min.min(value)));
                self.detected_max = Some(self.detected_max.map_or(value, |max| max.max(value)));

                log::debug!(
                    "Auto-detect limits update {}: value={:.2}, min={:.2}, max={:.2}",
                    self.update_count,
                    value,
                    self.detected_min.unwrap_or(value),
                    self.detected_max.unwrap_or(value)
                );
            }
        }

        // Build values HashMap (reuse allocation, just clear and refill)
        self.values.clear();
        self.values.insert(
            "model".to_string(),
            Value::from(CPU_HARDWARE_INFO.model.as_str()),
        );
        self.values.insert(
            "vendor".to_string(),
            Value::from(CPU_HARDWARE_INFO.vendor.as_str()),
        );

        // Determine which data to use based on core selection
        let usage_value = match &self.config.core_selection {
            CoreSelection::Overall => self.global_usage,
            CoreSelection::Core(core_idx) => {
                self.per_core_usage.get(*core_idx).copied().unwrap_or(0.0)
            }
        };

        // Get frequency (could be per-core in future, for now just overall)
        let frequency_value = self.cpu_frequency;

        // Get temperature (apply conversion)
        let temperature_value = self.cpu_temperature.map(|t| self.convert_temperature(t));

        // Generate caption (use custom if provided, otherwise auto-generate)
        let caption = self
            .config
            .custom_caption
            .as_ref()
            .cloned()
            .unwrap_or_else(|| self.generate_auto_caption());

        // Apply field configuration to determine what goes in the main value/unit fields
        // Use consistent field names ("caption", "value", "unit") for easier text displayer config
        match self.config.field {
            CpuField::Usage => {
                self.values
                    .insert("caption".to_string(), Value::from(caption));
                self.values
                    .insert("value".to_string(), Value::from(usage_value));
                self.values
                    .insert("usage".to_string(), Value::from(usage_value)); // Keep for compatibility
                self.values.insert("unit".to_string(), Value::from("%"));
            }
            CpuField::Temperature => {
                self.values
                    .insert("caption".to_string(), Value::from(caption));
                if let Some(temp) = temperature_value {
                    self.values.insert("value".to_string(), Value::from(temp));
                    self.values
                        .insert("temperature".to_string(), Value::from(temp)); // Keep for compatibility
                    self.values.insert(
                        "unit".to_string(),
                        Value::from(self.get_temperature_unit_string()),
                    );
                } else {
                    self.values.insert("value".to_string(), Value::from("N/A"));
                    self.values
                        .insert("temperature".to_string(), Value::from("N/A")); // Keep for compatibility
                    self.values.insert("unit".to_string(), Value::from(""));
                }
            }
            CpuField::Frequency => {
                let converted_freq = self.convert_frequency(frequency_value);
                self.values
                    .insert("caption".to_string(), Value::from(caption));
                self.values
                    .insert("value".to_string(), Value::from(converted_freq));
                self.values
                    .insert("frequency".to_string(), Value::from(converted_freq)); // Keep for compatibility
                self.values.insert(
                    "unit".to_string(),
                    Value::from(self.get_frequency_unit_string()),
                );
            }
        }

        // Also provide all raw data for advanced use cases
        self.values
            .insert("raw_usage".to_string(), Value::from(self.global_usage));

        if let Some(temp) = self.cpu_temperature {
            self.values
                .insert("raw_temperature_celsius".to_string(), Value::from(temp));
        }

        self.values
            .insert("raw_frequency".to_string(), Value::from(self.cpu_frequency));

        // Per-core data (always available) - use cached key names to avoid allocation
        for (i, usage) in self.per_core_usage.iter().enumerate() {
            if let Some(key) = CPU_HARDWARE_INFO.core_usage_keys.get(i) {
                self.values.insert(key.clone(), Value::from(*usage));
            }
        }
        let by_freq = self.config.field == CpuField::Frequency;
        for (i, mhz) in self.per_core_freq.iter().enumerate() {
            let freq = self.convert_frequency(*mhz);
            if let Some(key) = CPU_HARDWARE_INFO.core_freq_keys.get(i) {
                self.values.insert(key.clone(), Value::from(freq));
            }
            if let Some(key) = CPU_HARDWARE_INFO.core_level_keys.get(i) {
                let level = if by_freq {
                    freq
                } else {
                    self.per_core_usage.get(i).copied().unwrap_or(0.0) as f64
                };
                self.values.insert(key.clone(), Value::from(level));
            }
        }
        // The core bars' scale: usage is a percentage (also for Temperature,
        // which has no per-core reading); frequency runs up to the rated
        // maximum, else the highest seen.
        let (core_max, core_unit) = if by_freq {
            let mhz = CPU_HARDWARE_INFO
                .max_freq_mhz
                .unwrap_or(self.seen_freq_max)
                .max(1.0);
            (
                self.convert_frequency(mhz),
                self.get_frequency_unit_string().to_string(),
            )
        } else {
            (100.0, "%".to_string())
        };
        self.values
            .insert("core_max".to_string(), Value::from(core_max));
        self.values
            .insert("core_unit".to_string(), Value::from(core_unit));
        self.values.insert(
            "core_count".to_string(),
            Value::from(self.per_core_usage.len()),
        );

        // Add limits (either manual or auto-detected)
        // Note: Both manual and auto-detected limits are already in the display unit
        // - Manual limits: User enters values in the displayed unit (e.g., "6" means 6 GHz if unit is GHz)
        // - Auto-detected limits: Converted during detection (line 407)

        // For frequency, ALWAYS use 0 as min (whether auto-detect or manual)
        // This ensures frequency is shown as a percentage of max (0 to max)
        let min_limit = if self.config.field == CpuField::Frequency {
            Some(0.0)
        } else if self.config.auto_detect_limits {
            self.detected_min
        } else {
            self.config.min_limit
        };

        let max_limit = if self.config.auto_detect_limits {
            self.detected_max
        } else {
            self.config.max_limit
        };

        if let Some(min) = min_limit {
            self.values
                .insert("min_limit".to_string(), Value::from(min));
        }

        if let Some(max) = max_limit {
            self.values
                .insert("max_limit".to_string(), Value::from(max));
        }

        Ok(())
    }

    fn get_values(&self) -> HashMap<String, Value> {
        self.values.clone()
    }

    fn values_ref(&self) -> Option<&HashMap<String, Value>> {
        Some(&self.values)
    }

    fn is_available(&self) -> bool {
        // CPU info is always available
        true
    }

    fn configure(&mut self, config: &HashMap<String, Value>) -> Result<()> {
        // Look for cpu_config in the configuration
        if let Some(cpu_config_value) = config.get("cpu_config") {
            // Try to deserialize it into CpuSourceConfig
            if let Ok(cpu_config) =
                serde_json::from_value::<CpuSourceConfig>(cpu_config_value.clone())
            {
                self.set_config(cpu_config);
            }
        }
        Ok(())
    }

    fn get_typed_config(&self) -> Option<SourceConfig> {
        Some(SourceConfig::Cpu(self.config.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::{cpu_vendor, tidy_cpu_model};

    #[test]
    fn cpu_model_loses_its_boilerplate() {
        assert_eq!(
            tidy_cpu_model("AMD Ryzen 9 7950X 16-Core Processor"),
            "AMD Ryzen 9 7950X"
        );
        assert_eq!(
            tidy_cpu_model("Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz"),
            "Intel Core i7-8700K"
        );
        assert_eq!(
            tidy_cpu_model("AMD Ryzen 7 5700U with Radeon Graphics"),
            "AMD Ryzen 7 5700U"
        );
        assert_eq!(
            tidy_cpu_model("13th Gen Intel(R) Core(TM) i9-13900K"),
            "13th Gen Intel Core i9-13900K"
        );
    }

    #[test]
    fn cpu_vendor_from_id_or_brand() {
        assert_eq!(cpu_vendor("AuthenticAMD", "AMD Ryzen 9 7950X"), "amd");
        assert_eq!(cpu_vendor("GenuineIntel", "Intel Core i7"), "intel");
        assert_eq!(cpu_vendor("", "Apple M2"), "arm");
        assert_eq!(cpu_vendor("", "Mystery Chip"), "");
    }
}
