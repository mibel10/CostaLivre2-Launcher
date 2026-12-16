//! Windows desktop inventory. Only the explicit video test creates a GL context.
//! The driver-facing calls run in short-lived children, never on Slint's event loop.
use super::{GIB, clean_value, run, software_renderer, vk_devices};
use std::{
    ffi::{CStr, OsString, c_void},
    io::{Read, Seek, Write},
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{FreeLibrary, HMODULE, S_FALSE},
        Graphics::{
            Dxgi::{
                CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIDevice,
                IDXGIFactory1,
            },
            Gdi::{GetDC, ReleaseDC},
            OpenGL::*,
        },
        System::{
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
            SystemInformation::{
                GetNativeSystemInfo, GetSystemDirectoryW, GlobalMemoryStatusEx, MEMORYSTATUSEX,
                PROCESSOR_ARCHITECTURE_AMD64, PROCESSOR_ARCHITECTURE_ARM64,
                PROCESSOR_ARCHITECTURE_INTEL, SYSTEM_INFO,
            },
        },
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP},
    },
    core::{GUID, HRESULT, Interface, PCWSTR, s, w},
};

const DXGI: &str = "--cl2-preflight-dxgi";
const WGL: &str = "--cl2-preflight-wgl";
const PREFIX: &str = "cl2-video-v1\n";

fn machine_value(path: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut text = [0u16; 256];
    let mut bytes = size_of_val(&text) as u32;
    // UTF-16 constants, a bounded buffer and no access to a user hive.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            path,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let n = text.iter().position(|ch| *ch == 0)?;
    let label = clean_value(&String::from_utf16(&text[..n]).ok()?);
    (!label.is_empty()).then_some(label)
}

pub(super) fn basics() -> String {
    let mut info = SYSTEM_INFO::default();
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let arch = unsafe {
        GetNativeSystemInfo(&mut info);
        match info.Anonymous.Anonymous.wProcessorArchitecture {
            PROCESSOR_ARCHITECTURE_AMD64 => "x86_64",
            PROCESSOR_ARCHITECTURE_INTEL => "x86",
            PROCESSOR_ARCHITECTURE_ARM64 => "ARM64",
            _ => "arquitetura não identificada",
        }
    };
    let ram = unsafe { GlobalMemoryStatusEx(&mut mem) }
        .ok()
        .filter(|_| mem.ullTotalPhys > 0)
        .map(|_| mem.ullTotalPhys as f64 / GIB);
    let cpu = machine_value(
        w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"),
        w!("ProcessorNameString"),
    )
    .unwrap_or_else(|| "modelo não verificado".into());
    let build = machine_value(
        w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
        w!("CurrentBuildNumber"),
    )
    .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
    .map(|v| format!(" build {v}"))
    .unwrap_or_default();
    let amount = ram
        .map(|n| format!("{n:.1} GiB visíveis ao sistema"))
        .unwrap_or_else(|| "não verificada".into());
    let preset = if ram.is_some_and(|n| n < 5.) {
        "\nPouca RAM: comece no perfil Leve do launcher, 720p e texturas baixas. Não é previsão de FPS."
    } else {
        ""
    };
    format!("Windows{build} · {arch}\nCPU: {cpu}\nRAM: {amount}.{preset}")
}

// Use only the system DLL; no new dependency on d3d12.dll on older Windows.
// D3D12CreateDevice with ppDevice=NULL returns S_FALSE if creation is supported.
// This is not a successful frame, and is not inferred from a DLL or D3D11 level.
struct Runtime(HMODULE);
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}
impl Runtime {
    fn probe(&self, adapter: &IDXGIAdapter1) -> Option<&'static str> {
        const IID_DEVICE: GUID = GUID::from_u128(0x189819f1_1db6_4b57_be54_1821339b85f7);
        type Probe =
            unsafe extern "system" fn(*mut c_void, i32, *const GUID, *mut *mut c_void) -> HRESULT;
        // ABI from d3d12.h: IUnknown*, D3D_FEATURE_LEVEL, REFIID, void**.
        let symbol = unsafe { GetProcAddress(self.0, s!("D3D12CreateDevice")) }?;
        let create =
            unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, Probe>(symbol) };
        [
            (0xc200, "12_2"),
            (0xc100, "12_1"),
            (0xc000, "12_0"),
            (0xb100, "11_1"),
            (0xb000, "11_0"),
        ]
        .into_iter()
        .find_map(|(level, name)| {
            let code =
                unsafe { create(adapter.as_raw(), level, &IID_DEVICE, std::ptr::null_mut()) };
            (code == S_FALSE).then_some(name)
        })
    }
}

