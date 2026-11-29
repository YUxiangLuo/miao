#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harbor_core::{
    acquire_single_instance, autostart_is_enabled, autostart_repair_if_stale,
    autostart_set_enabled, config_path_from_args, default_log_path, focus_existing_window,
    is_elevated, peek_single_instance, require_privileges, show_user_error, spawn_server,
    InstanceAcquire, InstancePeek, RuntimeOptions, ServerHandle, MINIMIZED_ARG, WINDOW_TITLE,
};
use tauri::ipc::CapabilityBuilder;
use tauri::menu::{CheckMenuItem, CheckMenuItemBuilder, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::window::Color;
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

const DEFAULT_WINDOW_WIDTH: f64 = 1240.0;
const DEFAULT_WINDOW_HEIGHT: f64 = 800.0;
const MIN_WINDOW_WIDTH: f64 = 960.0;
const MIN_WINDOW_HEIGHT: f64 = 640.0;
/// Matches `--color-canvas` (#F2F4F7) so WebView2 never flashes pure white before first paint.
const CANVAS_BACKGROUND: Color = Color(0xF2, 0xF4, 0xF7, 0xFF);
/// Safety fallback if WebView2 page-load finish takes unexpectedly long on first launch.
const INITIAL_REVEAL_FALLBACK_MS: u64 = 800;

const DESKTOP_SHELL_INIT_SCRIPT: &str = "window.__HARBOR_DESKTOP_SHELL__ = true;";

const WINDOW_CHROME_PERMISSIONS: &[&str] = &[
    "core:window:allow-start-dragging",
    "core:window:allow-minimize",
    "core:window:allow-toggle-maximize",
    "core:window:allow-internal-toggle-maximize",
    "core:window:allow-close",
    "core:window:allow-is-maximized",
];

struct Panel(Mutex<Option<ServerHandle>>);

/// Coordinates one-shot reveal of the main window after WebView2 finishes loading
/// so launch skips blank frames and window-resize jumps.
#[derive(Clone)]
struct InitialRevealGate {
    pending: Arc<AtomicBool>,
}

impl InitialRevealGate {
    fn new(start_minimized: bool) -> Self {
        Self {
            pending: Arc::new(AtomicBool::new(!start_minimized)),
        }
    }

    fn take(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }

    fn cancel(&self) {
        self.pending.store(false, Ordering::Release);
    }
}

fn desktop_capability_url_pattern(panel_url: &str) -> String {
    format!("{}/*", panel_url.trim_end_matches('/'))
}

fn build_window_chrome_capability(panel_url: &str) -> CapabilityBuilder {
    let mut builder = CapabilityBuilder::new("harbor-window-chrome")
        .local(false)
        .remote(desktop_capability_url_pattern(panel_url))
        .window("main");
    for permission in WINDOW_CHROME_PERMISSIONS {
        builder = builder.permission(*permission);
    }
    builder
}

/// 后到实例聚焦先到者的窗口。先到者的窗口在提权后的 setup 阶段才创建，
/// 快速双击时后到者拿到「已在运行」信号可能早于窗口创建——有限轮询等它
/// 出现（最长约 10s），避免误报。
fn focus_existing_window_or_error() {
    for _ in 0..20 {
        if focus_existing_window() {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    show_user_error("Harbor", "Harbor 已在运行");
}

fn main() {
    let config_path = match config_path_from_args(
        std::env::args_os()
            .skip(1)
            .filter(|arg| arg != MINIMIZED_ARG),
    ) {
        Ok(path) => path,
        Err(error) => {
            show_user_error("Harbor", &error.to_string());
            return;
        }
    };
    match peek_single_instance() {
        InstancePeek::AlreadyRunning => {
            focus_existing_window_or_error();
            return;
        }
        InstancePeek::Failed => {
            show_user_error("Harbor", "无法检查是否已在运行");
            return;
        }
        InstancePeek::None => {}
    }

    if !is_elevated() {
        require_privileges();
    }

    // Keep the guard in scope until process exit. On Windows its Drop closes
    // the mutex handle; on other platforms it is a zero-sized no-op guard.
    let _instance_guard = match acquire_single_instance() {
        InstanceAcquire::AlreadyRunning => {
            focus_existing_window_or_error();
            return;
        }
        InstanceAcquire::Failed => {
            show_user_error("Harbor", "无法创建单实例锁");
            return;
        }
        InstanceAcquire::Unique(guard) => guard,
    };

    // 自启任务若指向旧 exe（升级/迁移残留），用当前路径重注册
    autostart_repair_if_stale();

    if let Err(err) = run_app(config_path) {
        show_user_error(
            "Harbor",
            &format!(
                "Harbor 启动失败：{err}\n日志：{}",
                default_log_path().display()
            ),
        );
        std::process::exit(1);
    }
}

fn run_app(config_path: Option<std::path::PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let start_minimized = std::env::args_os().any(|arg| arg == MINIMIZED_ARG);
    let app = tauri::Builder::default()
        .setup(move |app| {
            let handle = tauri::async_runtime::block_on(spawn_server(RuntimeOptions {
                open_browser: false,
                install_tracing: true,
                // 单实例由 mutex 保证，面板端口被占用时让操作系统分配新端口
                port_fallback: true,
                config_path,
                ..RuntimeOptions::default()
            }))?;

            let url = handle.url().to_string();
            if let Err(err) = finish_desktop_shell(app, &url, start_minimized) {
                tauri::async_runtime::block_on(handle.shutdown());
                return Err(err);
            }

            app.manage(Panel(Mutex::new(Some(handle))));
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                if let Some(gate) = window.app_handle().try_state::<InitialRevealGate>() {
                    gate.cancel();
                }
                let _ = window.hide();
                api.prevent_close();
            }
            // 后到实例通过 Win32 ShowWindow 唤出托盘隐藏窗口时，tao 内部缓存的
            // WindowFlags::VISIBLE 仍可能停留在 false；同步调用 show() 在已可见时
            // 是纯空操作，并确保 tao 内部可见态同步。
            WindowEvent::Focused(true) if window.is_visible().unwrap_or(false) => {
                let _ = window.show();
            }
            _ => {}
        })
        .build(tauri::generate_context!())?;

    app.run(|app, event| {
        if matches!(event, RunEvent::Exit) {
            shutdown_panel(app);
        }
    });
    Ok(())
}

/// 判断托盘事件是否应立即唤出并聚焦主窗口：
/// 左键抬起（`Up`）零延迟同步响应；左键双击（`DoubleClick`）保持幂等唤出，
/// 避免用户习惯性双击时把刚唤出的窗口重新关回托盘。
fn should_show_window_on_tray_event(event: &TrayIconEvent) -> bool {
    matches!(
        event,
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } | TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        }
    )
}

