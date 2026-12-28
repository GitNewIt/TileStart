//! 配置模型与持久化存储
//!
//! 完全兼容 C# 版 `%APPDATA%\TileStart\config.json`（PascalCase 字段名与枚举字符串），
//! 并通过 `extra` 字段无损保留未消费的扩展配置，确保 C# 与 Rust 版无缝切换。

use crate::i18n as tr;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 磁贴尺寸（以小磁贴为 1×1 基准格）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TileSize {
    Small,
    #[default]
    Medium,
    Wide,
    Large,
}

impl TileSize {
    /// 占用的列数（小格单位）
    pub fn col_span(self) -> usize {
        match self {
            TileSize::Small => 1,
            TileSize::Medium => 2,
            TileSize::Wide | TileSize::Large => 4,
        }
    }

    /// 占用的行数（小格单位）
    pub fn row_span(self) -> usize {
        match self {
            TileSize::Small => 1,
            TileSize::Medium | TileSize::Wide => 2,
            TileSize::Large => 4,
        }
    }

    /// 当前语言下的显示名称
    pub fn label(self) -> &'static str {
        match self {
            TileSize::Small => tr::small(),
            TileSize::Medium => tr::medium(),
            TileSize::Wide => tr::wide(),
            TileSize::Large => tr::large(),
        }
    }
}

/// 磁贴类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TileKind {
    #[default]
    App,
    Clock,
    Calendar,
    System,
    Photos,
}

/// 磁贴基础布局常量与换算（对齐 C# TileLayout）
#[derive(Debug, Clone, Copy)]
pub struct TileMetrics {
    /// 小磁贴边长（30..=60 的偶数，默认 48）
    pub cell: f32,
    /// 磁贴间距（固定 4px）
    pub gap: f32,
    /// 默认分组宽度（小格数：6 或 8）
    pub group_cells: usize,
    /// 全局是否显示磁贴标题
    pub show_titles: bool,
}

impl TileMetrics {
    pub const DEFAULT_CELL: f32 = 48.0;
    pub const MIN_CELL: f32 = 30.0;
    pub const MAX_CELL: f32 = 60.0;
    pub const GAP: f32 = 4.0;
    pub const GROUP_RIGHT_GAP: f32 = 24.0;
    pub const GROUP_HEADER_HEIGHT: f32 = 34.0;

    pub fn from_config(cfg: &AppConfig) -> Self {
        Self {
            cell: Self::normalize_cell(cfg.tile_cell as f32),
            gap: Self::GAP,
            group_cells: if cfg.group_medium_tiles == 4 { 8 } else { 6 },
            show_titles: cfg.show_tile_titles,
        }
    }

    /// 限制在 30..=60 并取偶数（非法浮点回退默认 48）
    pub fn normalize_cell(v: f32) -> f32 {
        if v.is_finite() {
            2.0 * (v.clamp(Self::MIN_CELL, Self::MAX_CELL) / 2.0).round()
        } else {
            Self::DEFAULT_CELL
        }
    }

    /// 单个小格步进（cell + gap）
    pub fn pitch(self) -> f32 {
        self.cell + self.gap
    }

    /// 相对默认 48px 的缩放比
    pub fn scale(self) -> f32 {
        self.cell / Self::DEFAULT_CELL
    }

    /// 磁贴像素宽
    #[allow(dead_code)]
    pub fn tile_width(self, size: TileSize) -> f32 {
        size.col_span() as f32 * self.pitch() - self.gap
    }

    /// 磁贴像素高
    pub fn tile_height(self, size: TileSize) -> f32 {
        size.row_span() as f32 * self.pitch() - self.gap
    }

    /// 铺满布局下图标四周的留白（对齐 C# Tile.FillPadding）
    pub fn fill_padding(self, size: TileSize) -> f32 {
        let base = match size {
            TileSize::Small => 4.0,
            TileSize::Large => 16.0,
            TileSize::Medium | TileSize::Wide => 8.0,
        };
        (base * self.scale()).round()
    }

    /// 磁贴当前显示尺寸应向图标管线请求的目标物理像素大小（1:1 对齐屏幕物理像素，避免 D3D11 无 Mipmap 降采样锯齿）
    pub fn icon_request_pixels(self, size: TileSize, is_fill: bool, scale_factor: f32) -> i32 {
        let dip = if is_fill {
            (self.tile_height(size) - 2.0 * self.fill_padding(size)).max(24.0)
        } else {
            self.icon_size(size)
        };
        let scale = scale_factor.clamp(1.0, 4.0);
        (dip * scale).round().clamp(24.0, 256.0) as i32
    }

