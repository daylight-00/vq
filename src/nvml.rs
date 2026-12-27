use anyhow::{Result, ensure};
use std::fmt::Write;

// Keep driver calls inside a time-bounded child. Emit the same snapshot format
// as the remote nvidia-smi probe so filters and cache semantics are shared.
pub fn snapshot() -> Result<String> {
    let nvml = nvml_wrapper::Nvml::init()?;
    let count = nvml.device_count()?;
    ensure!(count > 0, "no GPUs");
    let mut devices = String::new();
    let mut apps = String::from("---apps---\n");
    for i in 0..count {
        let d = nvml.device_by_index(i)?;
        let m = d.memory_info()?;
        let uuid = d.uuid()?;
        writeln!(
            devices,
            "{i},{uuid},{},{},{},{}",
            d.name()?,
            m.used.div_ceil(1 << 20),
            m.total >> 20,
            d.utilization_rates()?.gpu
        )?;
        for process in d.running_compute_processes()? {
            writeln!(apps, "{uuid},{}", process.pid)?;
        }
    }
    devices.push_str(&apps);
    Ok(devices)
}
