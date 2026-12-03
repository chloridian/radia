#[cfg(target_os = "linux")]
use std::fs;

#[cfg(target_os = "windows")]
use windows_sys::Win32::System::{
    ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
    Threading::GetCurrentProcess,
};

#[cfg(target_os = "linux")]
const BYTES_PER_KIB: u64 = 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vram {
    pub estimated: u64,
    pub allocator: Option<Allocated>,
    pub os: Option<OsBudget>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allocated {
    pub allocated: u64,
    pub reserved: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OsBudget {
    pub usage: u64,
    pub budget: u64,
}

#[cfg(target_os = "windows")]
pub(crate) fn process_memory() -> Option<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).ok()?,
        ..PROCESS_MEMORY_COUNTERS::default()
    };
    let read = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    (read != 0).then_some(counters.WorkingSetSize as u64)
}

#[cfg(target_os = "linux")]
pub(crate) fn process_memory() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(BYTES_PER_KIB)
}

#[cfg(target_os = "macos")]
pub(crate) fn process_memory() -> Option<u64> {
    None
}
