//! 动态磁贴后台服务与背景图片加载缓存
//!
//! 移植自 C# 版 `LiveTileService` 与 `StartWindow.ApplyBackgroundImage`：
//! - 系统监视：通过 Win32 `GetSystemTimes` + `GlobalMemoryStatusEx` 实时计算 CPU / 内存占用
//! - 照片轮播：后台递归扫描目标目录（最多 500 张，深度 4），每 8 秒为各照片磁贴错开加载缩略图
//! - 背景图片：后台解码图片为 BGRA `Arc<RenderImage>`，供开始屏幕按 5 种填充模式叠加渲染

use crate::i18n as tr;
use crate::config::{AppConfig, TileKind};
use crate::win32::shell::pictures_dir;
use crossbeam_channel::{Receiver, Sender, unbounded};
use gpui::RenderImage;
use image::{Frame, RgbaImage};
use smallvec::smallvec;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

/// 系统监视采样快照
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemMetrics {
    /// CPU 占用率（0.0 ~ 100.0）
    pub cpu_percent: f32,
    /// 内存占用率（0 ~ 100）
    pub mem_percent: u32,
    /// 已用物理内存（GB）
    pub mem_used_gb: f64,
    /// 总物理内存（GB）
    pub mem_total_gb: f64,
}

/// 已解码的渲染图像及其原始像素尺寸
#[derive(Clone)]
pub struct DecodedImage {
    pub image: Arc<RenderImage>,
    pub width: u32,
    pub height: u32,
}

enum BgTaskMsg {
    PhotoList {
        folder: String,
        files: Vec<PathBuf>,
    },
    PhotoReady {
        tile_id: String,
        img: DecodedImage,
    },
    BgImageReady {
        path: String,
        img: Option<DecodedImage>,
    },
}

/// 管理动态磁贴状态（CPU/内存、照片轮播）与背景图片解码缓存
pub struct LiveTileManager {
    last_idle: u64,
    last_kernel: u64,
    last_user: u64,
    tick: u64,
    pub sys: SystemMetrics,

    /// 按目录缓存的图片列表（小写目录键）
    photo_lists: HashMap<String, Vec<PathBuf>>,
    /// 正在扫描中的目录集合，避免重复启动扫描线程
    photo_scanning: HashSet<String>,
    /// 每个照片磁贴当前展示的轮播图片（键为 `tile.id`）
    photo_images: HashMap<String, DecodedImage>,
    /// 伪随机步进种子
    rng_state: u64,

    /// 当前背景图片路径与解码结果
    bg_requested_path: Option<String>,
    bg_image: Option<DecodedImage>,

    tx: Sender<BgTaskMsg>,
    rx: Receiver<BgTaskMsg>,
}