fn install_tray(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "显示窗口", true, None::<&str>)?;
    let log = MenuItem::with_id(app, "log", "打开日志", true, None::<&str>)?;
    let autostart = CheckMenuItemBuilder::with_id("autostart", "开机自启")
        .checked(autostart_is_enabled())
        .build(app)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &log, &autostart, &quit])?;

    let autostart_for_event = autostart.clone();
    let mut tray = TrayIconBuilder::new()
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip(WINDOW_TITLE)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "log" => open_log_file(),
            "autostart" => toggle_autostart(&autostart_for_event),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if should_show_window_on_tray_event(&event) {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }

    tray.build(app)?;
    Ok(())
}

fn finish_desktop_shell(
    app: &mut tauri::App,
    url: &str,
    start_minimized: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    // Scope the minimal window-chrome permissions strictly to this instance's
    // loopback panel URL so the frameless top drag region and window buttons
    // work without exposing custom Tauri commands or broad remote IPC.
    app.add_capability(build_window_chrome_capability(url))?;

    let reveal_gate = InitialRevealGate::new(start_minimized);
    app.manage(reveal_gate.clone());

    let reveal_on_load = reveal_gate.clone();
    WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url.parse()?))
        .title(WINDOW_TITLE)
        .inner_size(DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
        .min_inner_size(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
        .center()
        .resizable(true)
        .decorations(false)
        .shadow(true)
        .background_color(CANVAS_BACKGROUND)
        .visible(false)
        .initialization_script(DESKTOP_SHELL_INIT_SCRIPT)
        .on_page_load(move |window, payload| {
            if payload.event() == PageLoadEvent::Finished && reveal_on_load.take() {
                let _ = window.show();
                let _ = window.set_focus();
            }
        })
        .on_new_window(|target, _features| {
            if is_allowed_external_release_url(&target) {
                open_external_url(target.as_str());
            }
            NewWindowResponse::Deny
        })
        .build()?;

    install_tray(app.handle())?;

    if !start_minimized {
        let app_handle = app.handle().clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(INITIAL_REVEAL_FALLBACK_MS));
            if reveal_gate.take() {
                show_main_window(&app_handle);
            }
        });
    }

    Ok(())
}

