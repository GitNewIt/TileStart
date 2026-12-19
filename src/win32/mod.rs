//! Windows 底层系统集成模块
//!
//! 统一封装多显示器定位、低级键盘/鼠标钩子、开始按钮 UI Automation 定位、
//! 窗口亚克力/置顶/显隐控制、Shell 启动/电源/主题读取以及托盘与全局热键。

pub mod hook;
pub mod integration;
pub mod monitors;
pub mod privilege;
pub mod shell;
pub mod window_fx;

use monitors::Rect32;

/// 居中模态表单异步浏览回填的目标字段
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalPickField {
    TileTarget,
    TileWorkDir,
    TileIcon,
    AddUrlTarget,
}

/// 底层系统线程发往 GPUI 主界面的统一事件
#[derive(Debug, Clone)]
pub enum SystemEvent {
    /// 单击 Win 键（按设置选择鼠标所在屏或主屏）
    WinTapped,
    /// 点击某块显示器任务栏上的开始按钮（附带按钮物理像素矩形）
    StartButtonClicked(Rect32),
    /// 全局鼠标按下（用于点击开始菜单外部时自动隐藏）
    GlobalMouseDown(i32, i32),
    /// 全局快捷键触发
    HotkeyPressed,
    /// 单实例二次启动请求唤醒
    ShowRequested,
    /// 托盘左键或菜单「打开开始屏幕」
    TrayOpen,
    /// 托盘右键点击（附带鼠标屏幕物理坐标，用于弹出 GPUI 现代托盘菜单）
    TrayContextMenu(i32, i32),
    /// 托盘菜单或命令行请求打开独立设置中心窗口
    OpenSettings,
    /// 托盘菜单「关于与更新…」或更新气泡点击：直接打开设置中心的「关于」页
    OpenAbout,
    /// 托盘菜单「刷新应用列表」
    TrayRefresh,
    /// 托盘菜单「打开配置文件夹」
    TrayOpenConfigDir,
    /// 托盘菜单「退出」
    TrayExit,
    /// 新实例已确认权限，主视图保存最新磁贴和开关后再退出。
    AdminRestartReady(bool),
    /// Windows 系统浅色/深色模式或主题色发生变化
    ThemeChanged,
    /// 外部资源管理器右键菜单（--pin 命名管道）发来的固定路径
    PinFromExternal(String),
    /// 照片动态磁贴异步选择目录完成
    PhotoFolderPicked { tile_id: String, folder: String },
    /// 磁贴启动设置 / 添加路径弹窗异步选择文件或目录完成
    ModalFieldPicked { field: ModalPickField, path: String },
    /// 异步启动结果只对发起操作时的那次菜单显示有效。
    LaunchFinished {
        shown_at: std::time::Instant,
        target: String,
        result: Result<(), String>,
    },
    /// 设置中心修改配置后的实时同步通知
    SettingsUpdated(crate::config::AppConfig),
    /// 设置中心切换「预览开始屏幕」模式
    PreviewModeChanged(bool),
}
