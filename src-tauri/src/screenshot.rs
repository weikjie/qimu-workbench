//! 截图子系统。
//!
//! 与 Electron 版本的主要性能差异：
//! * 只抓取光标所在的那块屏幕，不再为每块屏幕各开一个渲染进程；
//! * 用 Windows Graphics Capture 直接拿到 GPU 纹理，不再经过
//!   `desktopCapturer` → PNG 编码 → `nativeImage` 解码的三次搬运；
//! * 冻结帧以 BMP 头部 + 原始 BGRA 的形式交给 WebView2，Rust 侧零编码；
//! * D3D11 设备在整个进程生命周期内复用，省掉每次截图 20–40ms 的设备初始化。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use tauri::http::{header, Response, StatusCode};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use uuid::Uuid;

use crate::model::{
    OpenResult, Rect, ScreenshotActionResult, ScreenshotDisplayInfo, ScreenshotFinishInput,
    ScreenshotOverlayContext, ScreenshotPinActionInput, ScreenshotPinActionResult,
    ScreenshotPinContext, ScreenshotPinMoveInput, ScreenshotPinZoomInput,
    ScreenshotPinZoomResult, ScreenshotSessionInfo,
};
use crate::screenshot_capture::{capture_monitor, MonitorTarget};

pub const FRAME_SCHEME: &str = "qimu-shot";
const OVERLAY_LABEL_PREFIX: &str = "shot-";
const PIN_LABEL_PREFIX: &str = "pin-";

