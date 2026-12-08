//! Which Windows build is running and on which CPU. Cloud PCs are Windows on ARM VMs, where the x64
//! build runs under emulation; the platform uses both values to hand them the native arm64 build.

#[cfg(windows)]
pub(crate) fn build_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

/// The native CPU, also seen through x64 emulation; "" if Windows cannot say (before 10 1709).
#[cfg(windows)]
pub(crate) fn machine() -> &'static str {
    static MACHINE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    MACHINE.get_or_init(|| {
        use winapi::um::libloaderapi::{GetModuleHandleA, GetProcAddress};
        type IsWow64Process2 = unsafe extern "system" fn(isize, *mut u16, *mut u16) -> i32;
        const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
        const IMAGE_FILE_MACHINE_ARM64: u16 = 0xAA64;
        // Looked up at run time: a static import would stop the exe loading on older Windows.
        unsafe {
            let kernel32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr() as _);
            if kernel32.is_null() {
                return "";
            }
            let function = GetProcAddress(kernel32, b"IsWow64Process2\0".as_ptr() as _);
            if function.is_null() {
                return "";
            }
            let function: IsWow64Process2 = std::mem::transmute(function);
            let (mut process, mut native) = (0_u16, 0_u16);
            if function(-1, &mut process, &mut native) == 0 {
                return "";
            }
            match native {
                IMAGE_FILE_MACHINE_ARM64 => "arm64",
                IMAGE_FILE_MACHINE_AMD64 => "x64",
                _ => "",
            }
        }
    })
}

/// Whether to install a signed host update for `offer_arch` (None: an x64 offer, which predates the
/// field). A newer build of a runnable arch, or this same build in the CPU's native arch when this
/// build is not native (the one-time x64 -> arm64 crossgrade). Never back from arm64 to x64.
#[cfg(any(windows, test))]
pub(crate) fn host_update_wanted(
    offer_build: u64,
    offer_arch: Option<&str>,
    current_build: u64,
    build_arch: &str,
    machine: &str,
) -> bool {
    let offer_arch = offer_arch.unwrap_or("x64");
    let runnable = match offer_arch {
        "x64" => build_arch == "x64",
        "arm64" => machine == "arm64",
        _ => false,
    };
    runnable
        && (offer_build > current_build
            || (offer_build == current_build && offer_arch != build_arch && offer_arch == machine))
}

#[cfg(test)]
mod tests {
    use super::host_update_wanted;

    #[test]
    fn host_update_picks_the_native_build() {
        // Today's x64 behaviour: only newer x64 builds.
        assert!(host_update_wanted(11, None, 10, "x64", "x64"));
        assert!(!host_update_wanted(10, None, 10, "x64", "x64"));
        assert!(!host_update_wanted(9, Some("x64"), 10, "x64", "arm64"));
        // arm64 offers reach only ARM CPUs, including the same build as a crossgrade.
        assert!(!host_update_wanted(11, Some("arm64"), 10, "x64", "x64"));
        assert!(!host_update_wanted(11, Some("arm64"), 10, "x64", ""));
        assert!(host_update_wanted(10, Some("arm64"), 10, "x64", "arm64"));
        assert!(!host_update_wanted(9, Some("arm64"), 10, "x64", "arm64"));
        // The arm64 build never takes an x64 build, nor reinstalls itself.
        assert!(!host_update_wanted(11, None, 10, "arm64", "arm64"));
        assert!(!host_update_wanted(10, Some("arm64"), 10, "arm64", "arm64"));
        assert!(host_update_wanted(11, Some("arm64"), 10, "arm64", "arm64"));
        assert!(!host_update_wanted(11, Some("riscv"), 10, "x64", "x64"));
    }
}
