use libloading::{Library, Symbol};
use std::fs;
use std::path::PathBuf;
use windows::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, SetPriorityClass, SetProcessAffinityMask, HIGH_PRIORITY_CLASS};

static EMBEDDED_WINRING_DLL: &[u8] = include_bytes!("../assets/WinRing0x64.dll");
static EMBEDDED_WINRING_SYS: &[u8] = include_bytes!("../assets/WinRing0x64.sys");

#[derive(Clone, Debug)]
pub struct CpuTopology {
    pub logical: usize,
    pub phys: usize,
    pub is_ht: bool,
    pub workers: usize,
    pub aff_mask: usize,
}

pub fn detect_cpu_topology(req_workers: usize) -> CpuTopology {
    let logical = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let phys = count_physical_cores().unwrap_or(logical).max(1);
    let is_ht = logical > phys;
    let workers = req_workers.clamp(1, phys);

    let mut aff_mask = 0usize;
    for i in 0..workers {
        let bit = if is_ht { i * 2 } else { i };
        if bit < 63 {
            aff_mask |= 1usize << bit;
        }
    }
    CpuTopology { logical, phys, is_ht, workers, aff_mask }
}

fn count_physical_cores() -> Option<usize> {
    unsafe {
        let mut len = 0u32;
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
            &mut len,
        )
        .is_err()
        {
            return None;
        }
        let mut offset = 0usize;
        let mut cores = 0usize;
        while offset < len as usize {
            let info = &*(buf.as_ptr().add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX);
            if info.Relationship == RelationProcessorCore {
                cores += 1;
            }
            if info.Size == 0 { break; }
            offset += info.Size as usize;
        }
        if cores > 0 { Some(cores) } else { None }
    }
}

pub fn apply_process_affinity(topo: &CpuTopology, enable: bool) {
    unsafe {
        let h_proc = GetCurrentProcess();
        if enable && topo.aff_mask > 0 {
            let _ = SetProcessAffinityMask(h_proc, topo.aff_mask);
            let _ = SetPriorityClass(h_proc, HIGH_PRIORITY_CLASS);
        } else if topo.logical > 0 && topo.logical < 64 {
            let full_mask = (1usize << topo.logical) - 1;
            let _ = SetProcessAffinityMask(h_proc, full_mask);
        }
    }
}

fn ensure_embedded_winring() -> Result<PathBuf, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    let dll_path = exe_dir.join("WinRing0x64.dll");
    let sys_path = exe_dir.join("WinRing0x64.sys");

    if !dll_path.exists() {
        fs::write(&dll_path, EMBEDDED_WINRING_DLL).map_err(|e| format!("Ошибка записи WinRing0x64.dll: {}", e))?;
    }
    if !sys_path.exists() {
        fs::write(&sys_path, EMBEDDED_WINRING_SYS).map_err(|e| format!("Ошибка записи WinRing0x64.sys: {}", e))?;
    }
    Ok(dll_path)
}

pub fn configure_l3_cat(enable: bool, topo: &CpuTopology, ways: u32) -> Result<String, String> {
    let dll_path = ensure_embedded_winring()?;
    unsafe {
        let lib = Library::new(&dll_path).map_err(|e| format!("Не удалось загрузить WinRing0x64.dll: {}", e))?;
        let init_ols: Symbol<unsafe extern "system" fn() -> i32> = lib.get(b"InitializeOls").map_err(|e| e.to_string())?;
        let deinit_ols: Symbol<unsafe extern "system" fn()> = lib.get(b"DeinitializeOls").map_err(|e| e.to_string())?;
        let get_status: Symbol<unsafe extern "system" fn() -> u32> = lib.get(b"GetDllStatus").map_err(|e| e.to_string())?;
        let wrmsr: Symbol<unsafe extern "system" fn(u32, u32, u32) -> i32> = lib.get(b"Wrmsr").map_err(|e| e.to_string())?;
        let wrmsr_tx: Symbol<unsafe extern "system" fn(u32, u32, u32, usize) -> i32> = lib.get(b"WrmsrTx").map_err(|e| e.to_string())?;
        let rdmsr_tx: Symbol<unsafe extern "system" fn(u32, *mut u32, *mut u32, usize) -> i32> = lib.get(b"RdmsrTx").map_err(|e| e.to_string())?;

        if init_ols() == 0 || get_status() != 0 {
            let st = get_status();
            deinit_ols();
            return Err(format!("WinRing0 GetDllStatus={} (запустите от Админа)", st));
        }

        let res = if enable && topo.logical >= 2 {
            let mask_val = (1u32 << ways.min(20)) - 1;
            let mut sys_mask = (!mask_val) & 0xFFFFF;
            if sys_mask == 0 { sys_mask = 0x80000; }

            let ok1 = wrmsr(0xC91, mask_val, 0);
            let ok2 = wrmsr(0xC92, sys_mask, 0);
            let last_work = (if topo.is_ht { topo.workers * 2 - 1 } else { topo.workers - 1 }).min(topo.logical - 1);

            let mut ok3 = 1;
            for t in 0..topo.logical.min(63) {
                let cos_id = if t <= last_work { 1 } else { 2 };
                if wrmsr_tx(0xC8F, 0, cos_id, 1usize << t) == 0 {
                    ok3 = 0;
                }
            }
            let (mut eax, mut edx) = (0u32, 0u32);
            rdmsr_tx(0xC8F, &mut eax, &mut edx, 1);
            if ok1 != 0 && ok2 != 0 && ok3 != 0 && edx == 1 {
                Ok(format!("CAT OK: COS1 ({}/20 сегм., потоки 0-{})", ways, last_work))
            } else {
                Err(format!("MSR не подтверждён (EDX={})", edx))
            }
        } else {
            let _ = wrmsr(0xC90, 0xFFFFF, 0);
            for t in 0..topo.logical.min(63) {
                let _ = wrmsr_tx(0xC8F, 0, 0, 1usize << t);
            }
            Ok("CAT сброшен".to_string())
        };

        deinit_ols();
        res
    }
}
