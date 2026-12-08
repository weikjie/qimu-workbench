//! 栖木工作台 · Tauri v2 主进程。

mod browsers;
mod images;
mod library;
mod model;
mod pdf;
mod screenshot;
mod screenshot_capture;
mod store;

use std::sync::Mutex;

use base64::Engine;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

use library::Library;
use model::*;
use screenshot::ScreenshotState;
use store::Store;

const EXTERNAL_ASSET_SCHEME: &str = "qimu-file";
const DOCUMENT_ASSET_HOST: &str = "doc";
const FILES_AVAILABLE_EVENT: &str = "files-available";

#[derive(Default)]
struct BrowserCache(Mutex<Option<Vec<BrowserInfo>>>);

fn cached_browsers(cache: &BrowserCache) -> Vec<BrowserInfo> {
    if let Ok(guard) = cache.0.lock() {
        if let Some(list) = guard.as_ref() {
            return list.clone();
        }
    }
    let detected = browsers::detect_browsers();
    if let Ok(mut guard) = cache.0.lock() {
        *guard = Some(detected.clone());
    }
    detected
}

fn collect_markdown_args(args: impl IntoIterator<Item = String>) -> Vec<std::path::PathBuf> {
    args.into_iter()
        .filter(|arg| !arg.starts_with('-'))
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_file())
        .collect()
}

// ------------------------------------------------------------------ 工作区

#[tauri::command]
async fn workspace_load(store: State<'_, Store>) -> Result<WorkspaceData, String> {
    store.load().await
}

#[tauri::command]
async fn workspace_save(store: State<'_, Store>, data: WorkspaceData) -> Result<(), String> {
    store.save(data).await
}

#[tauri::command]
fn browsers_list(cache: State<'_, BrowserCache>) -> Vec<BrowserInfo> {
    cached_browsers(&cache)
}

#[tauri::command]
fn open_link(url: String, browser_id: Option<String>) -> OpenResult {
    browsers::open_in_browser(&url, browser_id.as_deref())
}

#[tauri::command]
fn open_external(url: String) -> OpenResult {
    browsers::open_external(&url)
}

// ------------------------------------------------------------------ 文档（文件）

#[tauri::command]
fn documents_list(library: State<'_, Library>) -> Vec<DocumentInfo> {
    library.list()
}

#[tauri::command]
fn document_open(
    library: State<'_, Library>,
    path: String,
) -> Result<OpenedDocument, String> {
    let (info, content) = library.open(&path)?;
    Ok(OpenedDocument { info, content })
}

#[tauri::command]
async fn document_save(
    library: State<'_, Library>,
    path: String,
    content: String,
) -> Result<DocumentInfo, String> {
    library.save(&path, &content).await
}

#[tauri::command]
fn document_create(library: State<'_, Library>, name: String) -> Result<DocumentInfo, String> {
    library.create(&name)
}

#[tauri::command]
fn document_rename(
    library: State<'_, Library>,
    path: String,
    name: String,
) -> Result<DocumentInfo, String> {
    library.rename(&path, &name)
}

/// 只把文档从侧栏列表移除，磁盘上的 .md 和 .assets 目录原样保留。
#[tauri::command]
fn document_hide(library: State<'_, Library>, path: String) -> Result<(), String> {
    library.hide(&path)
}

#[tauri::command]
fn document_reveal(library: State<'_, Library>, path: String) -> OpenResult {
    library.reveal(&path)
}

#[tauri::command]
fn library_open_folder(library: State<'_, Library>) -> OpenResult {
    browsers::open_external(&library.root())
}

/// 系统（双击 / 命令行）排队的待打开文件。
#[tauri::command]
fn documents_take_pending(library: State<'_, Library>) -> Vec<String> {
    library.take_pending()
}

#[tauri::command]
fn images_save(
    library: State<'_, Library>,
    path: String,
    data: String,
) -> SavePastedImageResult {
    match base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) {
        Ok(bytes) => library.save_image(&path, &bytes),
        Err(_) => SavePastedImageResult {
            ok: false,
            message: Some("图片数据无效。".to_string()),
            relative_path: None,
            file_name: None,
        },
    }
}

#[tauri::command]
fn clipboard_copy_text(text: String) -> OpenResult {
    screenshot::copy_text(&text)
}

// ------------------------------------------------------------------ 导出

