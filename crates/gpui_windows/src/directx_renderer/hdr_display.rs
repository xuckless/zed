// Ported from gfx-rs/wgpu wgpu-hal/src/auxil/dxgi/hdr.rs @ wgpu-hal v30.0.2 (crates.io). Copyright The gfx-rs
// developers. MIT OR Apache-2.0, taken under Apache-2.0; see third_party/wgpu/PORTED.md.

//! Reading a window's display levels through DXGI for HDR (patch 0163): the output's `DXGI_OUTPUT_DESC1` (HDR colour
//! space, peak nits) and the SDR white level from the DisplayConfig API. wgpu-hal's walk kept as it is; its
//! `DisplayHdrInfo` mapping becomes [`DisplayLevels`], and the factory cache is dropped (the renderer's factory is
//! used while current). `hdr_plan.rs` decides with the result.

use windows::{
    Win32::{
        Foundation::HWND,
        Graphics::{Dxgi, Gdi},
    },
    core::Interface as _,
};

use super::hdr_plan::DisplayLevels;

/// The levels of the display `hwnd` is on, or `None` when it can't be identified or queried (a pre-Windows 10 1703
/// system without `IDXGIOutput6`, or a COM failure). Walks every adapter of `factory` (a fresh one when it is stale,
/// after a monitor or GPU was plugged in or out), so a window on a display wired to another GPU is found.
pub(super) fn display_levels(factory: &Dxgi::IDXGIFactory6, hwnd: HWND) -> Option<DisplayLevels> {
    // SAFETY: the factory is live; `IsCurrent` takes no caller pointers.
    let desc1 = if unsafe { factory.IsCurrent() }.as_bool() {
        output_desc1_from_factory(factory, hwnd)?
    } else {
        // SAFETY: `CreateDXGIFactory1` takes no caller pointers; the binding fills the out-pointer itself.
        let fresh: Dxgi::IDXGIFactory1 = unsafe { Dxgi::CreateDXGIFactory1() }
            .inspect_err(|e| log::warn!("CreateDXGIFactory1 failed: {e}"))
            .ok()?;
        output_desc1_from_factory(&fresh, hwnd)?
    };
    // The output is in an HDR colour space if its `ColorSpace` is one of the two Windows uses for HDR swap chains:
    // HDR10 / PQ (`G2084_NONE_P2020`) or scRGB (`G10_NONE_P709`).
    let hdr_on = desc1.ColorSpace == Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
        || desc1.ColorSpace == Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709;
    Some(DisplayLevels {
        hdr_on,
        max_nits: desc1.MaxLuminance,
        sdr_white_nits: sdr_white_nits_for_monitor(desc1.Monitor),
    })
}

/// The `DXGI_OUTPUT_DESC1` for the monitor backing `wnd_handle`, found by walking every adapter's outputs on
/// `factory`, not just the rendering adapter's. `None` if none match.
fn output_desc1_from_factory(
    factory: &Dxgi::IDXGIFactory1,
    wnd_handle: HWND,
) -> Option<Dxgi::DXGI_OUTPUT_DESC1> {
    // SAFETY: `MonitorFromWindow` is sound for any `HWND`; an invalid one yields a null `HMONITOR`, checked below.
    let hmonitor = unsafe { Gdi::MonitorFromWindow(wnd_handle, Gdi::MONITOR_DEFAULTTONEAREST) };
    if hmonitor.is_invalid() {
        log::warn!("MonitorFromWindow failed; cannot identify the window's output");
        return None;
    }
    for adapter_index in 0.. {
        // SAFETY: `factory` is live; `EnumAdapters1` takes only an index.
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            // End of the adapter list: the monitor matched none of them.
            Err(e) if e.code() == Dxgi::DXGI_ERROR_NOT_FOUND => break,
            Err(e) => {
                log::warn!("IDXGIFactory1::EnumAdapters1 failed: {e}");
                break;
            }
        };
        for output_index in 0.. {
            // SAFETY: `adapter` is live (from above); `EnumOutputs` takes only an index.
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                // End of this adapter's outputs: move on to the next adapter.
                Err(e) if e.code() == Dxgi::DXGI_ERROR_NOT_FOUND => break,
                Err(e) => {
                    log::warn!("IDXGIAdapter1::EnumOutputs failed: {e}");
                    break;
                }
            };
            // SAFETY: `output` is live (from above); `GetDesc` returns a binding-owned `DXGI_OUTPUT_DESC` by value.
            let desc = match unsafe { output.GetDesc() } {
                Ok(desc) => desc,
                Err(e) => {
                    log::warn!("IDXGIOutput::GetDesc failed: {e}");
                    continue;
                }
            };
            if desc.Monitor != hmonitor {
                continue;
            }
            // The window's monitor matched, so a failure past this point is a real anomaly. `IDXGIOutput6` (DXGI
            // 1.6 / Windows 10 1703+) is required for `GetDesc1`.
            let output6 = match output.cast::<Dxgi::IDXGIOutput6>() {
                Ok(output6) => output6,
                Err(e) => {
                    log::warn!("Casting to IDXGIOutput6 failed: {e}");
                    return None;
                }
            };
            // SAFETY: `output6` is live (from the cast above); `GetDesc1` returns a binding-owned
            // `DXGI_OUTPUT_DESC1` by value.
            return match unsafe { output6.GetDesc1() } {
                Ok(desc1) => Some(desc1),
                Err(e) => {
                    log::warn!("IDXGIOutput6::GetDesc1 failed: {e}");
                    None
                }
            };
        }
    }
    log::warn!("No DXGI output matches the window's monitor");
    None
}