/// 一张冻结帧：BGRA 原始像素，行紧密排列。
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// 把 BGRA 包装成 32bpp 的 BMP：只加 54 字节头部，像素一个字节都不动。
/// WebView2 的图片解码器在后台线程解 BMP，比 Rust 里编 PNG 快一个数量级。
fn frame_to_bmp(frame: &Frame) -> Vec<u8> {
    let image_size = frame.bgra.len();
    let file_size = image_size + 54;
    let mut out = Vec::with_capacity(file_size);

    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // 保留
    out.extend_from_slice(&54u32.to_le_bytes()); // 像素数据偏移

    out.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER 大小
    out.extend_from_slice(&(frame.width as i32).to_le_bytes());
    // 负高度表示自上而下，正好匹配抓屏得到的行序。
    out.extend_from_slice(&(-(frame.height as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // 平面数
    out.extend_from_slice(&32u16.to_le_bytes()); // 每像素位数
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(image_size as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 水平 DPI
    out.extend_from_slice(&2835i32.to_le_bytes()); // 垂直 DPI
    out.extend_from_slice(&0u32.to_le_bytes()); // 调色板颜色数
    out.extend_from_slice(&0u32.to_le_bytes()); // 重要颜色数

    out.extend_from_slice(&frame.bgra);
    out
}

struct FrozenDisplay {
    info: ScreenshotDisplayInfo,
    frame: Arc<Frame>,
}

struct Session {
    id: String,
    display: FrozenDisplay,
    overlay: Option<tauri::WebviewWindow>,
}

struct PinRecord {
    png: Vec<u8>,
    base_width: f64,
    base_height: f64,
    scale: f64,
}

#[derive(Default)]
pub struct ScreenshotState {
    session: Mutex<Option<Session>>,
    busy: Mutex<bool>,
    shortcut: Mutex<Option<String>>,
    pins: Mutex<HashMap<String, PinRecord>>,
}

impl ScreenshotState {
    pub fn set_shortcut(&self, label: Option<String>) {
        if let Ok(mut shortcut) = self.shortcut.lock() {
            *shortcut = label;
        }
    }

    pub fn shortcut_label(&self) -> Option<String> {
        self.shortcut.lock().ok().and_then(|value| value.clone())
    }

    fn clear_session(&self) {
        if let Ok(mut session) = self.session.lock() {
            if let Some(current) = session.take() {
                if let Some(overlay) = current.overlay {
                    let _ = overlay.close();
                }
            }
        }
    }
}

/// 打开一次截图。tray 菜单、全局快捷键和前端 F1 都走这里。
pub fn start(app: &AppHandle) -> OpenResult {
    let state = app.state::<ScreenshotState>();

    // 已经开着就把它提到前面。
    if let Ok(session) = state.session.lock() {
        if let Some(current) = session.as_ref() {
            if let Some(overlay) = &current.overlay {
                let _ = overlay.set_focus();
                let _ = overlay.show();
            }
            return OpenResult::ok();
        }
    }

    {
        let mut busy = match state.busy.lock() {
            Ok(busy) => busy,
            Err(_) => return OpenResult::fail("截图状态异常。"),
        };
        if *busy {
            return OpenResult::ok();
        }
        *busy = true;
    }

    let result = start_inner(app);
    if let Ok(mut busy) = state.busy.lock() {
        *busy = false;
    }
    if !result.ok {
        state.clear_session();
    }
    result
}

fn start_inner(app: &AppHandle) -> OpenResult {
    let (target, monitors) = match active_monitor(app) {
        Ok(value) => value,
        Err(message) => return OpenResult::fail(message),
    };

    let started = Instant::now();
    let frame = match capture_monitor(&target) {
        Ok(frame) => frame,
        Err(message) => return OpenResult::fail(message),
    };
    crate::store::log_info(format!(
        "captured {}x{} in {:?}",
        frame.width,
        frame.height,
        started.elapsed()
    ));

    let scale = target.scale_factor.max(0.5);
    let info = ScreenshotDisplayInfo {
        id: target.index as i64,
        width: (target.width as f64) / scale,
        height: (target.height as f64) / scale,
        scale_factor: scale,
        bounds: Rect {
            x: (target.x as f64) / scale,
            y: (target.y as f64) / scale,
            width: (target.width as f64) / scale,
            height: (target.height as f64) / scale,
        },
        image_width: frame.width,
        image_height: frame.height,
    };

    let session_id = Uuid::new_v4().to_string();
    let label = format!("{OVERLAY_LABEL_PREFIX}{}", &session_id[..8]);
    let query = format!("?session={session_id}&display={}", target.index);
    let state = app.state::<ScreenshotState>();

    let overlay = match build_on_main(app, {
        let label = label.clone();
        let query = query.clone();
        let info = info.clone();
        move |handle| {
            WebviewWindowBuilder::new(&handle, &label, WebviewUrl::App(format!("shot.html{query}").into()))
                .title("截图")
                .decorations(false)
                .transparent(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .resizable(false)
                .maximizable(false)
                .minimizable(false)
                .focused(true)
                .visible(false)
                .position(info.bounds.x, info.bounds.y)
                .inner_size(info.width, info.height)
                .build()
        }
    }) {
        Ok(window) => window,
        Err(error) => return OpenResult::fail(format!("无法打开截图窗口：{error}")),
    };

    // 全屏浮层如果带上系统窗口过渡动画，会先「从小放大」再铺满屏幕；截屏要瞬时出现。
    disable_dwm_transitions(&overlay);

    // 先按逻辑坐标粗放，再用客户区真实原点精确对齐（消掉不可见边框与 DPI 取整）。
    let _ = overlay.set_position(tauri::LogicalPosition::new(info.bounds.x, info.bounds.y));
    let _ = overlay.set_size(tauri::LogicalSize::new(info.width, info.height));
    align_client_to(&overlay, target.x, target.y);

    let overlay_label = overlay.label().to_string();
    let state_handle = app.clone();
    overlay.on_window_event(move |event| {
        if !matches!(
            event,
            tauri::WindowEvent::Destroyed | tauri::WindowEvent::CloseRequested { .. }
        ) {
            return;
        }
        let state = state_handle.state::<ScreenshotState>();
        let Ok(mut session) = state.session.lock() else {
            return;
        };
        let should_clear = match session.as_ref() {
            Some(current) => current
                .overlay
                .as_ref()
                .map(|window| window.label() == overlay_label)
                .unwrap_or(false),
            None => false,
        };
        if should_clear {
            session.take();
        }
    });

    let fallback = overlay.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(3000));
        if fallback
            .is_visible()
            .map(|visible| !visible)
            .unwrap_or(false)
        {
            crate::store::log_warn("overlay never reported ready, forcing visible");
            let _ = fallback.show();
            let _ = fallback.set_focus();
        }
    });

    if let Ok(mut session) = state.session.lock() {
        *session = Some(Session {
            id: session_id,
            display: FrozenDisplay {
                info,
                frame: Arc::new(frame),
            },
            overlay: Some(overlay),
        });
    }

    let _ = monitors;
    OpenResult::ok()
}

/// 光标所在显示器的抓取参数，以及当前所有显示器（保留给后续多屏扩展）。
fn active_monitor(app: &AppHandle) -> Result<(MonitorTarget, usize), String> {
    let cursor = cursor_position()?;
    let target = monitor_target_at(cursor)?;

    let monitors = app.available_monitors().unwrap_or_default();
    // 用物理左上角把 Tauri 的显示器列表和 Win32 的 HMONITOR 对上。
    let matched = monitors.iter().position(|monitor| {
        let position = monitor.position();
        position.x == target.x && position.y == target.y
    });
    let mut target = target;
    if let Some(index) = matched {
        target.index = index;
        if let Some(monitor) = monitors.get(index) {
            if monitor.scale_factor() > 0.0 {
                target.scale_factor = monitor.scale_factor();
            }
        }
    }
    Ok((target, monitors.len()))
}

pub fn handle_protocol(app: &AppHandle, request: tauri::http::Request<Vec<u8>>) -> Response<Vec<u8>> {
    let path = request.uri().path().trim_start_matches('/');
    let mut parts = path.split('/');
    let kind = parts.next().unwrap_or_default();
    let session_id = parts.next().unwrap_or_default();
    let display_id: i64 = parts.next().unwrap_or("0").parse().unwrap_or(0);

    if kind != "frame" {
        return not_found();
    }

    let state = app.state::<ScreenshotState>();
    let frame = {
        let session = match state.session.lock() {
            Ok(session) => session,
            Err(_) => return not_found(),
        };
        let Some(current) = session.as_ref() else {
            return not_found();
        };
        if current.id != session_id || current.display.info.id != display_id {
            return not_found();
        }
        Arc::clone(&current.display.frame)
    };

    let body = frame_to_bmp(&frame);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/bmp")
        .header(header::CACHE_CONTROL, "no-store")
        // 关键：浮层要把这张图画进 canvas 再导出 PNG，
        // 跨源图片会把 canvas 标记为 tainted，必须给 CORS 头。
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(body)
        .unwrap_or_else(|_| not_found())
}

fn not_found() -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Vec::new())
        .expect("empty response")
}