fn is_allowed_external_release_url(url: &tauri::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("github.com")
        && url.path().starts_with("/YUxiangLuo/miao/releases")
}

#[cfg(windows)]
fn open_external_url(url: &str) {
    // Delegate via explorer.exe so the elevated desktop process hands the URL
    // to the interactive medium-IL shell and opens the system default browser.
    let _ = std::process::Command::new("explorer.exe").arg(url).spawn();
}

#[cfg(not(windows))]
fn open_external_url(_url: &str) {}

/// 托盘勾选开机自启：尝试切换后把勾选状态对齐到真实状态（任务存在性）。
fn toggle_autostart(item: &CheckMenuItem<tauri::Wry>) {
    let target = !autostart_is_enabled();
    if let Err(err) = autostart_set_enabled(target) {
        show_user_error("Harbor", &format!("设置开机自启失败：{err}"));
    }
    let _ = item.set_checked(autostart_is_enabled());
}

fn show_main_window(app: &AppHandle) {
    if let Some(gate) = app.try_state::<InitialRevealGate>() {
        gate.cancel();
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        if window.is_minimized().unwrap_or(false) {
            let _ = window.unminimize();
        }
        let _ = window.set_focus();
    }
}

fn open_log_file() {
    let path = default_log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if !path.exists() {
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer.exe")
            .raw_arg(explorer_select_arg(&path))
            .spawn();
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn explorer_select_arg(path: &std::path::Path) -> String {
    format!("/select,\"{}\"", path.display())
}

fn shutdown_panel(app: &AppHandle) {
    if let Some(panel) = app.try_state::<Panel>() {
        if let Ok(mut guard) = panel.0.lock() {
            if let Some(handle) = guard.take() {
                tauri::async_runtime::block_on(handle.shutdown());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_window_chrome_capability, desktop_capability_url_pattern, explorer_select_arg,
        is_allowed_external_release_url, should_show_window_on_tray_event, InitialRevealGate,
        WINDOW_CHROME_PERMISSIONS,
    };
    use std::path::Path;
    use tauri::ipc::RuntimeCapability;
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent, TrayIconId};
    use tauri::{PhysicalPosition, PhysicalSize, Rect};

    fn sample_rect() -> Rect {
        Rect {
            position: PhysicalPosition::new(0.0, 0.0).into(),
            size: PhysicalSize::new(24u32, 24u32).into(),
        }
    }

    #[test]
    fn tray_event_shows_window_immediately_on_left_up_and_idempotent_left_double_click() {
        let id = TrayIconId::new("main-tray");
        let position = PhysicalPosition::new(10.0, 10.0);
        let rect = sample_rect();

        assert!(should_show_window_on_tray_event(&TrayIconEvent::Click {
            id: id.clone(),
            position,
            rect,
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
        }));
        assert!(should_show_window_on_tray_event(
            &TrayIconEvent::DoubleClick {
                id: id.clone(),
                position,
                rect,
                button: MouseButton::Left,
            }
        ));

        assert!(!should_show_window_on_tray_event(&TrayIconEvent::Click {
            id: id.clone(),
            position,
            rect,
            button: MouseButton::Left,
            button_state: MouseButtonState::Down,
        }));
        assert!(!should_show_window_on_tray_event(&TrayIconEvent::Click {
            id: id.clone(),
            position,
            rect,
            button: MouseButton::Right,
            button_state: MouseButtonState::Up,
        }));
        assert!(!should_show_window_on_tray_event(
            &TrayIconEvent::DoubleClick {
                id: id.clone(),
                position,
                rect,
                button: MouseButton::Right,
            }
        ));
        assert!(!should_show_window_on_tray_event(&TrayIconEvent::Enter {
            id,
            position,
            rect,
        }));
    }

    #[test]
    fn initial_reveal_gate_fires_once_for_normal_launch_and_never_when_minimized() {
        let normal = InitialRevealGate::new(false);
        assert!(normal.take());
        assert!(!normal.take());

        let canceled = InitialRevealGate::new(false);
        canceled.cancel();
        assert!(!canceled.take());

        let minimized = InitialRevealGate::new(true);
        assert!(!minimized.take());
    }

    #[test]
    fn window_chrome_capability_scopes_strictly_to_loopback_origin_and_window_primitives() {
        assert_eq!(
            desktop_capability_url_pattern("http://127.0.0.1:6161"),
            "http://127.0.0.1:6161/*"
        );
        assert_eq!(
            desktop_capability_url_pattern("http://127.0.0.1:54321/"),
            "http://127.0.0.1:54321/*"
        );

        let built = build_window_chrome_capability("http://127.0.0.1:6161").build();
        let tauri::utils::acl::capability::CapabilityFile::Capability(cap) = built else {
            panic!("expected single Capability");
        };
        assert_eq!(cap.identifier, "harbor-window-chrome");
        assert!(!cap.local);
        assert_eq!(cap.windows, vec!["main"]);
        assert_eq!(
            cap.remote.as_ref().map(|r| r.urls.clone()),
            Some(vec!["http://127.0.0.1:6161/*".to_string()])
        );
        let granted: Vec<String> = cap
            .permissions
            .iter()
            .map(|entry| entry.identifier().get().to_string())
            .collect();
        for permission in WINDOW_CHROME_PERMISSIONS {
            assert!(
                granted.iter().any(|item| item == permission),
                "missing permission {permission}"
            );
        }
        assert_eq!(granted.len(), WINDOW_CHROME_PERMISSIONS.len());
    }

    #[test]
    fn explorer_select_quotes_paths_with_spaces() {
        let path =
            Path::new(r"C:\Users\Jane Doe\AppData\Local\io.github.yuxiangluo.harbor\harbor.log");
        assert_eq!(
            explorer_select_arg(path),
            r#"/select,"C:\Users\Jane Doe\AppData\Local\io.github.yuxiangluo.harbor\harbor.log""#
        );
    }

    #[test]
    fn external_release_url_allowlist_accepts_only_repo_release_https_urls() {
        for allowed in [
            "https://github.com/YUxiangLuo/miao/releases",
            "https://github.com/YUxiangLuo/miao/releases/latest",
            "https://github.com/YUxiangLuo/miao/releases/tag/v0.51.0",
        ] {
            let parsed = tauri::Url::parse(allowed).unwrap();
            assert!(
                is_allowed_external_release_url(&parsed),
                "should allow {allowed}"
            );
        }
        for denied in [
            "http://github.com/YUxiangLuo/miao/releases/latest",
            "https://evil.com/YUxiangLuo/miao/releases/latest",
            "https://github.com/other/repo/releases/latest",
            "file:///C:/Windows/System32/cmd.exe",
            "javascript:alert(1)",
        ] {
            let parsed = tauri::Url::parse(denied).unwrap();
            assert!(
                !is_allowed_external_release_url(&parsed),
                "should deny {denied}"
            );
        }
    }
}
