//! 浏览器探测与外部链接打开。

use std::path::PathBuf;
use std::process::Command;

use crate::model::{BrowserInfo, OpenResult};

struct Candidate {
    id: &'static str,
    name: &'static str,
    family: &'static str,
    /// Windows 上的候选安装路径（相对环境变量）。
    paths: &'static [(&'static str, &'static str)],
}

const CANDIDATES: &[Candidate] = &[
    Candidate {
        id: "chrome",
        name: "Google Chrome",
        family: "chromium",
        paths: &[
            ("PROGRAMFILES", "Google/Chrome/Application/chrome.exe"),
            ("PROGRAMFILES(X86)", "Google/Chrome/Application/chrome.exe"),
            ("LOCALAPPDATA", "Google/Chrome/Application/chrome.exe"),
        ],
    },
    Candidate {
        id: "edge",
        name: "Microsoft Edge",
        family: "chromium",
        paths: &[
            ("PROGRAMFILES(X86)", "Microsoft/Edge/Application/msedge.exe"),
            ("PROGRAMFILES", "Microsoft/Edge/Application/msedge.exe"),
            ("LOCALAPPDATA", "Microsoft/Edge/Application/msedge.exe"),
        ],
    },
    Candidate {
        id: "firefox",
        name: "Mozilla Firefox",
        family: "firefox",
        paths: &[
            ("PROGRAMFILES", "Mozilla Firefox/firefox.exe"),
            ("PROGRAMFILES(X86)", "Mozilla Firefox/firefox.exe"),
            ("LOCALAPPDATA", "Mozilla Firefox/firefox.exe"),
        ],
    },
    Candidate {
        id: "brave",
        name: "Brave",
        family: "chromium",
        paths: &[
            ("PROGRAMFILES", "BraveSoftware/Brave-Browser/Application/brave.exe"),
            ("PROGRAMFILES(X86)", "BraveSoftware/Brave-Browser/Application/brave.exe"),
            ("LOCALAPPDATA", "BraveSoftware/Brave-Browser/Application/brave.exe"),
        ],
    },
    Candidate {
        id: "vivaldi",
        name: "Vivaldi",
        family: "chromium",
        paths: &[
            ("PROGRAMFILES", "Vivaldi/Application/vivaldi.exe"),
            ("LOCALAPPDATA", "Vivaldi/Application/vivaldi.exe"),
        ],
    },
    Candidate {
        id: "opera",
        name: "Opera",
        family: "chromium",
        paths: &[
            ("LOCALAPPDATA", "Programs/Opera/opera.exe"),
            ("APPDATA", "Opera/opera.exe"),
            ("PROGRAMFILES", "Opera/opera.exe"),
        ],
    },
];

fn resolve(raw: &str) -> String {
    raw.replace('/', std::path::MAIN_SEPARATOR_STR)
}

fn candidate_path(variable: &str, relative: &str) -> Option<PathBuf> {
    let base = std::env::var_os(variable)?;
    let path = PathBuf::from(base).join(resolve(relative));
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// 探测已安装的浏览器。结果在主进程里缓存一次，避免每次打开链接都碰文件系统。
pub fn detect_browsers() -> Vec<BrowserInfo> {
    let mut found = Vec::new();
    for candidate in CANDIDATES {
        let exists = candidate
            .paths
            .iter()
            .any(|(variable, relative)| candidate_path(variable, relative).is_some());
        if exists {
            found.push(BrowserInfo {
                id: candidate.id.to_string(),
                name: candidate.name.to_string(),
                family: candidate.family.to_string(),
            });
        }
    }
    found
}

fn browser_executable(browser_id: &str) -> Option<PathBuf> {
    let candidate = CANDIDATES.iter().find(|item| item.id == browser_id)?;
    candidate
        .paths
        .iter()
        .find_map(|(variable, relative)| candidate_path(variable, relative))
}

/// 只允许 http/https，少了协议就补 `https://`。
pub fn normalize_http_url(input: &str) -> Option<String> {
    let candidate = input.trim();
    if candidate.is_empty() {
        return None;
    }
    let has_scheme = candidate
        .find("://")
        .map(|index| {
            index > 0
                && candidate[..index]
                    .chars()
                    .next()
                    .map(|first| first.is_ascii_alphabetic())
                    .unwrap_or(false)
                && candidate[..index]
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
        })
        .unwrap_or(false);

    let with_scheme = if has_scheme {
        candidate.to_string()
    } else {
        format!("https://{candidate}")
    };

    let lower = with_scheme.to_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return None;
    }
    let rest = &with_scheme[with_scheme.find("://")? + 3..];
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() {
        return None;
    }
    Some(with_scheme)
}

pub fn open_in_browser(url: &str, browser_id: Option<&str>) -> OpenResult {
    let Some(normalized) = normalize_http_url(url) else {
        return OpenResult::fail("链接地址无效。");
    };

    if let Some(id) = browser_id {
        if let Some(executable) = browser_executable(id) {
            match Command::new(executable).arg(&normalized).spawn() {
                Ok(_) => return OpenResult::ok(),
                Err(error) => {
                    crate::store::log_warn(format!("could not launch browser: {error}"));
                }
            }
        }
    }

    open_external(&normalized)
}

#[cfg(windows)]
pub fn open_external(target: &str) -> OpenResult {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let operation = HSTRING::from("open");
    let wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();

    // ShellExecuteW 的返回值大于 32 才算成功。
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(operation.as_ptr()),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize > 32 {
        OpenResult::ok()
    } else {
        OpenResult::fail("无法打开这个地址。")
    }
}

#[cfg(not(windows))]
pub fn open_external(target: &str) -> OpenResult {
    let command = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    match Command::new(command).arg(target).spawn() {
        Ok(_) => OpenResult::ok(),
        Err(_) => OpenResult::fail("无法打开这个地址。"),
    }
}