impl LiveTileManager {
    pub fn new() -> Self {
        let (tx, rx) = unbounded();
        let mut mgr = Self {
            last_idle: 0,
            last_kernel: 0,
            last_user: 0,
            tick: 0,
            sys: SystemMetrics::default(),
            photo_lists: HashMap::new(),
            photo_scanning: HashSet::new(),
            photo_images: HashMap::new(),
            rng_state: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64 ^ 0xA5A5_5A5A_1234_5678)
                .unwrap_or(0x1234_5678_9ABC_DEF0),
            bg_requested_path: None,
            bg_image: None,
            tx,
            rx,
        };
        // 首次采样初始化基准点
        let _ = mgr.sample_cpu();
        mgr.sample_memory();
        mgr
    }

    /// 配置中是否存在已启用的动态磁贴（用于窗口可见时决定是否需要每秒更新）
    pub fn has_active_live_tiles(cfg: &AppConfig) -> bool {
        cfg.groups.iter().any(|g| {
            g.tiles
                .iter()
                .any(|t| t.kind != TileKind::App && t.live_enabled)
        })
    }

    /// 消费后台图片解码/目录扫描结果；返回是否有新图片就绪需要重绘
    pub fn poll_updates(&mut self, cfg: &AppConfig) -> bool {
        let mut changed = false;
        let mut newly_scanned_folders = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                BgTaskMsg::PhotoList { folder, files } => {
                    let key = folder.to_ascii_lowercase();
                    self.photo_scanning.remove(&key);
                    let has_files = !files.is_empty();
                    self.photo_lists.insert(key.clone(), files);
                    if has_files {
                        newly_scanned_folders.push(key);
                    }
                }
                BgTaskMsg::PhotoReady { tile_id, img } => {
                    self.photo_images.insert(tile_id, img);
                    changed = true;
                }
                BgTaskMsg::BgImageReady { path, img } => {
                    if self.bg_requested_path.as_deref() == Some(path.as_str()) {
                        self.bg_image = img;
                        changed = true;
                    }
                }
            }
        }

        // 目录刚扫描完成时，立刻为使用该目录的照片磁贴触发首张图片加载
        if !newly_scanned_folders.is_empty() {
            let default_pic = pictures_dir();
            for g in &cfg.groups {
                for t in &g.tiles {
                    if t.kind == TileKind::Photos && t.live_enabled {
                        let folder = t
                            .target
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or(&default_pic);
                        let key = folder.to_ascii_lowercase();
                        if newly_scanned_folders.contains(&key) {
                            self.request_next_photo(&t.id, folder);
                        }
                    }
                }
            }
        }
        changed
    }

    /// 每秒触发一次（仅窗口可见时调用）：更新 CPU/内存与按 8 秒周期轮播照片
    pub fn tick_second(&mut self, cfg: &AppConfig) -> bool {
        if !Self::has_active_live_tiles(cfg) {
            return false;
        }
        self.tick = self.tick.wrapping_add(1);

        let mut has_sys = false;
        let mut has_clock_or_cal = false;
        let mut photos_to_update: Vec<(String, String)> = Vec::new();
        let default_pic = pictures_dir();

        for g in &cfg.groups {
            for t in &g.tiles {
                if !t.live_enabled {
                    continue;
                }
                match t.kind {
                    TileKind::Clock | TileKind::Calendar => has_clock_or_cal = true,
                    TileKind::System => has_sys = true,
                    TileKind::Photos => {
                        let hash = simple_hash(&t.id) % 8;
                        let need_load = !self.photo_images.contains_key(&t.id)
                            || (self.tick + hash) % 8 == 0;
                        if need_load {
                            let folder = t
                                .target
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or(&default_pic)
                                .to_string();
                            photos_to_update.push((t.id.clone(), folder));
                        }
                    }
                    TileKind::App => {}
                }
            }
        }

        if has_sys {
            if self.tick % 2 == 1 {
                self.sys.cpu_percent = self.sample_cpu();
            }
            self.sample_memory();
        }

        for (id, folder) in photos_to_update {
            self.request_next_photo(&id, &folder);
        }

        has_sys || has_clock_or_cal
    }

    /// 获取指定照片磁贴当前的轮播图像
    pub fn photo_for(&self, tile_id: &str) -> Option<&DecodedImage> {
        self.photo_images.get(tile_id)
    }

    /// 切换照片磁贴目录后重置其缓存并立刻加载新照片
    pub fn reset_photo_tile(&mut self, tile_id: &str, folder: Option<&str>) {
        self.photo_images.remove(tile_id);
        let default_pic = pictures_dir();
        let dir = folder
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&default_pic);
        self.photo_lists.remove(&dir.to_ascii_lowercase());
        self.request_next_photo(tile_id, dir);
    }

    /// 同步背景图片路径；路径变化时异步解码，清空时立即释放
    pub fn sync_background_image(&mut self, path: Option<&str>) {
        let normalized = path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if self.bg_requested_path == normalized {
            return;
        }
        self.bg_requested_path = normalized.clone();
        self.bg_image = None;
        let Some(p) = normalized else {
            return;
        };
        let tx = self.tx.clone();
        let _ = thread::Builder::new()
            .name("BgImageLoader".to_string())
            .spawn(move || {
                let img = decode_image_to_render(&p, 1920);
                let _ = tx.send(BgTaskMsg::BgImageReady { path: p, img });
            });
    }

    /// 获取当前背景图片
    pub fn background_image(&self) -> Option<&DecodedImage> {
        self.bg_image.as_ref()
    }

    fn request_next_photo(&mut self, tile_id: &str, folder: &str) {
        let key = folder.to_ascii_lowercase();
        let count = match self.photo_lists.get(&key) {
            Some(files) => files.len(),
            None => {
                if self.photo_scanning.insert(key) {
                    let folder_owned = folder.to_string();
                    let tx = self.tx.clone();
                    let _ = thread::Builder::new()
                        .name("PhotoScanner".to_string())
                        .spawn(move || {
                            let mut found = Vec::new();
                            scan_photos_recursive(Path::new(&folder_owned), 0, 4, &mut found, 500);
                            let _ = tx.send(BgTaskMsg::PhotoList {
                                folder: folder_owned,
                                files: found,
                            });
                        });
                }
                return;
            }
        };
        if count == 0 {
            return;
        }
        let idx = (self.next_rand() as usize) % count;
        let Some(file) = self.photo_lists.get(&key).and_then(|v| v.get(idx)).cloned() else {
            return;
        };
        let id = tile_id.to_string();
        let tx = self.tx.clone();
        let _ = thread::Builder::new()
            .name("PhotoDecoder".to_string())
            .spawn(move || {
                // 解码至 540px（高于 GPUI D3D11 512px 共享图集阈值），让满铺照片走独立纹理不污染图标图集
                if let Some(img) = decode_image_to_render(&file, 540) {
                    let _ = tx.send(BgTaskMsg::PhotoReady { tile_id: id, img });
                }
            });
    }

    fn next_rand(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn sample_cpu(&mut self) -> f32 {
        unsafe {
            let mut idle = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_err() {
                return self.sys.cpu_percent;
            }
            let i = filetime_to_u64(idle);
            let k = filetime_to_u64(kernel);
            let u = filetime_to_u64(user);
            let di = i.saturating_sub(self.last_idle);
            let dk = k.saturating_sub(self.last_kernel);
            let du = u.saturating_sub(self.last_user);
            self.last_idle = i;
            self.last_kernel = k;
            self.last_user = u;
            let total = dk.saturating_add(du);
            if total == 0 {
                return 0.0;
            }
            ((1.0 - di as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
        }
    }

    fn sample_memory(&mut self) {
        unsafe {
            let mut mem = MEMORYSTATUSEX {
                dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            if GlobalMemoryStatusEx(&mut mem).is_ok() {
                self.sys.mem_percent = mem.dwMemoryLoad;
                let total = mem.ullTotalPhys as f64 / 1_073_741_824.0;
                let used = mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys) as f64 / 1_073_741_824.0;
                self.sys.mem_total_gb = total;
                self.sys.mem_used_gb = used;
            }
        }
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn simple_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn scan_photos_recursive(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<PathBuf>,
    limit: usize,
) {
    if depth > max_depth || out.len() >= limit {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= limit {
            break;
        }
        let path = entry.path();
        if path.is_dir() {
            scan_photos_recursive(&path, depth + 1, max_depth, out, limit);
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let lower = ext.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "jpg" | "jpeg" | "png" | "bmp" | "gif" | "webp"
            ) {
                out.push(path);
            }
        }
    }
}

/// 解码本地图片并按最大边长缩放，转换为 GPUI D3D11 所需的 BGRA 字节序 `RenderImage`
fn decode_image_to_render<P: AsRef<Path>>(path: P, max_width: u32) -> Option<DecodedImage> {
    let dyn_img = image::open(path.as_ref()).ok()?;
    let resized = if dyn_img.width() > max_width {
        let new_h = ((dyn_img.height() as u64 * max_width as u64) / dyn_img.width().max(1) as u64)
            .max(1) as u32;
        dyn_img.thumbnail(max_width, new_h)
    } else {
        dyn_img
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut bgra = rgba.into_raw();
    // GPUI Windows D3D11 上传像素按 BGRA 解释，将 RGBA 的 R/B 通道互换
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let buf = RgbaImage::from_raw(w, h, bgra)?;
    let frame = Frame::new(buf);
    Some(DecodedImage {
        image: Arc::new(RenderImage::new(smallvec![frame])),
        width: w,
        height: h,
    })
}

/// 根据当前显示语言返回星期名称。
pub fn weekday_label(w: chrono::Weekday) -> &'static str {
    match w {
        chrono::Weekday::Mon => tr::monday(),
        chrono::Weekday::Tue => tr::tuesday(),
        chrono::Weekday::Wed => tr::wednesday(),
        chrono::Weekday::Thu => tr::thursday(),
        chrono::Weekday::Fri => tr::friday(),
        chrono::Weekday::Sat => tr::saturday(),
        chrono::Weekday::Sun => tr::sunday(),
    }
}