    /// 磁贴内图标尺寸（与 C# 保持一致：小 26 / 中宽 32 / 大 96，按比例缩放）
    pub fn icon_size(self, size: TileSize) -> f32 {
        let base = match size {
            TileSize::Small => 26.0,
            TileSize::Large => 96.0,
            TileSize::Medium | TileSize::Wide => 32.0,
        };
        (base * self.scale()).round()
    }

    /// 某分组栏的逻辑宽度（含右侧 24px 间隔）
    pub fn group_column_width(self, cells: usize) -> f32 {
        cells as f32 * self.pitch() - self.gap + Self::GROUP_RIGHT_GAP
    }
}

/// 生成全局唯一 32 位十六进制 ID（与 C# `Guid.NewGuid().ToString("N")` 格式兼容）
pub fn new_tile_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;
    format!("{:016x}{:016x}", nanos ^ (pid << 32), seq.wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

fn default_true() -> bool {
    true
}
fn is_false(v: &bool) -> bool {
    !*v
}
fn default_win_key_monitor() -> String {
    "Mouse".to_string()
}
fn default_hotkey() -> String {
    "Ctrl+Alt+Z".to_string()
}
fn default_width() -> f64 {
    1060.0
}
fn default_app_list_width() -> f64 {
    AppConfig::DEFAULT_APP_LIST_WIDTH
}
fn default_height() -> f64 {
    700.0
}
fn default_alignment() -> String {
    "Auto".to_string()
}
fn default_style() -> String {
    "Win11".to_string()
}
fn default_language() -> String {
    "System".into()
}

fn default_theme() -> String {
    "System".to_string()
}
fn default_version() -> i32 {
    2
}
fn default_bg_opacity() -> f64 {
    0.85
}
fn default_bg_img_opacity() -> f64 {
    0.6
}
fn default_bg_img_fit() -> String {
    "Fill".to_string()
}
fn default_tile_style() -> String {
    "Transparent".to_string()
}
fn default_tile_cell() -> f64 {
    TileMetrics::DEFAULT_CELL as f64
}
fn default_tile_content_layout() -> String {
    "Stacked".to_string()
}
fn default_group_medium_tiles() -> i32 {
    3
}

/// 单个磁贴数据（兼容 C# `Tile` JSON 结构）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Tile {
    #[serde(default = "new_tile_id")]
    pub id: String,
    #[serde(default)]
    pub kind: TileKind,
    #[serde(default)]
    pub title: String,
    /// 只有新建且未经重命名的动态磁贴会自动翻译。旧配置不推断标题来源。
    #[serde(default, skip_serializing_if = "is_false")]
    pub use_default_title: bool,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
    /// 可选启动工作目录（留空则自动取目标文件所在目录）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    /// 始终以管理员身份运行（false 时省略以保持与 C# 版配置整洁兼容）
    #[serde(default, skip_serializing_if = "is_false")]
    pub run_as_admin: bool,
    /// 可选单个磁贴自定义图标路径（支持 .png / .ico / .jpg / .webp / .exe / .lnk）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_icon: Option<String>,
    #[serde(default)]
    pub size: TileSize,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default = "default_true")]
    pub show_title: bool,
    #[serde(default = "default_true")]
    pub live_enabled: bool,
    #[serde(default)]
    pub row: Option<i32>,
    #[serde(default)]
    pub col: Option<i32>,
    /// 保留未知字段，避免覆盖 C# 扩展属性
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Tile {
    pub fn new_app(title: impl Into<String>, target: impl Into<String>, size: TileSize) -> Self {
        Self {
            id: new_tile_id(),
            kind: TileKind::App,
            title: title.into(),
            use_default_title: false,
            target: Some(target.into()),
            arguments: None,
            working_directory: None,
            run_as_admin: false,
            custom_icon: None,
            size,
            color: None,
            show_title: true,
            live_enabled: true,
            row: None,
            col: None,
            extra: serde_json::Map::new(),
        }
    }

    pub fn display_title(&self) -> &str {
        if self.use_default_title {
            Self::live_defaults(self.kind).0
        } else {
            &self.title
        }
    }

    fn live_defaults(kind: TileKind) -> (&'static str, TileSize, Option<String>) {
        match kind {
            TileKind::Clock => (tr::clock(), TileSize::Wide, None),
            TileKind::Calendar => (tr::calendar(), TileSize::Medium, None),
            TileKind::System => (tr::system_monitor(), TileSize::Medium, None),
            TileKind::Photos => (tr::photos(), TileSize::Wide, None),
            TileKind::App => (tr::app(), TileSize::Medium, None),
        }
    }

    pub fn new_live(kind: TileKind) -> Self {
        let (title, size, target) = Self::live_defaults(kind);
        Self {
            id: new_tile_id(),
            kind,
            title: title.to_string(),
            use_default_title: true,
            target,
            arguments: None,
            working_directory: None,
            run_as_admin: false,
            custom_icon: None,
            size,
            color: None,
            show_title: true,
            live_enabled: true,
            row: None,
            col: None,
            extra: serde_json::Map::new(),
        }
    }
}

