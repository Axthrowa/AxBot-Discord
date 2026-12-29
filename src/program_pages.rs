//! Botun program dosyasını ve verisini bellekte kilitli tutar (yalnız Windows).
//!
//! Windows program dosyasını parça parça, kod çalışırken diskten okur. Disk o an meşgulse (derleme, toplu silme) botun iş
//! parçacığı saniyelerce bekler ("Bot dondu"). Sayfaları önceden okumak yetmiyor: bilgisayardaki bir program ara sıra botun
//! çalışma kümesini boşaltıyor (ölçüm 2026-12-22: açılıştan 2 dk sonra 112 MB yerine 26 MB), bellek temizleyen ISLC de boşta
//! kalan sayfaları atıyor. Boşaltmaya yalnız kilitli sayfa dayanır; çalışma kümesine sert alt sınır koymak yetmez (denendi).
//! Linux dosya önbelleğini paylaşır, gerek yok.

use std::ffi::c_void;
use std::time::Duration;

use tracing::{debug, warn};

/// `MEMORY_BASIC_INFORMATION` (64 bit).
#[repr(C)]
struct Region {
    base: *mut c_void,
    allocation_base: *mut c_void,
    allocation_protect: u32,
    partition: u16,
    bytes: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

#[repr(C)]
struct MemoryRange {
    start: *mut c_void,
    bytes: usize,
}

const MEM_COMMIT: u32 = 0x1000;
const MEM_PRIVATE: u32 = 0x2_0000;
const MEM_IMAGE: u32 = 0x100_0000;
/// `PAGE_NOACCESS | PAGE_GUARD`: dokunulamayan sayfalar (yığın bekçisi).
const UNTOUCHABLE: u32 = 0x01 | 0x100;
/// Kilitlenen bellekten fazlası için ayrılan pay.
const SPARE: usize = 64 << 20;

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn VirtualQuery(address: *const c_void, region: *mut Region, size: usize) -> usize;
    fn PrefetchVirtualMemory(process: *mut c_void, count: usize, ranges: *const MemoryRange, flags: u32) -> i32;
    fn SetProcessWorkingSetSize(process: *mut c_void, min: usize, max: usize) -> i32;
    fn VirtualLock(address: *const c_void, size: usize) -> i32;
}

/// Ayrı iş parçacığında: hemen ve sonra dakikada bir (veri büyür; kilitli sayfa yeniden okunmaz).
pub fn keep_in_memory() {
    std::thread::spawn(|| loop {
        let started = std::time::Instant::now();
        match lock_all() {
            Ok(bytes) => debug!(mb = bytes >> 20, ms = started.elapsed().as_millis(), "Bot belleği kilitli"),
            Err(e) => {
                warn!(error = %e, "Bot belleği kilitlenemedi; bot diski bekleyip donabilir");
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(60));
    });
}

/// Program dosyalarının ve ayrılmış verinin tamamını kilitler; kilitlenen boyutu döner.
fn lock_all() -> std::io::Result<usize> {
    let ranges = ranges();
    let total: usize = ranges.iter().map(|r| r.bytes).sum();
    // SAFETY: tanımlar Win32 belgelerindeki gibi. Aralıklar bu sürecindir; arada geri verilen bir aralıkta çağrı yalnız hata
    // döner. Kilit sayfanın içeriğini ve iznini değiştirmez, bellek geri verilince kendiliğinden kalkar.
    unsafe {
        let process = GetCurrentProcess();
        if SetProcessWorkingSetSize(process, total + SPARE, total + 16 * SPARE) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        // Toplu okuma hızlıdır; kilit sayfaları tek tek okusaydı botun öbür iş parçacıklarını bekletirdi. Olmazsa kilit okur.
        PrefetchVirtualMemory(process, ranges.len(), ranges.as_ptr(), 0);
        Ok(ranges.iter().filter(|r| VirtualLock(r.start, r.bytes) != 0).map(|r| r.bytes).sum())
    }
}

fn ranges() -> Vec<MemoryRange> {
    let mut found = Vec::new();
    let mut address = std::ptr::null_mut::<c_void>();
    loop {
        let mut region = std::mem::MaybeUninit::<Region>::zeroed();
        // SAFETY: yalnız sorgular; `region` çağrı boyunca geçerlidir ve sıfırlarla dolu hâli de geçerli bir değerdir.
        let region = unsafe {
            if VirtualQuery(address, region.as_mut_ptr(), size_of::<Region>()) == 0 {
                return found;
            }
            region.assume_init()
        };
        if region.state == MEM_COMMIT && region.protect & UNTOUCHABLE == 0 && matches!(region.kind, MEM_PRIVATE | MEM_IMAGE) {
            found.push(MemoryRange { start: region.base, bytes: region.bytes });
        }
        address = region.base.wrapping_byte_add(region.bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        size: u32,
        faults: u32,
        peak: usize,
        working_set: usize,
        rest: [usize; 6],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn K32EmptyWorkingSet(process: *mut c_void) -> i32;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut Counters, size: u32) -> i32;
    }

    #[test]
    fn locked_memory_survives_a_purge() -> anyhow::Result<()> {
        let file = usize::try_from(std::fs::metadata(std::env::current_exe()?)?.len())?;
        let locked = lock_all()?;
        assert!(locked > file / 2, "{locked} / {file}");
        let mut counters = Counters { size: size_of::<Counters>() as u32, ..Counters::default() };
        // SAFETY: kendi sürecimiz; `counters` çağrı boyunca geçerli.
        unsafe {
            anyhow::ensure!(K32EmptyWorkingSet(GetCurrentProcess()) != 0, "boşaltılamadı");
            anyhow::ensure!(K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size_of::<Counters>() as u32) != 0, "okunamadı");
        }
        assert!(counters.working_set > file / 2, "boşaltınca {} kaldı, kilitli {locked}", counters.working_set);
        Ok(())
    }
}