// ------------------------------------------------------------------ 命令

pub fn overlay_context(
    app: &AppHandle,
    session_id: &str,
    display_id: i64,
) -> Option<ScreenshotOverlayContext> {
    let state = app.state::<ScreenshotState>();
    let session = state.session.lock().ok()?;
    let current = session.as_ref()?;
    if current.id != session_id || current.display.info.id != display_id {
        return None;
    }
    crate::store::log_info(format!(
        "overlay_context served session={session_id} display={display_id}"
    ));
    Some(ScreenshotOverlayContext {
        session: ScreenshotSessionInfo {
            id: current.id.clone(),
            displays: vec![current.display.info.clone()],
            active_display_id: current.display.info.id,
        },
        display: current.display.info.clone(),
        image_url: format!(
            "http://{FRAME_SCHEME}.localhost/frame/{}/{}",
            current.id, current.display.info.id
        ),
    })
}

pub fn overlay_ready(app: &AppHandle, session_id: &str, display_id: i64) {
    let state = app.state::<ScreenshotState>();
    let session = match state.session.lock() {
        Ok(session) => session,
        Err(_) => return,
    };
    let Some(current) = session.as_ref() else {
        return;
    };
    if current.id != session_id || current.display.info.id != display_id {
        return;
    }
    crate::store::log_info(format!("overlay_ready {session_id}"));
    if let Some(overlay) = &current.overlay {
        let _ = overlay.show();
        let _ = overlay.set_focus();
        let _ = overlay.set_always_on_top(true);
    }
}