/// 磁贴分组（兼容 C# `TileGroup` JSON 结构）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TileGroup {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub tiles: Vec<Tile>,
    #[serde(default)]
    pub column: Option<i32>,
    #[serde(default)]
    pub row: Option<i32>,
    #[serde(default)]
    pub cells: Option<i32>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl TileGroup {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            tiles: Vec::new(),
            column: None,
            row: None,
            cells: None,
            extra: serde_json::Map::new(),
        }
    }

    /// 该分组实际使用的列数（小格单位：6 或 8）
    pub fn effective_cells(&self, default_cells: usize) -> usize {
        self.cells
            .map(|c| c.clamp(4, 12) as usize)
            .unwrap_or(default_cells)
    }
}

/// 根配置对象（完全兼容 C# `AppConfig` JSON 结构）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AppConfig {
    /// System 跟随 Windows 显示语言，其余取内置语言包的标识。
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub groups: Vec<TileGroup>,
    /// 仅在新建主实例时请求 Windows 管理员权限，不影响单块磁贴的启动设置。
    #[serde(default)]
    pub run_as_admin: bool,
    #[serde(default = "default_true")]
    pub take_over_win_key: bool,
    #[serde(default = "default_true")]
    pub take_over_start_button: bool,
    #[serde(default = "default_true")]
    pub show_tray_icon: bool,
    #[serde(default)]
    pub show_after_pin: bool,
    /// 启动磁贴或应用后保持开始屏幕打开（默认关闭）
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep_open_after_launch: bool,
    #[serde(default)]
    pub auto_check_update: bool,
    #[serde(default)]
    pub notified_update: Option<String>,
    #[serde(default = "default_win_key_monitor")]
    pub win_key_monitor: String,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,

    // 位置与大小（DIP）
    #[serde(default = "default_width")]
    pub width: f64,
    #[serde(default = "default_true")]
    pub rail_user: bool,
    #[serde(default = "default_true")]
    pub rail_docs: bool,
    #[serde(default = "default_true")]
    pub rail_pics: bool,
    #[serde(default = "default_true")]
    pub rail_settings: bool,
    #[serde(default)]
    pub app_list_collapsed: bool,
    /// 左侧应用列表展开时的宽度（DIP）；读取时请用 `expanded_list_width` / `visible_list_width`
    #[serde(default = "default_app_list_width")]
    pub app_list_width: f64,
    #[serde(default = "default_height")]
    pub height: f64,
    #[serde(default = "default_alignment")]
    pub alignment: String,
    #[serde(default)]
    pub margin: f64,

    // 外观
    #[serde(default = "default_style")]
    pub style: String,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default)]
    pub background_color: Option<String>,
    #[serde(default = "default_version")]
    pub version: i32,
    #[serde(default = "default_bg_opacity")]
    pub background_opacity: f64,
    #[serde(default = "default_true")]
    pub blur_background: bool,
    #[serde(default)]
    pub background_image: Option<String>,
    #[serde(default = "default_bg_img_opacity")]
    pub background_image_opacity: f64,
    #[serde(default = "default_bg_img_fit")]
    pub background_image_fit: String,
    #[serde(default = "default_tile_style")]
    pub tile_style: String,
    #[serde(default = "default_tile_cell")]
    pub tile_cell: f64,
    #[serde(default = "default_true")]
    pub show_tile_titles: bool,
    #[serde(default = "default_tile_content_layout")]
    pub tile_content_layout: String,
    #[serde(default = "default_group_medium_tiles")]
    pub group_medium_tiles: i32,
    #[serde(default)]
    pub tile_color: Option<String>,

    /// 保留未知字段，确保向前/向后兼容
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            groups: Vec::new(),
            language: default_language(),
            take_over_win_key: true,
            run_as_admin: false,
            take_over_start_button: true,
            show_tray_icon: true,
            show_after_pin: false,
            keep_open_after_launch: false,
            auto_check_update: false,
            notified_update: None,
            win_key_monitor: default_win_key_monitor(),
            hotkey: default_hotkey(),
            width: default_width(),
            rail_user: true,
            rail_docs: true,
            rail_pics: true,
            rail_settings: true,
            app_list_collapsed: false,
            app_list_width: default_app_list_width(),
            height: default_height(),
            alignment: default_alignment(),
            margin: 0.0,
            style: default_style(),
            theme: default_theme(),
            background_color: None,
            version: default_version(),
            background_opacity: default_bg_opacity(),
            blur_background: true,
            background_image: None,
            background_image_opacity: default_bg_img_opacity(),
            background_image_fit: default_bg_img_fit(),
            tile_style: default_tile_style(),
            tile_cell: default_tile_cell(),
            show_tile_titles: true,
            tile_content_layout: default_tile_content_layout(),
            group_medium_tiles: default_group_medium_tiles(),
            tile_color: None,
            extra: serde_json::Map::new(),
        }
    }
}