/// 把前端渲染好的 HTML 导出成 PDF：弹保存对话框 → 隐藏窗口渲染 → WebView2 PrintToPdf。
#[tauri::command]
async fn document_export_pdf(
    app: AppHandle,
    title: String,
    html: String,
) -> Result<PdfExportResult, String> {
    tauri::async_runtime::spawn_blocking(move || pdf::export(&app, &title, html))
        .await
        .map_err(|error| error.to_string())?
}

/// 隐藏的打印窗口取走待导出的 HTML。
#[tauri::command]
fn pdf_payload(session: String) -> Option<String> {
    pdf::payload(&session)
}

/// 打印窗口渲染完成，可以生成 PDF 了。
#[tauri::command]
fn pdf_ready(app: AppHandle, session: String) {
    pdf::mark_ready(&app, &session);
}

// ------------------------------------------------------------------ 截图

#[tauri::command]
async fn screenshot_start(app: AppHandle) -> Result<OpenResult, String> {
    tauri::async_runtime::spawn_blocking(move || screenshot::start(&app))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn screenshot_shortcut(app: AppHandle) -> Option<String> {
    app.state::<ScreenshotState>().shortcut_label()
}

#[tauri::command]
fn screenshot_overlay_context(
    app: AppHandle,
    session_id: String,
    display_id: i64,
) -> Option<ScreenshotOverlayContext> {
    let context = screenshot::overlay_context(&app, &session_id, display_id);
    if context.is_none() {
        screenshot::close_orphan_overlay(&app);
    }
    context
}

#[tauri::command]
fn screenshot_lock_display(app: AppHandle, session_id: String, display_id: i64) {
    screenshot::lock_display(&app, &session_id, display_id);
}

#[tauri::command]
fn screenshot_overlay_ready(app: AppHandle, session_id: String, display_id: i64) {
    screenshot::overlay_ready(&app, &session_id, display_id);
}

#[tauri::command]
async fn screenshot_finish(
    app: AppHandle,
    input: ScreenshotFinishInput,
) -> Result<ScreenshotActionResult, String> {
    tauri::async_runtime::spawn_blocking(move || screenshot::finish(&app, input))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn screenshot_cancel(app: AppHandle, session_id: String) {
    screenshot::cancel(&app, &session_id);
}

#[tauri::command]
fn screenshot_copy_text(text: String) -> OpenResult {
    screenshot::copy_text(&text)
}

#[tauri::command]
fn screenshot_pin_context(app: AppHandle, id: String) -> Option<ScreenshotPinContext> {
    screenshot::pin_context(&app, &id)
}

#[tauri::command]
async fn screenshot_pin_action(
    app: AppHandle,
    input: ScreenshotPinActionInput,
) -> Result<ScreenshotPinActionResult, String> {
    tauri::async_runtime::spawn_blocking(move || screenshot::pin_action(&app, input))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn screenshot_pin_move(app: AppHandle, input: ScreenshotPinMoveInput) {
    screenshot::pin_move(&app, input);
}

#[tauri::command]
fn screenshot_pin_zoom(app: AppHandle, input: ScreenshotPinZoomInput) -> ScreenshotPinZoomResult {
    screenshot::pin_zoom(&app, input)
}

// ------------------------------------------------------------------ 自定义协议

fn register_protocols(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder
        .register_asynchronous_uri_scheme_protocol("qimu-shot", |context, request, responder| {
            let handle = context.app_handle().clone();
            std::thread::spawn(move || {
                responder.respond(screenshot::handle_protocol(&handle, request));
            });
        })
        .register_asynchronous_uri_scheme_protocol(EXTERNAL_ASSET_SCHEME, |context, request, responder| {
            let handle = context.app_handle().clone();
            std::thread::spawn(move || {
                responder.respond(serve_asset(&handle, &request));
            });
        })
}

/// `http://qimu-file.localhost/doc/<文档绝对路径>?path=<相对图片路径>`
fn serve_asset(
    app: &AppHandle,
    request: &tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{header, Response, StatusCode};

    let not_found = || {
        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Vec::new())
            .expect("empty response")
    };

    let path = request.uri().path();
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if segments.len() < 2 || segments[0] != DOCUMENT_ASSET_HOST {
        return not_found();
    }
    let document = percent_decode(segments[1]);

    let query = request.uri().query().unwrap_or_default();
    let source = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("path="))
        .map(percent_decode)
        .unwrap_or_default();
    if source.is_empty() {
        return not_found();
    }

    let Some(asset) = app.state::<Library>().read_asset(&document, &source) else {
        return not_found();
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, asset.content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(asset.data)
        .unwrap_or_else(|_| not_found())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

// ------------------------------------------------------------------ 启动

pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            show_main_window(app);
            let pending = collect_markdown_args(argv);
            if !pending.is_empty() {
                let library = app.state::<Library>();
                for path in pending {
                    library.queue_open(path);
                }
                let _ = app.emit(FILES_AVAILABLE_EVENT, ());
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        let handle = app.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            let result = screenshot::start(&handle);
                            if !result.ok {
                                if let Some(message) = result.message {
                                    store::log_warn(format!("截图失败：{message}"));
                                }
                            }
                        });
                    }
                })
                .build(),
        );

    register_protocols(builder)
        .invoke_handler(tauri::generate_handler![
            workspace_load,
            workspace_save,
            browsers_list,
            open_link,
            open_external,
            documents_list,
            document_open,
            document_save,
            document_create,
            document_rename,
            document_hide,
            document_reveal,
            library_open_folder,
            documents_take_pending,
            images_save,
            clipboard_copy_text,
            document_export_pdf,
            pdf_payload,
            pdf_ready,
            screenshot_start,
            screenshot_shortcut,
            screenshot_overlay_context,
            screenshot_lock_display,
            screenshot_overlay_ready,
            screenshot_finish,
            screenshot_cancel,
            screenshot_copy_text,
            screenshot_pin_context,
            screenshot_pin_action,
            screenshot_pin_move,
            screenshot_pin_zoom
        ])
        .setup(|app| {
            let paths = store::AppPaths::discover();
            store::log_info(format!("数据目录：{}", paths.root.display()));
            let library_dir = paths.library_dir.clone();
            let hidden_file = paths.root.join("library.json");
            app.manage(Store::new(paths));
            app.manage(Library::new(library_dir, hidden_file));
            app.manage(ScreenshotState::default());
            app.manage(BrowserCache::default());

            #[cfg(debug_assertions)]
            if std::env::var_os("WORKBENCH_DEVTOOLS").is_some() {
                if let Some(window) = app.get_webview_window("main") {
                    window.open_devtools();
                }
            }

            install_tray(app.handle())?;
            register_screenshot_shortcut(app.handle());
            queue_startup_files(app.handle());

            // 后台预热抓屏用的 D3D11 设备：首次按 F1 就不必再付设备初始化成本。
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(1200));
                screenshot_capture::warm_up();
            });

            // 浏览器探测要读注册表，放到后台，别拖首屏。
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let detected = browsers::detect_browsers();
                if let Some(state) = handle.try_state::<BrowserCache>() {
                    if let Ok(mut guard) = state.0.lock() {
                        *guard = Some(detected);
                    }
                }
            });

            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                if let Some(window) = handle.get_webview_window("main") {
                    if !window.is_visible().unwrap_or(true) {
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                }
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    // 关窗只是收进托盘；真正退出走托盘菜单。
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("无法启动栖木工作台")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::ExitRequested { .. }) {
                if let Some(store) = app.try_state::<Store>() {
                    store.flush_sync();
                }
            }
        });
}