pub fn cancel(app: &AppHandle, session_id: &str) {
    let state = app.state::<ScreenshotState>();
    {
        let session = match state.session.lock() {
            Ok(session) => session,
            Err(_) => return,
        };
        match session.as_ref() {
            Some(current) if current.id == session_id => {}
            _ => return,
        }
    }
    state.clear_session();
}

pub fn lock_display(_app: &AppHandle, _session_id: &str, _display_id: i64) {
    // 只抓光标所在屏幕，没有其它浮层需要关闭。
}

pub fn finish(app: &AppHandle, input: ScreenshotFinishInput) -> ScreenshotActionResult {
    let png = match base64::engine::general_purpose::STANDARD.decode(input.png.as_bytes()) {
        Ok(bytes) => bytes,
        Err(_) => {
            return ScreenshotActionResult {
                ok: false,
                message: Some("截图数据无效。".to_string()),
                canceled: None,
                file_path: None,
            }
        }
    };

    let result = match input.action.as_str() {
        "copy" => copy_image_to_clipboard(&png),
        "save" => save_with_dialog(app, &png),
        "pin" => open_pin(app, &png, &input.selection, input.display_id),
        _ => ScreenshotActionResult {
            ok: false,
            message: Some("未知的截图操作。".to_string()),
            canceled: None,
            file_path: None,
        },
    };

    if result.ok || result.canceled != Some(true) {
        if let Ok(mut session) = app.state::<ScreenshotState>().session.lock() {
            if let Some(current) = session.as_ref() {
                if current.id == input.session_id {
                    if let Some(overlay) = &current.overlay {
                        let _ = overlay.close();
                    }
                }
            }
            session.take();
        }
    }
    result
}

fn copy_image_to_clipboard(png: &[u8]) -> ScreenshotActionResult {
    let decoded = match image::load_from_memory(png) {
        Ok(image) => image.to_rgba8(),
        Err(error) => {
            return ScreenshotActionResult {
                ok: false,
                message: Some(format!("图片解码失败：{error}")),
                canceled: None,
                file_path: None,
            }
        }
    };
    let (width, height) = decoded.dimensions();

    match arboard::Clipboard::new().and_then(|mut clipboard| {
        clipboard.set_image(arboard::ImageData {
            width: width as usize,
            height: height as usize,
            bytes: std::borrow::Cow::Owned(decoded.into_raw()),
        })
    }) {
        Ok(()) => ScreenshotActionResult {
            ok: true,
            message: None,
            canceled: None,
            file_path: None,
        },
        Err(error) => ScreenshotActionResult {
            ok: false,
            message: Some(format!("复制到剪贴板失败：{error}")),
            canceled: None,
            file_path: None,
        },
    }
}

fn suggested_file_name() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let total = now.as_secs();
    let days = total / 86_400;
    let seconds_of_day = total % 86_400;
    let (year, month, day) = crate::store::civil_from_days(days as i64);
    format!(
        "栖木截图-{year:04}{month:02}{day:02}-{:02}{:02}{:02}.png",
        seconds_of_day / 3600,
        (seconds_of_day % 3600) / 60,
        seconds_of_day % 60
    )
}

fn save_with_dialog(app: &AppHandle, png: &[u8]) -> ScreenshotActionResult {
    use tauri_plugin_dialog::DialogExt;

    let (sender, receiver) = std::sync::mpsc::channel();
    app.dialog()
        .file()
        .set_title("保存截图")
        .set_file_name(suggested_file_name())
        .add_filter("PNG 图片", &["png"])
        .save_file(move |path| {
            let _ = sender.send(path);
        });

    let picked = match receiver.recv_timeout(Duration::from_secs(600)) {
        Ok(path) => path,
        Err(_) => {
            return ScreenshotActionResult {
                ok: false,
                message: Some("保存对话框没有响应。".to_string()),
                canceled: None,
                file_path: None,
            }
        }
    };

    let Some(path) = picked else {
        return ScreenshotActionResult {
            ok: false,
            message: None,
            canceled: Some(true),
            file_path: None,
        };
    };

    let mut target = match path.into_path() {
        Ok(path) => path,
        Err(error) => {
            return ScreenshotActionResult {
                ok: false,
                message: Some(format!("保存路径无效：{error}")),
                canceled: None,
                file_path: None,
            }
        }
    };
    if target.extension().is_none() {
        target.set_extension("png");
    }

    match std::fs::write(&target, png) {
        Ok(()) => ScreenshotActionResult {
            ok: true,
            message: None,
            canceled: None,
            file_path: Some(target.display().to_string()),
        },
        Err(error) => ScreenshotActionResult {
            ok: false,
            message: Some(format!("保存截图失败：{error}")),
            canceled: None,
            file_path: None,
        },
    }
}

