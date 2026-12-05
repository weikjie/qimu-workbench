//! Windows Graphics Capture 抓屏。
//!
//! 只抓一块屏幕的一帧。D3D11 设备在整个进程里复用，因此第二次之后按 F1
//! 只剩下「建 capture item → 等一帧 → 读回 staging 纹理」的开销。

use crate::screenshot::Frame;

/// 一次抓取的目标：物理像素坐标与尺寸。
#[derive(Clone, Copy, Debug)]
pub struct MonitorTarget {
    pub index: usize,
    /// 物理左上角。
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
}

pub fn capture_monitor(target: &MonitorTarget) -> Result<Frame, String> {
    platform::capture(target)
}

/// 提前把 D3D11 设备建好，让第一次按 F1 也走热路径。
pub fn warm_up() {
    platform::warm_up()
}

#[cfg(windows)]
mod platform {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use windows::core::{factory, Interface};
    use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

    use super::MonitorTarget;
    use crate::screenshot::Frame;

    struct DeviceBundle {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        direct3d: IDirect3DDevice,
    }

    // D3D11 设备本身是线程安全的，抓取操作由外部串行化。
    unsafe impl Send for DeviceBundle {}
    unsafe impl Sync for DeviceBundle {}

    fn device_bundle() -> Result<&'static Mutex<Option<DeviceBundle>>, String> {
        static CACHE: OnceLock<Mutex<Option<DeviceBundle>>> = OnceLock::new();
        Ok(CACHE.get_or_init(|| Mutex::new(None)))
    }

    fn ensure_device() -> Result<DeviceBundle, String> {
        static INIT: OnceLock<()> = OnceLock::new();
        INIT.get_or_init(|| unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        });
        Ok(DeviceBundle::create()?)
    }

    impl DeviceBundle {
        fn create() -> Result<Self, String> {
            unsafe {
                let mut device: Option<ID3D11Device> = None;
                let mut context: Option<ID3D11DeviceContext> = None;
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .map_err(|error| format!("无法创建 D3D11 设备：{error}"))?;

                let device = device.ok_or_else(|| "显卡没有返回 D3D11 设备。".to_string())?;
                let context = context.ok_or_else(|| "显卡没有返回 D3D11 上下文。".to_string())?;

                let dxgi: IDXGIDevice = device
                    .cast()
                    .map_err(|error| format!("无法获取 DXGI 设备：{error}"))?;
                let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                    .map_err(|error| format!("无法创建 WinRT 设备：{error}"))?;
                let direct3d: IDirect3DDevice = inspectable
                    .cast()
                    .map_err(|error| format!("无法转换 WinRT 设备：{error}"))?;

                Ok(Self {
                    device,
                    context,
                    direct3d,
                })
            }
        }
    }

    /// 有缓存就复用，没有就建一个并缓存。
    fn with_bundle<T>(f: impl FnOnce(&DeviceBundle) -> Result<T, String>) -> Result<T, String> {
        let cache = device_bundle()?;
        let mut guard = cache
            .lock()
            .map_err(|_| "显卡设备状态异常。".to_string())?;
        if guard.is_none() {
            *guard = Some(ensure_device()?);
        }
        let bundle = guard.as_ref().expect("device bundle");
        f(bundle)
    }

    pub fn capture(target: &MonitorTarget) -> Result<Frame, String> {
        with_bundle(|bundle| capture_with(bundle, target))
    }

    pub fn warm_up() {
        let _ = with_bundle(|_| Ok(()));
    }

    fn capture_with(bundle: &DeviceBundle, target: &MonitorTarget) -> Result<Frame, String> {
        unsafe {
            let point = POINT {
                x: target.x,
                y: target.y,
            };
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            if monitor.is_invalid() {
                return Err("无法定位屏幕。".to_string());
            }

            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|error| format!("无法创建截图工厂：{error}"))?;
            let item: GraphicsCaptureItem = interop
                .CreateForMonitor(monitor)
                .map_err(|error| format!("系统拒绝了屏幕捕获：{error}"))?;

            let size = item
                .Size()
                .map_err(|error| format!("无法读取屏幕尺寸：{error}"))?;
            if size.Width <= 0 || size.Height <= 0 {
                return Err("屏幕尺寸无效。".to_string());
            }

            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &bundle.direct3d,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )
            .map_err(|error| format!("无法创建帧池：{error}"))?;
            let session = pool
                .CreateCaptureSession(&item)
                .map_err(|error| format!("无法创建捕获会话：{error}"))?;
            session
                .StartCapture()
                .map_err(|error| format!("无法开始捕获：{error}"))?;

            // 轮询首帧。通常 20–60ms，超时给足余量。
            let deadline = Instant::now() + Duration::from_millis(1200);
            let frame = loop {
                match pool.TryGetNextFrame() {
                    Ok(frame) => break frame,
                    Err(_) => {
                        if Instant::now() > deadline {
                            let _ = session.Close();
                            let _ = pool.Close();
                            return Err("等待屏幕画面超时。".to_string());
                        }
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
            };

            let result = read_frame(bundle, &frame);
            let _ = session.Close();
            let _ = pool.Close();
            drop(frame);
            result
        }
    }

    fn read_frame(
        bundle: &DeviceBundle,
        frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
    ) -> Result<Frame, String> {
        unsafe {
            let surface = frame
                .Surface()
                .map_err(|error| format!("无法读取帧表面：{error}"))?;
            let access: IDirect3DDxgiInterfaceAccess = surface
                .cast()
                .map_err(|error| format!("无法访问帧纹理：{error}"))?;
            let texture: ID3D11Texture2D = access
                .GetInterface()
                .map_err(|error| format!("无法取得 D3D11 纹理：{error}"))?;

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);

            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            desc.MiscFlags = 0;
            desc.MipLevels = 1;
            desc.ArraySize = 1;

            let mut staging: Option<ID3D11Texture2D> = None;
            bundle
                .device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .map_err(|error| format!("无法创建读回纹理：{error}"))?;
            let staging = staging.ok_or_else(|| "读回纹理创建失败。".to_string())?;

            let source: windows::Win32::Graphics::Direct3D11::ID3D11Resource = texture
                .cast()
                .map_err(|error| format!("纹理类型无效：{error}"))?;
            let destination: windows::Win32::Graphics::Direct3D11::ID3D11Resource = staging
                .cast()
                .map_err(|error| format!("纹理类型无效：{error}"))?;
            bundle.context.CopyResource(&destination, &source);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            bundle
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|error| format!("无法映射读回纹理：{error}"))?;

            let width = desc.Width;
            let height = desc.Height;
            let row_bytes = (width as usize) * 4;
            let row_pitch = mapped.RowPitch as usize;
            let mut pixels = vec![0u8; row_bytes * (height as usize)];

            if !mapped.pData.is_null() {
                let source = mapped.pData as *const u8;
                for row in 0..height as usize {
                    let src = source.add(row * row_pitch);
                    let dst = pixels.as_mut_ptr().add(row * row_bytes);
                    std::ptr::copy_nonoverlapping(src, dst, row_bytes);
                }
            } else {
                let _ = bundle.context.Unmap(&staging, 0);
                return Err("读回纹理映射失败。".to_string());
            }

            let _ = bundle.context.Unmap(&staging, 0);

            Ok(Frame {
                width,
                height,
                bgra: pixels,
            })
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::MonitorTarget;
    use crate::screenshot::Frame;

    pub fn capture(_target: &MonitorTarget) -> Result<Frame, String> {
        Err("当前平台暂不支持截图。".to_string())
    }

    pub fn warm_up() {}
}
