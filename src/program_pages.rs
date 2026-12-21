//! Programın kendi dosyasını bellekte tutar (yalnız Windows).
//!
//! Windows program dosyasını parça parça, kod ilk kez çalışırken diskten okur. Disk o an meşgulse (derleme, toplu silme)
//! botun iş parçacığı saniyelerce bekler: "Bot dondu" kayıtları hep bir özelliğin açılıştan sonraki ilk kullanımındaydı
//! (ölçüm 2026-12-21: 60 MB'ın 45'i diskten geliyordu). Linux dosya önbelleğini paylaşır, gerek yok.

use std::ffi::c_void;
use std::time::Duration;

use tracing::{debug, warn};

#[repr(C)]
struct ModuleInfo {
    base: *mut c_void,
    size: u32,
    entry: *mut c_void,
}

#[repr(C)]
struct MemoryRange {
    start: *mut c_void,
    bytes: usize,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn K32GetModuleInformation(process: *mut c_void, module: *mut c_void, info: *mut ModuleInfo, size: u32) -> i32;
    fn PrefetchVirtualMemory(process: *mut c_void, count: usize, ranges: *const MemoryRange, flags: u32) -> i32;
}

/// Ayrı iş parçacığında: hemen ve sonra 10 dakikada bir (bellek darlığında Windows atmış olabilir; bellekteyse disk okunmaz).
/// Sayfalar botun çalışma kümesine değil bekleme listesine girer: Görev Yöneticisi'nde bot büyümez.
pub fn keep_in_memory() {
    std::thread::spawn(|| loop {
        let started = std::time::Instant::now();
        match prefetch() {
            Ok(bytes) => debug!(mb = bytes >> 20, ms = started.elapsed().as_millis(), "Program dosyası bellekte"),
            Err(e) => {
                warn!(error = %e, "Program dosyası belleğe alınamadı; ilk kullanımlar diski bekleyebilir");
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(600));
    });
}

fn prefetch() -> std::io::Result<usize> {
    let mut info = ModuleInfo { base: std::ptr::null_mut(), size: 0, entry: std::ptr::null_mut() };
    // SAFETY: tanımlar Win32 belgelerindeki gibi; işaretçiler çağrı boyunca geçerli yerel değişkenlere gider. Aralık çalışan
    // programın kendisidir (hiç boşaltılmaz) ve çağrı belleğin içeriğini değiştirmez.
    unsafe {
        let process = GetCurrentProcess();
        if K32GetModuleInformation(process, GetModuleHandleW(std::ptr::null()), &mut info, size_of::<ModuleInfo>() as u32) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let range = MemoryRange { start: info.base, bytes: info.size as usize };
        if PrefetchVirtualMemory(process, 1, &range, 0) == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(info.size as usize)
}

#[cfg(test)]
mod tests {
    #[test]
    fn whole_program_is_prefetched() -> std::io::Result<()> {
        let file = std::fs::metadata(std::env::current_exe()?)?.len();
        let bytes = super::prefetch()? as u64;
        // Bellekteki boyut dosya boyutuna yakındır (bölümler sayfa sınırına yuvarlanır).
        assert!(bytes > file / 2 && bytes < file * 2, "{bytes} / {file}");
        Ok(())
    }
}