fn open_pin(
    app: &AppHandle,
    png: &[u8],
    selection: &Rect,
    display_id: i64,
) -> ScreenshotActionResult {
    let (width, height, scale, origin_x, origin_y) = {
        let state = app.state::<ScreenshotState>();
        let info = state
            .session
            .lock()
            .ok()
            .and_then(|session| session.as_ref().map(|current| current.display.info.clone()));
        match info {
            Some(info) if info.id == display_id => (
                selection.width,
                selection.height,
                info.scale_factor,
                info.bounds.x,
                info.bounds.y,
            ),
            _ => (selection.width, selection.height, 1.0, 0.0, 0.0),
        }
    };

    let pin_id = Uuid::new_v4().to_string();
    let label = format!("{PIN_LABEL_PREFIX}{}", &pin_id[..8]);
    let x = origin_x + selection.x;
    let y = origin_y + selection.y;

    let window = match build_on_main(app, {
        let label = label.clone();
        let pin_id = pin_id.clone();
        move |handle| {
            WebviewWindowBuilder::new(&handle, &label, WebviewUrl::App(format!("pin.html?mode=pin&pin={pin_id}").into()))
                .title("贴图")
                .decorations(false)
                .transparent(true)
                .always_on_top(true)
                .skip_taskbar(true)
                .resizable(false)
                .maximizable(false)
                .minimizable(false)
                .shadow(true)
                .focused(true)
                .visible(false)
                .position(x, y)
                .inner_size(width.max(16.0), height.max(16.0))
                .build()
        }
    }) {
        Ok(window) => window,
        Err(error) => {
            return ScreenshotActionResult {
                ok: false,
                message: Some(format!("无法打开贴图窗口：{error}")),
                canceled: None,
                file_path: None,
            }
        }
    };

    disable_dwm_transitions(&window);

    if let Ok(mut pins) = app.state::<ScreenshotState>().pins.lock() {
        pins.insert(
            pin_id.clone(),
            PinRecord {
                png: png.to_vec(),
                base_width: width.max(16.0),
                base_height: height.max(16.0),
                scale: 1.0,
            },
        );
    }

    // 贴图也是无边框窗口，同样需要按客户区对齐到选区位置。
    align_client_to(
        &window,
        (x * scale).round() as i32,
        (y * scale).round() as i32,
    );

    let handle = app.clone();
    let pin_key = pin_id.clone();
    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed | tauri::WindowEvent::CloseRequested { .. }) {
            if let Ok(mut pins) = handle.state::<ScreenshotState>().pins.lock() {
                pins.remove(&pin_key);
            }
        }
    });

    ScreenshotActionResult {
        ok: true,
        message: None,
        canceled: None,
        file_path: None,
    }
}

pub fn pin_context(app: &AppHandle, id: &str) -> Option<ScreenshotPinContext> {
    let state = app.state::<ScreenshotState>();
    let snapshot = {
        let pins = state.pins.lock().ok()?;
        match pins.get(id) {
            Some(record) => Some((
                record.base_width,
                record.base_height,
                record.scale,
                record.png.clone(),
            )),
            None => None,
        }
    };

    let Some((base_width, base_height, scale, png)) = snapshot else {
        // 前端拿不到数据时会卡在空白窗口，这里直接收掉。
        close_pin_window(app, id);
        return None;
    };

    // 数据拿到了，可以把透明贴图窗口显示出来。
    if let Some(window) = pin_window(app, id) {
        let _ = window.show();
        let _ = window.set_focus();
    }
    Some(ScreenshotPinContext {
        id: id.to_string(),
        width: base_width,
        height: base_height,
        scale,
        png: base64::engine::general_purpose::STANDARD.encode(&png),
    })
}