impl AppConfig {
    /// 应用列表默认宽度（对齐 C# 原版 290px）
    pub const DEFAULT_APP_LIST_WIDTH: f64 = 290.0;
    pub const MIN_APP_LIST_WIDTH: f64 = 200.0;
    pub const MAX_APP_LIST_WIDTH: f64 = 480.0;

    /// 应用列表展开时的宽度，限制在允许范围内（防止手动改坏配置文件）
    pub fn expanded_list_width(&self) -> f64 {
        self.app_list_width
            .clamp(Self::MIN_APP_LIST_WIDTH, Self::MAX_APP_LIST_WIDTH)
    }

    /// 应用列表当前实际占用的宽度，收起时为 0
    pub fn visible_list_width(&self) -> f64 {
        if self.app_list_collapsed {
            0.0
        } else {
            self.expanded_list_width()
        }
    }

    /// 当前窗口宽度：`width` 始终按列表展开保存，列表收起时减去列表宽
    pub fn window_width(&self) -> f64 {
        self.width - self.expanded_list_width() + self.visible_list_width()
    }

    /// 修改应用列表宽度，并让窗口同步变宽或变窄，保持磁贴区宽度不变
    pub fn set_app_list_width(&mut self, width: f64) {
        let old = self.expanded_list_width();
        self.app_list_width = width;
        self.width += self.expanded_list_width() - old;
    }
}

/// 配置文件路径管理与读写
pub struct ConfigStore;

