//! PDF 导出（WebView2 `PrintToPdf`）。
//!
//! 调用链：
//! 1. `document_export_pdf(title, html)` 弹出保存对话框，把 HTML 暂存在内存里，
//!    并创建一个隐藏窗口加载 `print.html?session=<id>`；
//! 2. print 页面通过 `pdf_payload(session)` 取到 HTML，渲染并等图片解码完，
//!    调用 `pdf_ready(session)`；
//! 3. 本模块在隐藏窗口的 WebView2 上调用 `PrintToPdf(path)`，完成后关闭窗口。
//!
//! 线程模型：
//! * `export` 由 `spawn_blocking` 调起，可以放心阻塞等待对话框和打印结果；
//! * 窗口必须在事件循环线程上创建，所以用 `run_on_main_thread` 投递并等回执；
//! * `pdf_ready` 是同步命令，跑在事件循环线程上，只负责发起打印后立刻返回，
//!   完成回调通过 channel 送回等待中的 `export`。
//!
//! WebView2 的 Rust 绑定里，落盘 API 是 `ICoreWebView2_7::PrintToPdf` +
//! `ICoreWebView2PrintToPdfCompletedHandler`（COM 回调式），等价于 WinRT 投影里的
//! `PrintToPdfAsync(path, settings)`；这里不阻塞主线程，结果由回调送回。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;
use uuid::Uuid;

use crate::model::PdfExportResult;

/// 打印页面加载、取数据、等图片的预算。
const READY_TIMEOUT: Duration = Duration::from_secs(60);
/// WebView2 落盘的预算；大文档带图片时会比渲染慢。
const PRINT_TIMEOUT: Duration = Duration::from_secs(120);
/// 保存对话框可以开着很久，和截图保存保持一致。
const DIALOG_TIMEOUT: Duration = Duration::from_secs(600);
/// 窗口创建本身应该立刻完成，超时说明事件循环没在跑。
const WINDOW_TIMEOUT: Duration = Duration::from_secs(10);

/// Windows 文件名里的非法字符；标题里带了就换成空格。
const ILLEGAL_FILE_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

struct ExportSession {
    html: String,
    label: String,
    path: PathBuf,
    done: Option<mpsc::Sender<Result<(), String>>>,
}

#[derive(Default)]
struct PdfState {
    /// 从弹窗确定路径到打印开始之间的暂存内容。
    sessions: Mutex<HashMap<String, ExportSession>>,
    /// 打印页面就绪信号的发送端；`pdf_ready` 只认第一次。
    waiting: Mutex<HashMap<String, mpsc::Sender<()>>>,
}

fn state() -> &'static PdfState {
    static STATE: OnceLock<PdfState> = OnceLock::new();
    STATE.get_or_init(PdfState::default)
}

// ------------------------------------------------------------------ 导出

/// 弹出保存对话框并启动一次导出。失败统一以 `ok: false` 的结果返回，不 panic。
pub fn export(app: &AppHandle, title: &str, html: String) -> Result<PdfExportResult, String> {
    Ok(run_export(app, title, html))
}

fn run_export(app: &AppHandle, title: &str, html: String) -> PdfExportResult {
    let path = match pick_save_path(app, title) {
        Ok(Some(path)) => path,
        Ok(None) => {
            return PdfExportResult {
                ok: false,
                path: None,
                canceled: Some(true),
                message: None,
            }
        }
        Err(message) => return failure(message),
    };

    let session_id = Uuid::new_v4().to_string();
    let label = format!("print-{}", &session_id[..8]);
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();

    if let Err(message) = register_session(
        &session_id,
        ExportSession {
            html,
            label: label.clone(),
            path: path.clone(),
            done: Some(done_tx),
        },
        ready_tx,
    ) {
        return failure(message);
    }

    if let Err(message) = open_print_window(app, &label, &session_id) {
        cleanup(app, &session_id, &label);
        return failure(message);
    }

    // 打印页面加载 + 渲染 + 图片解码。
    if ready_rx.recv_timeout(READY_TIMEOUT).is_err() {
        cleanup(app, &session_id, &label);
        return failure("打印页面没有及时准备好，请重试。".to_string());
    }

    // WebView2 把 PDF 写到目标路径。
    match done_rx.recv_timeout(PRINT_TIMEOUT) {
        Ok(Ok(())) => {
            cleanup(app, &session_id, &label);
            PdfExportResult {
                ok: true,
                path: Some(path.display().to_string()),
                canceled: None,
                message: None,
            }
        }
        Ok(Err(message)) => {
            cleanup(app, &session_id, &label);
            failure(message)
        }
        Err(_) => {
            cleanup(app, &session_id, &label);
            failure("生成 PDF 超时，请重试。".to_string())
        }
    }
}

fn register_session(
    session_id: &str,
    session: ExportSession,
    ready: mpsc::Sender<()>,
) -> Result<(), String> {
    let state = state();
    let mut sessions = state
        .sessions
        .lock()
        .map_err(|_| "PDF 导出状态异常。".to_string())?;
    let mut waiting = state
        .waiting
        .lock()
        .map_err(|_| "PDF 导出状态异常。".to_string())?;
    waiting.insert(session_id.to_string(), ready);
    sessions.insert(session_id.to_string(), session);
    Ok(())
}

