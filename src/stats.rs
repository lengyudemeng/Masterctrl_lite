//! System readings shown on the LCD.
//!
//! - CPU load: Win32 `GetSystemTimes`
//! - Memory usage: Win32 `GlobalMemoryStatusEx`
//! - GPU temp & load: WDDM 2.7+ `D3DKMT`
//! - CPU temp: built-in PawnIO AMD Family 17h–1Ah (Zen 1–5) SMN direct read (`THM_TCON_CUR_TMP`),
//!   with automatic fallback to HWiNFO64 (`Global\HWiNFO_SENS_SM2`) / MSI Afterburner (`MAHMSharedMemory`).

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use windows::Wdk::Graphics::Direct3D::*;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, FreeLibrary, HANDLE, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{FILE_MAP_READ, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetSystemTimes, ReleaseMutex, WaitForSingleObject,
};

#[derive(Clone, Copy, Default, Debug)]
pub struct Sample {
    pub cpu_temp: Option<u32>,
    pub cpu_load: f32,
    pub gpu_temp: Option<u32>,
    pub gpu_load: Option<u32>,
    pub mem_load: u32,
    pub mem_used_gb: f32,
    pub mem_total_gb: f32,
}

pub struct Stats {
    cpu: Option<(u64, u64)>,
    gpu: Option<Gpu>,
    pawnio: Option<PawnIoAmd>,
}

impl Stats {
    pub fn new() -> Stats {
        let mut stats = Stats { cpu: None, gpu: Gpu::open(), pawnio: PawnIoAmd::open() };
        stats.sample();
        stats
    }

    pub fn sample(&mut self) -> Sample {
        let (gpu_temp, gpu_load) = self.gpu.as_mut().map_or((None, None), |g| (g.temperature(), g.load()));
        let (mem_load, mem_used_gb, mem_total_gb) = memory_stats();
        let cpu_temp = self
            .pawnio
            .as_ref()
            .and_then(|p| p.read_tctl_temp())
            .or_else(read_cpu_temp_shared);
        Sample { cpu_temp, cpu_load: self.cpu_load(), gpu_temp, gpu_load, mem_load, mem_used_gb, mem_total_gb }
    }

    fn cpu_load(&mut self) -> f32 {
        let mut idle = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut kernel, mut user) = (idle, idle);
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return 0.0;
        }
        let ticks = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
        let now = (ticks(idle), ticks(kernel) + ticks(user));
        let load = match self.cpu.replace(now) {
            Some((idle0, total0)) if now.1 > total0 => {
                let total = (now.1 - total0) as f32;
                (total - now.0.saturating_sub(idle0) as f32) / total * 100.0
            }
            _ => 0.0,
        };
        load.clamp(0.0, 100.0)
    }
}

fn memory_stats() -> (u32, f32, f32) {
    let mut st: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    st.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut st) } == 0 || st.ullTotalPhys == 0 {
        return (0, 0.0, 0.0);
    }
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let total = st.ullTotalPhys as f64 / GIB;
    let used = st.ullTotalPhys.saturating_sub(st.ullAvailPhys) as f64 / GIB;
    (st.dwMemoryLoad.min(100), used as f32, total as f32)
}

/// Built-in AMD Ryzen (Family 17h–1Ah / Zen 1–5) Tctl temperature reader via signed PawnIO driver.
/// Dynamically loads `PawnIOLib.dll` at runtime and executes the embedded signed `AMDFamily17.bin` module.
struct PawnIoAmd {
    dll: HMODULE,
    handle: HANDLE,
    pci_mutex: HANDLE,
    execute: PawnIoExecute,
    close: PawnIoClose,
}

// Handles and function pointers from PawnIOLib are safe to move to the worker thread.
unsafe impl Send for PawnIoAmd {}

type PawnIoOpen = unsafe extern "system" fn(*mut HANDLE) -> i32;
type PawnIoLoad = unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32;
type PawnIoExecute =
    unsafe extern "system" fn(HANDLE, *const u8, *const u64, usize, *mut u64, usize, *mut usize) -> i32;
type PawnIoClose = unsafe extern "system" fn(HANDLE) -> i32;