impl ConfigStore {
    /// `%APPDATA%\TileStart`
    pub fn dir() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("TileStart")
    }

    /// `%APPDATA%\TileStart\config.json`
    pub fn file_path() -> PathBuf {
        Self::dir().join("config.json")
    }

    /// 加载配置；读取失败时备份损坏文件并回退默认配置
    pub fn load() -> AppConfig {
        let path = Self::file_path();
        if path.exists() {
            match fs::read_to_string(&path) {
                Ok(text) => {
                    // 去除 UTF-8 BOM（兼容部分手动编辑工具）
                    let clean = text.trim_start_matches('\u{feff}');
                    match serde_json::from_str::<AppConfig>(clean) {
                        Ok(mut cfg) => {
                            if cfg.version < 2 {
                                if cfg
                                    .background_color
                                    .as_deref()
                                    .is_some_and(|c| c.eq_ignore_ascii_case("#1E1E1E"))
                                {
                                    cfg.background_color = None;
                                }
                                cfg.version = 2;
                            }
                            return cfg;
                        }
                        Err(err) => {
                            log_error(&format!("解析 config.json 失败: {err}"));
                            let _ = fs::copy(&path, path.with_extension("json.broken"));
                        }
                    }
                }
                Err(err) => {
                    log_error(&format!("读取 config.json 失败: {err}"));
                }
            }
        }
        Self::create_default()
    }

    /// 原子保存配置（先写 `.tmp` 再覆盖，避免断电或崩溃导致配置损坏）
    pub fn save(cfg: &AppConfig) {
        let dir = Self::dir();
        if let Err(err) = fs::create_dir_all(&dir) {
            log_error(&format!("创建配置目录失败: {err}"));
            return;
        }
        let path = Self::file_path();
        let tmp = dir.join("config.json.tmp");
        match serde_json::to_string_pretty(cfg) {
            Ok(json) => {
                if let Err(err) = fs::write(&tmp, json.as_bytes()) {
                    log_error(&format!("写入临时配置失败: {err}"));
                    return;
                }
                if let Err(err) = fs::rename(&tmp, &path) {
                    // Windows 下目标已存在时 rename 可能受占用影响，回退直接覆盖
                    if let Err(err2) = fs::copy(&tmp, &path) {
                        log_error(&format!("保存 config.json 失败: {err} / {err2}"));
                    }
                    let _ = fs::remove_file(&tmp);
                }
            }
            Err(err) => log_error(&format!("序列化配置失败: {err}")),
        }
    }

    /// 生成首次启动的默认分组与磁贴（与 C# 版保持一致）
    pub fn create_default() -> AppConfig {
        let win_dir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
        let sys_dir = format!(r"{win_dir}\System32");

        let mut g1 = TileGroup::new(tr::productivity());
        g1.tiles.push(Tile::new_live(TileKind::Clock));
        g1.tiles.push(Tile::new_live(TileKind::Calendar));
        g1.tiles.push(Tile::new_live(TileKind::System));
        g1.tiles.push(Tile::new_app(
            tr::explorer(),
            format!(r"{win_dir}\explorer.exe"),
            TileSize::Medium,
        ));
        g1.tiles.push(Tile::new_app(
            tr::settings(),
            r"shell:AppsFolder\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
            TileSize::Medium,
        ));
        g1.tiles.push(Tile::new_app(
            tr::notepad(),
            r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
            TileSize::Small,
        ));
        g1.tiles.push(Tile::new_app(
            tr::calculator(),
            r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            TileSize::Small,
        ));
        g1.tiles.push(Tile::new_app(
            tr::cmd(),
            format!(r"{sys_dir}\cmd.exe"),
            TileSize::Small,
        ));
        g1.tiles.push(Tile::new_app(
            tr::task_manager(),
            format!(r"{sys_dir}\Taskmgr.exe"),
            TileSize::Small,
        ));

        let mut g2 = TileGroup::new(tr::entertainment());
        g2.tiles.push(Tile::new_live(TileKind::Photos));
        g2.tiles.push(Tile::new_app(
            "Microsoft Edge",
            r"shell:AppsFolder\MSEdge",
            TileSize::Medium,
        ));
        g2.tiles.push(Tile::new_app(
            "Microsoft Store",
            r"shell:AppsFolder\Microsoft.WindowsStore_8wekyb3d8bbwe!App",
            TileSize::Medium,
        ));

        AppConfig {
            groups: vec![g1, g2],
            ..AppConfig::default()
        }
    }
}

/// 将错误日志追加到 `%APPDATA%\TileStart\error.log`
pub fn log_error(msg: &str) {
    let dir = ConfigStore::dir();
    let _ = fs::create_dir_all(&dir);
    let log_path = dir.join("error.log");
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let line = format!("[{now}] [Rust] {msg}\n");
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(log_path) {
        use std::io::Write;
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod app_list_width_tests {
    use super::AppConfig;

    #[test]
    fn changing_list_width_keeps_board_width() {
        for collapsed in [false, true] {
            let mut cfg = AppConfig {
                app_list_collapsed: collapsed,
                ..AppConfig::default()
            };
            let board = cfg.window_width() - cfg.visible_list_width();
            // 超出范围的值按上下限生效，来回调整后磁贴区宽度始终不变
            for (width, expected) in [(400.0, 400.0), (9999.0, 480.0), (0.0, 200.0), (290.0, 290.0)] {
                cfg.set_app_list_width(width);
                assert_eq!(cfg.expanded_list_width(), expected);
                assert_eq!(cfg.window_width() - cfg.visible_list_width(), board);
            }
            assert_eq!(cfg.width, AppConfig::default().width);
        }
    }

    #[test]
    fn old_config_uses_default_list_width() {
        let cfg: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.expanded_list_width(), AppConfig::DEFAULT_APP_LIST_WIDTH);
    }
}