fn dxgi() -> Option<String> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    let d3d12 = unsafe { LoadLibraryExW(w!("d3d12.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
        .ok()
        .map(Runtime);
    let mut entries = Vec::new();
    for i in 0..8 {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let n = desc
            .Description
            .iter()
            .position(|v| *v == 0)
            .unwrap_or(desc.Description.len());
        let name = clean_value(&String::from_utf16_lossy(&desc.Description[..n]));
        let vendor = match desc.VendorId {
            0x8086 => "Intel".into(),
            0x1002 => "AMD".into(),
            0x10de => "NVIDIA".into(),
            id => format!("PCI {id:04x}"),
        };
        let mode =
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || software_renderer(&name) {
                "software"
            } else {
                "sem marca de software no DXGI"
            };
        // IDXGIDevice returns the D3D9 user-mode driver version; on legacy
        // WDDM this can differ from D3D11/D3D12 or the driver package.
        let driver = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }
            .ok()
            .filter(|v| *v != 0)
            .map(|v| {
                format!(
                    "{}.{}.{}.{}",
                    (v >> 48) & 65535,
                    (v >> 32) & 65535,
                    (v >> 16) & 65535,
                    v & 65535
                )
            })
            .unwrap_or_else(|| "não verificado".into());
        let feature = d3d12
            .as_ref()
            .and_then(|d| d.probe(&adapter))
            .map(|n| format!("consulta FL {n} aceita"))
            .unwrap_or_else(|| "não confirmado".into());
        entries.push(format!("GPU {i}: {name} ({vendor}, {mode}). VRAM dedicada: {} MiB; memória compartilhável: {} MiB. Driver UMD D3D9: {driver}. D3D12: {feature}.",
            desc.DedicatedVideoMemory / (1<<20), desc.SharedSystemMemory / (1<<20)));
    }
    (!entries.is_empty()).then(|| entries.join("\n"))
}

fn wgl() -> Option<String> {
    // A private, hidden window on this short-lived worker thread. Keep every
    // failure local to the helper; release context, DC and window in this order.
    unsafe {
        let window = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            8,
            8,
            None,
            None,
            None,
            None,
        )
        .ok()?;
        let dc = GetDC(Some(window));
        let result = (|| {
            if dc.is_invalid() {
                return None;
            }
            let format = PIXELFORMATDESCRIPTOR {
                nSize: size_of::<PIXELFORMATDESCRIPTOR>() as u16,
                nVersion: 1,
                dwFlags: PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL,
                iPixelType: PFD_TYPE_RGBA,
                cColorBits: 24,
                ..Default::default()
            };
            let index = ChoosePixelFormat(dc, &format);
            if index == 0 {
                return None;
            }
            SetPixelFormat(dc, index, &format).ok()?;
            let gl = wglCreateContext(dc).ok()?;
            let values = if wglMakeCurrent(dc, gl).is_ok() {
                let read = |key| {
                    let s = glGetString(key);
                    if s.is_null() {
                        return None;
                    }
                    let value = clean_value(&CStr::from_ptr(s.cast()).to_string_lossy());
                    (!value.is_empty()).then_some(value)
                };
                let values = read(GL_VERSION).zip(read(GL_RENDERER));
                let _ = wglMakeCurrent(Default::default(), Default::default());
                values
            } else {
                None
            };
            let _ = wglDeleteContext(gl);
            let (version, renderer) = values?;
            let mode =
                if software_renderer(&renderer) || renderer.eq_ignore_ascii_case("GDI Generic") {
                    "software"
                } else {
                    "aceleração não aferida"
                };
            Some(format!(
                "OpenGL (contexto WGL, não a versão máxima): {version}; {renderer} ({mode})."
            ))
        })();
        if !dc.is_invalid() {
            let _ = ReleaseDC(Some(window), dc);
        }
        let _ = DestroyWindow(window);
        result
    }
}

pub fn probe_child() -> Option<std::io::Result<()>> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next()?;
    if args.next().is_some() {
        return None;
    }
    let probe = match command.to_str()? {
        DXGI => dxgi(),
        WGL => wgl(),
        _ => return None,
    };
    // A failed probe must exit instead of opening another launcher window.
    Some(if let Some(result) = probe {
        std::io::stdout().write_all(format!("{PREFIX}{result}").as_bytes())
    } else {
        Err(std::io::Error::other("no result"))
    })
}

fn output(mut cmd: Command, size: u64, cancel: &AtomicBool) -> Option<String> {
    let mut file = tempfile::tempfile().ok()?;
    cmd.stdout(file.try_clone().ok()?)
        .stderr(Stdio::null())
        .creation_flags(0x08000000);
    let status = run(&mut cmd, Duration::from_secs(6), cancel).ok()??;
    if !status.success() {
        return None;
    }
    file.rewind().ok()?;
    let mut text = String::new();
    file.take(size + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= size).then_some(text)
}

fn probe(kind: &str, cancel: &AtomicBool) -> Option<String> {
    let mut cmd = Command::new(std::env::current_exe().ok()?);
    cmd.arg(kind);
    let result = output(cmd, 8192, cancel)?;
    let text = result.strip_prefix(PREFIX)?;
    (!text.is_empty()).then(|| text.to_owned())
}

pub(super) fn adapters(cancel: &AtomicBool) -> String {
    let graphics =
        probe(DXGI, cancel).unwrap_or_else(|| "GPU/D3D12: não verificados pelo DXGI.".into());
    let vk = (|| {
        // Do not execute arbitrary copies of vulkaninfo from the working directory.
        let mut dir = [0u16; 1024];
        let size = unsafe { GetSystemDirectoryW(Some(&mut dir)) } as usize;
        if !(1..dir.len()).contains(&size) {
            return None;
        }
        let binary = PathBuf::from(OsString::from_wide(&dir[..size])).join("vulkaninfo.exe");
        let mut cmd = Command::new(binary);
        cmd.arg("--summary");
        Some(vk_devices(&output(cmd, 96 * 1024, cancel)?))
    })()
    .unwrap_or_else(|| {
        "Vulkan: sem resultado do vulkaninfo do sistema. Não indica ausência de suporte.".into()
    });
    format!("{graphics}\n\n{vk}")
}

pub(super) fn gl(cancel: &AtomicBool) -> String {
    probe(WGL, cancel).unwrap_or_else(|| "OpenGL (WGL): não verificado.".into())
}