/// Best-effort SDR white level in nits for `hmonitor`, via the Windows DisplayConfig API. Tracks the brightness
/// slider, so it changes at runtime. `None` on any failure (no match, query error, or a `0` reading).
fn sdr_white_nits_for_monitor(hmonitor: Gdi::HMONITOR) -> Option<f32> {
    use windows::Win32::{
        Devices::Display::{
            DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_MODE_INFO,
            DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
            DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo,
            GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
        },
        Foundation::ERROR_SUCCESS,
        Graphics::Gdi::{GetMonitorInfoW, MONITORINFO, MONITORINFOEXW},
    };

    // 1. HMONITOR -> GDI device name (e.g. `\\.\DISPLAY1`).
    let mut monitor_info = MONITORINFOEXW::default();
    monitor_info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // `GetMonitorInfoW` takes a `*mut MONITORINFO`; the `EXW` variant is layout-compatible (it starts with
    // `MONITORINFO`) and reports `cbSize`.
    let lpmi = std::ptr::from_mut(&mut monitor_info).cast::<MONITORINFO>();
    // SAFETY: `lpmi` points at a live `MONITORINFOEXW` with `cbSize` set, which bounds the write; an invalid
    // `hmonitor` just fails (handled below).
    let got_info = unsafe { GetMonitorInfoW(hmonitor, lpmi) };
    if !got_info.as_bool() {
        return None;
    }
    let gdi_device_name = monitor_info.szDevice;

    // 2. Enumerate the active DisplayConfig paths.
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    // SAFETY: both out-params are live `u32`s; the call only writes the required buffer sizes into them.
    if unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
    } != ERROR_SUCCESS
    {
        return None;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    // SAFETY: `paths`/`modes` are sized to the counts reported above and passed with those counts, bounding the
    // writes.
    if unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    } != ERROR_SUCCESS
    {
        return None;
    }

    // 3. Match the path whose source is this monitor, then read its target's SDR white level.
    //    `DisplayConfigGetDeviceInfo` returns a WIN32 code as `i32` (`0` == `ERROR_SUCCESS`).
    for path in paths.iter().take(path_count as usize) {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        source.header.adapterId = path.sourceInfo.adapterId;
        source.header.id = path.sourceInfo.id;
        // SAFETY: `source` is live with `header.type`/`header.size` set, which bounds the call's access to that
        // struct.
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != ERROR_SUCCESS.0 as i32 {
            continue;
        }
        if source.viewGdiDeviceName != gdi_device_name {
            continue;
        }

        let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
        white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
        white.header.size = size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
        white.header.adapterId = path.targetInfo.adapterId;
        white.header.id = path.targetInfo.id;
        // SAFETY: `white` is live with `header.type`/`header.size` set, which bounds the call's access to that
        // struct.
        if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } != ERROR_SUCCESS.0 as i32 {
            return None;
        }
        // `SDRWhiteLevel` encodes nits as `(nits / 80) * 1000`; `0` means the OS reported nothing usable.
        return (white.SDRWhiteLevel > 0).then(|| white.SDRWhiteLevel as f32 * 80.0 / 1000.0);
    }
    None
}