const AMD_FAMILY17_BLOB: &[u8] = include_bytes!("../assets/pawnio/AMDFamily17.bin");
/// AMD Family 17h–1Ah `THM_TCON_CUR_TMP` SMN register offset.
const SMN_THM_TCON_CUR_TMP: u64 = 0x0005_9800;
const HRESULT_ACCESS_DENIED: i32 = 0x8007_0005u32 as i32;

static PAWNIO_NEEDS_ADMIN: AtomicBool = AtomicBool::new(false);

/// True when PawnIO is installed on this PC but `pawnio_open` returned E_ACCESSDENIED (needs admin).
pub fn pawnio_needs_admin() -> bool {
    PAWNIO_NEEDS_ADMIN.load(Ordering::Relaxed)
}

impl PawnIoAmd {
    fn open() -> Option<Self> {
        let candidates = [
            r"C:\Program Files\PawnIO\PawnIOLib.dll",
            "PawnIOLib.dll",
        ];
        let mut dll: HMODULE = std::ptr::null_mut();
        for path in candidates {
            let w = wide_nul(path);
            let h = unsafe { LoadLibraryW(w.as_ptr()) };
            if !h.is_null() {
                dll = h;
                break;
            }
        }
        if dll.is_null() {
            return None;
        }
        unsafe {
            let get_fn = |name: &[u8]| -> Option<*const c_void> {
                let ptr = GetProcAddress(dll, name.as_ptr());
                ptr.map(|f| f as *const c_void)
            };
            let Some(open_p) = get_fn(b"pawnio_open\0") else {
                FreeLibrary(dll);
                return None;
            };
            let Some(load_p) = get_fn(b"pawnio_load\0") else {
                FreeLibrary(dll);
                return None;
            };
            let Some(exec_p) = get_fn(b"pawnio_execute\0") else {
                FreeLibrary(dll);
                return None;
            };
            let Some(close_p) = get_fn(b"pawnio_close\0") else {
                FreeLibrary(dll);
                return None;
            };
            let open_fn: PawnIoOpen = std::mem::transmute(open_p);
            let load_fn: PawnIoLoad = std::mem::transmute(load_p);
            let execute: PawnIoExecute = std::mem::transmute(exec_p);
            let close: PawnIoClose = std::mem::transmute(close_p);

            let mut handle: HANDLE = std::ptr::null_mut();
            let hr_open = open_fn(&mut handle);
            if hr_open < 0 || handle.is_null() {
                if hr_open == HRESULT_ACCESS_DENIED {
                    PAWNIO_NEEDS_ADMIN.store(true, Ordering::Relaxed);
                }
                FreeLibrary(dll);
                return None;
            }
            PAWNIO_NEEDS_ADMIN.store(false, Ordering::Relaxed);
            if load_fn(handle, AMD_FAMILY17_BLOB.as_ptr(), AMD_FAMILY17_BLOB.len()) < 0 {
                close(handle);
                FreeLibrary(dll);
                return None;
            }
            let mtx_name = wide_nul(r"Global\Access_PCI");
            let pci_mutex = CreateMutexW(std::ptr::null(), 0, mtx_name.as_ptr());
            Some(PawnIoAmd { dll, handle, pci_mutex, execute, close })
        }
    }

    fn read_tctl_temp(&self) -> Option<u32> {
        let mut out = 0u64;
        let mut ret = 0usize;
        let hr = unsafe {
            let locked = !self.pci_mutex.is_null() && WaitForSingleObject(self.pci_mutex, 15) == 0;
            let r = (self.execute)(
                self.handle,
                b"ioctl_read_smn\0".as_ptr(),
                &SMN_THM_TCON_CUR_TMP,
                1,
                &mut out,
                1,
                &mut ret,
            );
            if locked {
                ReleaseMutex(self.pci_mutex);
            }
            r
        };
        if hr < 0 || ret < 1 {
            return None;
        }
        decode_amd_tctl(out as u32)
    }
}

impl Drop for PawnIoAmd {
    fn drop(&mut self) {
        unsafe {
            if !self.pci_mutex.is_null() {
                CloseHandle(self.pci_mutex);
            }
            if !self.handle.is_null() {
                (self.close)(self.handle);
            }
            if !self.dll.is_null() {
                FreeLibrary(self.dll);
            }
        }
    }
}