fn pick_save_path(app: &AppHandle, title: &str) -> Result<Option<PathBuf>, String> {
    let (sender, receiver) = mpsc::channel();
    let mut dialog = app
        .dialog()
        .file()
        .set_title("导出 PDF")
        .set_file_name(suggested_file_name(title))
        .add_filter("PDF 文档", &["pdf"]);

    // 默认落在下载目录，没有就退到文档目录；都没有时交给系统决定。
    if let Some(directory) = app
        .path()
        .download_dir()
        .ok()
        .or_else(|| app.path().document_dir().ok())
    {
        dialog = dialog.set_directory(directory);
    }

    dialog.save_file(move |selected| {
        let _ = sender.send(selected);
    });

    let picked = receiver
        .recv_timeout(DIALOG_TIMEOUT)
        .map_err(|_| "保存对话框没有响应。".to_string())?;
    let Some(file_path) = picked else {
        return Ok(None);
    };

    let mut path = file_path
        .into_path()
        .map_err(|error| format!("保存路径无效：{error}"))?;
    if !has_pdf_extension(&path) {
        path.set_extension("pdf");
    }
    // PrintToPdf 只接受绝对路径（相对路径会以 E_INVALIDARG 失败）。
    let path = std::path::absolute(&path).unwrap_or(path);
    Ok(Some(path))
}

fn has_pdf_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.eq_ignore_ascii_case("pdf"))
        .unwrap_or(false)
}

/// 标题 → 文件名。去掉 Windows 不接受的字符，并保证以 `.pdf` 结尾。
fn suggested_file_name(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|ch| {
            if ILLEGAL_FILE_CHARS.contains(&ch) || (ch as u32) < 0x20 {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let mut base = cleaned.trim();
    // 用户可能把标题写成「月度报告.pdf」，别拼成 .pdf.pdf。
    if let Some(stem) = base
        .strip_suffix(".pdf")
        .or_else(|| base.strip_suffix(".PDF"))
    {
        base = stem;
    }
    let base = base.trim_matches(|ch: char| ch == '.' || ch.is_whitespace());

    let mut name: String = if base.is_empty() {
        "未命名".to_string()
    } else {
        base.chars().take(80).collect()
    };
    name.push_str(".pdf");
    name
}

// ------------------------------------------------------------------ 隐藏窗口

fn open_print_window(app: &AppHandle, label: &str, session_id: &str) -> Result<(), String> {
    let (sender, receiver) = mpsc::channel();
    let handle = app.clone();
    let window_label = label.to_string();
    let url = format!("print.html?session={session_id}");

    app.run_on_main_thread(move || {
        let result = WebviewWindowBuilder::new(
            &handle,
            window_label,
            WebviewUrl::App(url.into()),
        )
        .title("导出 PDF")
        // 保持隐藏：它只负责排版，用户不应该看到一闪而过的窗口。
        .visible(false)
        .focused(false)
        .decorations(false)
        .skip_taskbar(true)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        // 给排版一个和 A4 接近的初始视口；打印尺寸由 @page/PrintSettings 决定。
        .inner_size(900.0, 1270.0)
        .build()
        .map(|_| ())
        .map_err(|error| error.to_string());
        let _ = sender.send(result);
    })
    .map_err(|error| format!("无法调度打印窗口：{error}"))?;

    receiver
        .recv_timeout(WINDOW_TIMEOUT)
        .map_err(|_| "创建打印窗口超时。".to_string())?
        .map_err(|error| format!("无法打开打印窗口：{error}"))
}

fn cleanup(app: &AppHandle, session_id: &str, label: &str) {
    let state = state();
    if let Ok(mut waiting) = state.waiting.lock() {
        waiting.remove(session_id);
    }
    if let Ok(mut sessions) = state.sessions.lock() {
        sessions.remove(session_id);
    }
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.close();
    }
}

fn failure(message: String) -> PdfExportResult {
    PdfExportResult {
        ok: false,
        path: None,
        canceled: None,
        message: Some(message),
    }
}

// ------------------------------------------------------------------ 打印页面回调

/// 隐藏页面渲染完成：发起一次 `PrintToPdf`，完成（或失败）后唤醒等待中的 `export`。
pub fn mark_ready(app: &AppHandle, session_id: &str) {
    if !notify_ready(session_id) {
        // 重复回调；只处理第一次。
        return;
    }

    let session = {
        let state = state();
        match state.sessions.lock() {
            Ok(mut sessions) => sessions.remove(session_id),
            Err(_) => None,
        }
    };
    let Some(session) = session else {
        return;
    };
    let Some(done) = session.done else {
        return;
    };

    let handle = app.clone();
    let label = session.label;
    let path = session.path;
    let done_for_print = done.clone();

    // 主线程上拿 WebView2 控制器并发起打印；等待由回调送回，绝不阻塞事件循环。
    if let Err(error) = app.run_on_main_thread(move || {
        print_now(&handle, &label, &path, done_for_print);
    }) {
        let _ = done.send(Err(format!("无法调度 PDF 生成：{error}")));
    }
}

fn notify_ready(session_id: &str) -> bool {
    let state = state();
    let Ok(mut waiting) = state.waiting.lock() else {
        return false;
    };
    match waiting.remove(session_id) {
        Some(sender) => {
            let _ = sender.send(());
            true
        }
        None => false,
    }
}

/// 打印页取走待导出的 HTML。只有在渲染完成前调用才有意义。
pub fn payload(session_id: &str) -> Option<String> {
    let state = state();
    let sessions = state.sessions.lock().ok()?;
    sessions.get(session_id).map(|session| session.html.clone())
}

fn print_now(app: &AppHandle, label: &str, path: &Path, done: mpsc::Sender<Result<(), String>>) {
    #[cfg(windows)]
    {
        let Some(window) = app.get_webview_window(label) else {
            let _ = done.send(Err("打印窗口已经关闭。".to_string()));
            return;
        };

        let wide_path: Vec<u16> = {
            use std::os::windows::ffi::OsStrExt;
            path.as_os_str().encode_wide().collect()
        };
        // with_webview 的闭包要 Send；错误路径再留一个 sender。
        let error_sender = done.clone();
        let scheduled = window.with_webview(move |platform| {
            let sender = error_sender.clone();
            if let Err(message) = unsafe { start_print(&platform, &wide_path, error_sender) } {
                let _ = sender.send(Err(message));
            }
        });
        if let Err(error) = scheduled {
            let _ = done.send(Err(format!("无法访问打印窗口：{error}")));
        }
    }

    #[cfg(not(windows))]
    {
        let _ = (app, label, path);
        let _ = done.send(Err("当前平台暂不支持 PDF 导出。".to_string()));
    }
}

#[cfg(windows)]
unsafe fn start_print(
    platform: &tauri::webview::PlatformWebview,
    wide_path: &[u16],
    done: mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Environment6, ICoreWebView2_7,
    };
    use webview2_com::PrintToPdfCompletedHandler;
    use windows::core::{HSTRING, Interface};

    let controller = platform.controller();
    let core = unsafe { controller.CoreWebView2() }
        .map_err(|error| format!("无法读取打印页面：{error}"))?;
    let webview: ICoreWebView2_7 = core.cast().map_err(|_| {
        "浏览器不支持 PDF 导出，请更新 Microsoft Edge WebView2 运行时。".to_string()
    })?;

    // 打印设置拿不到时退回默认值：至少还能生成 PDF。
    let settings = platform
        .environment()
        .cast::<ICoreWebView2Environment6>()
        .ok()
        .and_then(|environment| unsafe { environment.CreatePrintSettings().ok() });
    if let Some(settings) = settings.as_ref() {
        configure_print_settings(settings);
    }

    let target = HSTRING::from_wide(wide_path);
    let completed = PrintToPdfCompletedHandler::create(Box::new(move |result, success| {
        let outcome = match result {
            Ok(()) if success => Ok(()),
            Ok(()) => Err("WebView2 未能生成 PDF。".to_string()),
            Err(error) => Err(format!("生成 PDF 失败：{error}")),
        };
        let _ = done.send(outcome);
        Ok(())
    }));

    unsafe { webview.PrintToPdf(&target, settings.as_ref(), &completed) }
        .map_err(|error| format!("无法开始生成 PDF：{error}"))
}