fn install_tray(app: &AppHandle) -> tauri::Result<()> {
    let capture = MenuItem::with_id(app, "capture", "截图（F1）", true, None::<&str>)?;
    let show = MenuItem::with_id(app, "show", "打开栖木工作台", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&capture, &show, &quit])?;

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .tooltip("栖木工作台")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "capture" => {
                let handle = app.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let _ = screenshot::start(&handle);
                });
            }
            "show" => show_main_window(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            // 只在左键抬起时显示主窗口。右键交给系统弹托盘菜单；
            // 如果右键也 set_focus 主窗口，菜单会被立即顶掉（闪一下就消失）。
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app)?;
    Ok(())
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn register_screenshot_shortcut(app: &AppHandle) {
    let candidates = [
        (Shortcut::new(None, Code::F1), "F1".to_string()),
        (
            Shortcut::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::F1),
            "Ctrl+Shift+F1".to_string(),
        ),
    ];

    for (shortcut, label) in candidates {
        if app.global_shortcut().register(shortcut).is_ok() {
            app.state::<ScreenshotState>().set_shortcut(Some(label));
            return;
        }
    }
    store::log_warn("未能注册截图快捷键");
}

fn queue_startup_files(app: &AppHandle) {
    let files = collect_markdown_args(std::env::args().skip(1));
    if files.is_empty() {
        return;
    }
    let library = app.state::<Library>();
    for path in files {
        library.queue_open(path);
    }
}