/// Decodes AMD Family 17h–1Ah `THM_TCON_CUR_TMP` (SMN `0x59800`) into °C.
fn decode_amd_tctl(raw: u32) -> Option<u32> {
    // Bits [31:21] = CurTmp in 0.125 °C steps; bit 19 = CurTmpTjSel (-49 °C offset when set).
    let mut temp = ((raw >> 21) & 0x7FF) as f32 * 0.125;
    if (raw & (1 << 19)) != 0 {
        temp -= 49.0;
    }
    if temp.is_finite() && (5.0..=130.0).contains(&temp) {
        Some(temp.round() as u32)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amd_tctl_decode_normal_and_offset() {
        // 50.0 C without bit 19: 50 / 0.125 = 400 -> 400 << 21
        assert_eq!(decode_amd_tctl(400u32 << 21), Some(50));
        // 50.0 C with bit 19 (-49 C range): (50 + 49) / 0.125 = 792
        assert_eq!(decode_amd_tctl((792u32 << 21) | (1 << 19)), Some(50));
    }
}

/// Fallback: reads CPU package/Tctl temperature from HWiNFO64 or MSI Afterburner shared memory if running.
fn read_cpu_temp_shared() -> Option<u32> {
    read_hwinfo_cpu_temp().or_else(read_afterburner_cpu_temp)
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn cstr_slice(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

/// HWiNFO64 Shared Memory v2 (`Global\HWiNFO_SENS_SM2`).
fn read_hwinfo_cpu_temp() -> Option<u32> {
    let name = wide_nul(r"Global\HWiNFO_SENS_SM2");
    unsafe {
        let handle = OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr());
        if handle.is_null() {
            return None;
        }
        let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            CloseHandle(handle);
            return None;
        }
        let base = view.Value as *const u8;
        let read_u32 = |off: usize| std::ptr::read_unaligned(base.add(off) as *const u32);
        let result = (|| -> Option<u32> {
            // Signature "HWiS" = 0x53695748
            if read_u32(0) != 0x5369_5748 {
                return None;
            }
            let off_read = read_u32(32) as usize;
            let sz_read = read_u32(36) as usize;
            let num_read = (read_u32(40) as usize).min(4096);
            if sz_read < 292 || num_read == 0 {
                return None;
            }
            let mut best: Option<(u8, f64)> = None;
            for i in 0..num_read {
                let entry = base.add(off_read + i * sz_read);
                let rtype = std::ptr::read_unaligned(entry as *const u32);
                if rtype != 1 {
                    // 1 = SENSOR_TYPE_TEMP
                    continue;
                }
                let label_bytes = std::slice::from_raw_parts(entry.add(12), 128);
                let label = cstr_slice(label_bytes);
                let prio = if label.contains("Tctl/Tdie") {
                    4
                } else if label.contains("CPU Package") || label.contains("Core (Tctl") {
                    3
                } else if label.contains("CPU (Tdie)") || label.contains("CPU Die") {
                    2
                } else if label == "CPU" || label.starts_with("CPU ") {
                    1
                } else {
                    0
                };
                if prio == 0 {
                    continue;
                }
                let val = std::ptr::read_unaligned(entry.add(284) as *const f64);
                if val.is_finite() && val > 5.0 && val < 130.0 {
                    if best.is_none_or(|(p, _)| prio > p) {
                        best = Some((prio, val));
                    }
                }
            }
            best.map(|(_, v)| v.round() as u32)
        })();
        UnmapViewOfFile(view);
        CloseHandle(handle);
        result
    }
}

/// MSI Afterburner Shared Memory (`MAHMSharedMemory`).
fn read_afterburner_cpu_temp() -> Option<u32> {
    let name = wide_nul("MAHMSharedMemory");
    unsafe {
        let handle = OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr());
        if handle.is_null() {
            return None;
        }
        let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            CloseHandle(handle);
            return None;
        }
        let base = view.Value as *const u8;
        let read_u32 = |off: usize| std::ptr::read_unaligned(base.add(off) as *const u32);
        let result = (|| -> Option<u32> {
            // Signature "MAHM" = 0x4D41484D
            if read_u32(0) != 0x4D41_484D {
                return None;
            }
            let header_sz = read_u32(8) as usize;
            let num_entries = (read_u32(12) as usize).min(1024);
            let entry_sz = read_u32(16) as usize;
            if entry_sz < 1304 || num_entries == 0 {
                return None;
            }
            for i in 0..num_entries {
                let entry = base.add(header_sz + i * entry_sz);
                let label = cstr_slice(std::slice::from_raw_parts(entry, 260));
                if label.eq_ignore_ascii_case("CPU temperature") || label.eq_ignore_ascii_case("CPU package") {
                    let val = std::ptr::read_unaligned(entry.add(1300) as *const f32);
                    if val.is_finite() && val > 5.0 && val < 130.0 {
                        return Some(val.round() as u32);
                    }
                }
            }
            None
        })();
        UnmapViewOfFile(view);
        CloseHandle(handle);
        result
    }
}