pub fn pin_action(app: &AppHandle, input: ScreenshotPinActionInput) -> ScreenshotPinActionResult {
    let png = {
        let state = app.state::<ScreenshotState>();
        let pins = match state.pins.lock() {
            Ok(pins) => pins,
            Err(_) => {
                return ScreenshotPinActionResult {
                    ok: false,
                    message: Some("贴图状态异常。".to_string()),
                    canceled: None,
                    file_path: None,
                }
            }
        };
        pins.get(&input.id).map(|record| record.png.clone())
    };

    match input.action.as_str() {
        "close" => {
            close_pin_window(app, &input.id);
            ScreenshotPinActionResult {
                ok: true,
                message: None,
                canceled: None,
                file_path: None,
            }
        }
        "copy" => {
            let Some(png) = png else {
                return ScreenshotPinActionResult {
                    ok: false,
                    message: Some("贴图已经关闭。".to_string()),
                    canceled: None,
                    file_path: None,
                };
            };
            let result = copy_image_to_clipboard(&png);
            ScreenshotPinActionResult {
                ok: result.ok,
                message: result.message,
                canceled: None,
                file_path: None,
            }
        }
        "save" => {
            let Some(png) = png else {
                return ScreenshotPinActionResult {
                    ok: false,
                    message: Some("贴图已经关闭。".to_string()),
                    canceled: None,
                    file_path: None,
                };
            };
            let result = save_with_dialog(app, &png);
            ScreenshotPinActionResult {
                ok: result.ok,
                message: result.message,
                canceled: result.canceled,
                file_path: result.file_path,
            }
        }
        _ => ScreenshotPinActionResult {
            ok: false,
            message: Some("未知的贴图操作。".to_string()),
            canceled: None,
            file_path: None,
        },
    }
}

fn pin_window(app: &AppHandle, id: &str) -> Option<tauri::WebviewWindow> {
    let label = format!("{PIN_LABEL_PREFIX}{}", &id[..8.min(id.len())]);
    app.get_webview_window(&label)
}

fn close_pin_window(app: &AppHandle, id: &str) {
    if let Some(window) = pin_window(app, id) {
        let _ = window.close();
    }
    if let Ok(mut pins) = app.state::<ScreenshotState>().pins.lock() {
        pins.remove(id);
    }
}

pub fn pin_move(app: &AppHandle, input: ScreenshotPinMoveInput) {
    if let Some(window) = pin_window(app, &input.id) {
        let _ = window.set_position(tauri::LogicalPosition::new(input.x, input.y));
    }
}

pub fn pin_zoom(app: &AppHandle, input: ScreenshotPinZoomInput) -> ScreenshotPinZoomResult {
    let scale = input.scale.clamp(0.25, 6.0);
    let (base_width, base_height) = {
        let state = app.state::<ScreenshotState>();
        let Ok(mut pins) = state.pins.lock() else {
            return ScreenshotPinZoomResult {
                ok: false,
                scale: None,
                width: None,
                height: None,
                message: Some("贴图状态异常。".to_string()),
            };
        };
        let Some(record) = pins.get_mut(&input.id) else {
            return ScreenshotPinZoomResult {
                ok: false,
                scale: None,
                width: None,
                height: None,
                message: Some("贴图已经关闭。".to_string()),
            };
        };
        record.scale = scale;
        (record.base_width, record.base_height)
    };

    let width = base_width * scale;
    let height = base_height * scale;
    if let Some(window) = pin_window(app, &input.id) {
        let _ = window.set_size(tauri::LogicalSize::new(width, height));
    }

    ScreenshotPinZoomResult {
        ok: true,
        scale: Some(scale),
        width: Some(width),
        height: Some(height),
        message: None,
    }
}

