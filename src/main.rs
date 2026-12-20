//! TileStart Rust 版入口
//!
//! 基于 GPUI + 原生 Windows API，100% 兼容 C# 版 `%APPDATA%\TileStart\config.json`、
//! 命令行参数（`--pin` / `--settings` / `--background` / `--logon` / `--remove-logon-task`）、
//! 单实例命名管道 IPC、登录计划任务与 GitHub Releases 应用内自动更新。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod catalog;
mod config;
mod i18n;
mod icon;
mod layout;
mod live;
mod shortcut;
mod ui;
mod updater;
mod win32;

use crate::i18n as tr;
use config::ConfigStore;
use crossbeam_channel::unbounded;
use gpui::{
    App, Bounds, Size, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowKind,
    WindowOptions, prelude::*, px,
};
use gpui_platform::application;
use std::time::Duration;
use ui::start_view::StartView;
use updater::Updater;
use win32::SystemEvent;
use win32::integration::{
    LOGON_REMOVE_ARG, LOGON_START_ARG, is_autostart_active, parse_pin_arg, remove_logon_task,
    sync_logon_task_async,
};

fn main() {
    // 尽早声明 Per-Monitor V2 DPI 感知，防止多屏异构 DPI 下坐标被虚拟化
    win32::window_fx::enable_per_monitor_dpi_awareness();

    // 发生未预期 panic 时第一时间强制摘除低级键盘/鼠标钩子并写日志，避免崩溃期间拖卡鼠标
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        win32::hook::stop_hooks();
        config::log_error(&format!("PANIC: {info}"));
        default_hook(info);
    }));

    let args: Vec<String> = std::env::args().skip(1).collect();
    let has_arg = |flag: &str| args.iter().any(|a| a.eq_ignore_ascii_case(flag));

    // 1. 卸载程序清理登录计划任务
    if has_arg(LOGON_REMOVE_ARG) {
        remove_logon_task();
        return;
    }
    // 管理员模式由已授权的登录任务启动。注册表入口不得再进入 runas 流程，
    // 即使它被 Windows 比计划任务更早拉起，也不能抢占主实例。
    if has_arg(win32::integration::TASK_ONLY_ARG) {
        return;
    }
    if has_arg(LOGON_START_ARG) {
        // 任务管理器禁用时保留任务，重新启用后无需再授权。旧任务权限不匹配时
        // 交由原注册表入口完成一次迁移，避免两个入口同时弹出 UAC。
        if !is_autostart_active()
            || ConfigStore::load().run_as_admin != win32::privilege::is_admin()
        {
            return;
        }
    }

    let pin_arg = parse_pin_arg(&args);
    let open_settings = has_arg("--settings");
    let background = has_arg("--background");

    // 先处理权限切换，再获取单实例锁，避免重启请求被旧进程当作普通唤醒。
    if !win32::privilege::prepare_start(&args, background) {
        return;
    }

    let (tx, rx) = unbounded::<SystemEvent>();

    // 单实例保护：若已有实例在运行，通过命名管道转发 --pin / --settings 或唤醒主实例后退出
    let Some(_single_instance) = win32::shell::acquire_single_instance(
        tx.clone(),
        pin_arg.as_deref(),
        open_settings,
        background,
    ) else {
        return;
    };

    // 加载与 C# 版兼容的配置
    let mut cfg = ConfigStore::load();
    tr::activate(&cfg.language);
    win32::integration::refresh_context_label();
    // 趁原快捷方式还在，为旧版本固定的磁贴补存副本，并同步更新开始菜单快捷方式的备份
    if shortcut::migrate_tiles(&mut cfg) {
        ConfigStore::save(&cfg);
    }

    // 启动底层 Win 键 / 任务栏开始按钮钩子与 UIA 定位线程
    win32::hook::start_hooks(
        tx.clone(),
        cfg.take_over_win_key,
        cfg.take_over_start_button,
    );

    // 启动系统托盘图标、全局快捷键与系统主题变更监听
    win32::shell::start_tray_and_hotkey(tx.clone(), cfg.show_tray_icon, cfg.hotkey.clone());

    // 后台同步登录计划任务（不阻塞首帧显示）
    sync_logon_task_async();

    // 共享应用内更新器 + 安装版后台定时检查更新（启动 1 分钟后首检，之后每 24 小时一次）
    let updater = Updater::new();
    if updater::is_installed() {
        let upd_bg = updater.clone();
        let _ = std::thread::Builder::new()
            .name("AutoUpdateTimer".to_string())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(60));
                updater::clean_up_downloads();
                loop {
                    let latest_cfg = ConfigStore::load();
                    if latest_cfg.auto_check_update {
                        let notified_before = latest_cfg.notified_update.clone();
                        upd_bg.check_async(
                            true,
                            Some(Box::new(move |info| {
                                if notified_before.as_deref() != Some(info.version_str.as_str()) {
                                    win32::shell::show_tray_balloon(
                                        tr::update_notification(),
                                        &tr::update_hint(&info.version_str),
                                    );
                                    let mut c = ConfigStore::load();
                                    c.notified_update = Some(info.version_str);
                                    ConfigStore::save(&c);
                                }
                            })),
                        );
                    }
                    std::thread::sleep(Duration::from_secs(24 * 3600));
                }
            });
    }

    let init_w = cfg.width.max(480.0) as f32;
    let init_h = cfg.height.max(420.0) as f32;
    let initial_show = !background && !open_settings && pin_arg.is_none();

    application().run(move |cx: &mut App| {
        ui::search_input::bind_keys(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                Size::new(px(init_w), px(init_h)),
                cx,
            ))),
            titlebar: None,
            focus: initial_show,
            show: initial_show,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            window_decorations: Some(WindowDecorations::Client),
            ..WindowOptions::default()
        };

        let cfg_for_view = cfg.clone();
        let tx_for_view = tx.clone();
        let upd_for_view = updater.clone();
        let pin_for_view = pin_arg.clone();
        cx.open_window(options, move |window, cx| {
            cx.new(|cx| {
                StartView::new(
                    cfg_for_view,
                    tx_for_view,
                    rx,
                    upd_for_view,
                    initial_show,
                    pin_for_view,
                    open_settings,
                    window,
                    cx,
                )
            })
        })
        .detach_and_log_err(cx);
    });

    win32::hook::stop_hooks();
}