/// The discrete (largest) GPU, through the graphics kernel.
struct Gpu {
    luid: LUID,
    adapter: u32,
    nodes: u32,
    busy: Option<(Vec<i64>, Instant)>,
}

impl Gpu {
    fn open() -> Option<Gpu> {
        let luid = unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut best: Option<(usize, LUID)> = None;
            let mut i = 0;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                i += 1;
                let Ok(desc) = adapter.GetDesc1() else { continue };
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                if best.is_none_or(|(vram, _)| desc.DedicatedVideoMemory > vram) {
                    best = Some((desc.DedicatedVideoMemory, desc.AdapterLuid));
                }
            }
            best?.1
        };
        let mut open = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: luid, hAdapter: 0 };
        if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }.is_err() {
            return None;
        }
        let mut query = D3DKMT_QUERYSTATISTICS { Type: D3DKMT_QUERYSTATISTICS_ADAPTER, AdapterLuid: luid, ..Default::default() };
        let nodes = if unsafe { D3DKMTQueryStatistics(&mut query) }.is_ok() {
            unsafe { query.QueryResult.AdapterInformation.NodeCount }
        } else {
            0
        };
        let mut gpu = Gpu { luid, adapter: open.hAdapter, nodes, busy: None };
        gpu.load();
        Some(gpu)
    }

    fn temperature(&self) -> Option<u32> {
        let mut perf = D3DKMT_ADAPTER_PERFDATA::default();
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: self.adapter,
            Type: KMTQAITYPE_ADAPTERPERFDATA,
            pPrivateDriverData: &mut perf as *mut _ as *mut _,
            PrivateDriverDataSize: size_of::<D3DKMT_ADAPTER_PERFDATA>() as u32,
        };
        unsafe { D3DKMTQueryAdapterInfo(&mut query) }.ok().ok()?;
        (perf.Temperature > 0).then(|| (perf.Temperature + 5) / 10)
    }

    fn load(&mut self) -> Option<u32> {
        let mut running = Vec::with_capacity(self.nodes as usize);
        for node in 0..self.nodes {
            let mut query = D3DKMT_QUERYSTATISTICS { Type: D3DKMT_QUERYSTATISTICS_NODE, AdapterLuid: self.luid, ..Default::default() };
            query.Anonymous.QueryNode.NodeId = node;
            let ok = unsafe { D3DKMTQueryStatistics(&mut query) }.is_ok();
            running.push(if ok { unsafe { query.QueryResult.NodeInformation.GlobalInformation.RunningTime } } else { 0 });
        }
        let now = Instant::now();
        let (before, then) = self.busy.replace((running.clone(), now))?;
        let elapsed = (now - then).as_nanos() as f64 / 100.0;
        if elapsed <= 0.0 {
            return None;
        }
        let busiest = running.iter().zip(&before).map(|(a, b)| (a - b).max(0)).max().unwrap_or(0);
        Some((busiest as f64 / elapsed * 100.0).round().min(100.0) as u32)
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        let close = D3DKMT_CLOSEADAPTER { hAdapter: self.adapter };
        unsafe {
            let _ = D3DKMTCloseAdapter(&close);
        }
    }
}