pub fn copy_text(text: &str) -> OpenResult {
    match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text.to_string())) {
        Ok(()) => OpenResult::ok(),
        Err(error) => OpenResult::fail(format!("复制到剪贴板失败：{error}")),
    }
}

// ------------------------------------------------------------------ 平台

#[cfg(windows)]
fn cursor_position() -> Result<(i32, i32), String> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.map_err(|error| format!("无法读取光标位置：{error}"))?;
    Ok((point.x, point.y))
}

#[cfg(not(windows))]
fn cursor_position() -> Result<(i32, i32), String> {
    Err("当前平台暂不支持截图。".to_string())
}

#[cfg(windows)]
fn monitor_target_at((x, y): (i32, i32)) -> Result<MonitorTarget, String> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };

    let point = POINT { x, y };
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_invalid() {
        return Err("没有找到光标所在的屏幕。".to_string());
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return Err("无法读取屏幕信息。".to_string());
    }

    let rect = info.rcMonitor;
    Ok(MonitorTarget {
        index: 0,
        x: rect.left,
        y: rect.top,
        width: (rect.right - rect.left).max(1) as u32,
        height: (rect.bottom - rect.top).max(1) as u32,
        scale_factor: 1.0,
    })
}

#[cfg(not(windows))]
fn monitor_target_at(_point: (i32, i32)) -> Result<MonitorTarget, String> {
    Err("当前平台暂不支持截图。".to_string())
}

/// Windows 会给新显示的窗口加 DWM 过渡动画（全屏浮层表现为从小放大 + 淡入）。
/// 截图浮层和贴图都要「瞬间出现」，所以按窗口关掉这层过渡。
fn disable_dwm_transitions(window: &tauri::WebviewWindow) {
    #[cfg(windows)]
    {
        use windows::core::BOOL;
        use windows::Win32::Graphics::Dwm::{
            DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED,
        };

        let Ok(hwnd) = window.hwnd() else {
            return;
        };
        let disabled = BOOL(1);
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                &disabled as *const BOOL as *const std::ffi::c_void,
                std::mem::size_of::<BOOL>() as u32,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window;
    }
}

/// 无边框窗口在 Windows 上仍带不可见的 resize 边框（实测左侧 8px、底部 8px），
/// 直接按外框坐标定位会让冻结帧整体偏移几像素。这里读客户区真实屏幕原点，
/// 把窗口挪到「客户区左上角正好落在目标点」。
fn align_client_to(window: &tauri::WebviewWindow, target_x: i32, target_y: i32) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::ClientToScreen;

        let Ok(hwnd) = window.hwnd() else {
            return;
        };
        let mut point = POINT::default();
        if !unsafe { ClientToScreen(hwnd, &mut point) }.as_bool() {
            return;
        }
        let dx = target_x - point.x;
        let dy = target_y - point.y;
        if dx == 0 && dy == 0 {
            return;
        }
        if let Ok(position) = window.outer_position() {
            let _ = window.set_position(tauri::PhysicalPosition::new(
                position.x + dx,
                position.y + dy,
            ));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (window, target_x, target_y);
    }
}

/// Tauri 要求窗口在事件循环线程上创建，这里把创建调度过去并等结果。
fn build_on_main<F>(app: &AppHandle, build: F) -> Result<tauri::WebviewWindow, String>
where
    F: FnOnce(AppHandle) -> tauri::Result<tauri::WebviewWindow> + Send + 'static,
{
    let (sender, receiver) = std::sync::mpsc::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let _ = sender.send(build(handle).map_err(|error| error.to_string()));
    })
    .map_err(|error| error.to_string())?;
    receiver
        .recv_timeout(Duration::from_secs(10))
        .map_err(|error| error.to_string())?
}

/// 会话已经结束时，把还挂着的截图浮层收掉，避免留下黑屏窗口。
pub fn close_orphan_overlay(app: &AppHandle) {
    for (label, window) in app.webview_windows() {
        if label.starts_with(OVERLAY_LABEL_PREFIX) {
            let _ = window.close();
        }
    }
}