#[cfg(windows)]
fn configure_print_settings(
    settings: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2PrintSettings,
) {
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PRINT_ORIENTATION_PORTRAIT;

    // 单位是英寸。A4 = 210mm × 297mm。
    const A4_WIDTH: f64 = 210.0 / 25.4;
    const A4_HEIGHT: f64 = 297.0 / 25.4;
    // 与 print.html 的 @page 余白保持一致；由 PrintSettings 决定成品页边距。
    const MARGIN_VERTICAL: f64 = 18.0 / 25.4;
    const MARGIN_HORIZONTAL: f64 = 16.0 / 25.4;

    unsafe {
        let _ = settings.SetOrientation(COREWEBVIEW2_PRINT_ORIENTATION_PORTRAIT);
        let _ = settings.SetPageWidth(A4_WIDTH);
        let _ = settings.SetPageHeight(A4_HEIGHT);
        // 1.0 = 100%，避免 Chromium 把缩放写进页面导致字号漂移。
        let _ = settings.SetScaleFactor(1.0);
        // 表格底色、代码块深色底是排版的一部分，必须打印。
        let _ = settings.SetShouldPrintBackgrounds(true);
        let _ = settings.SetShouldPrintHeaderAndFooter(false);
        let _ = settings.SetShouldPrintSelectionOnly(false);
        let _ = settings.SetMarginTop(MARGIN_VERTICAL);
        let _ = settings.SetMarginBottom(MARGIN_VERTICAL);
        let _ = settings.SetMarginLeft(MARGIN_HORIZONTAL);
        let _ = settings.SetMarginRight(MARGIN_HORIZONTAL);
    }
}
