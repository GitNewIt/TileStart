//! 单独的测试进程可以连续切换全局语言，不影响并行运行的拖放和启动测试。
#[allow(dead_code)]
#[path = "../src/config.rs"]
mod config;
#[allow(dead_code)]
#[path = "../src/i18n.rs"]
mod i18n;

use config::{AppConfig, Tile, TileKind};

#[test]
fn language_changes_preserve_names_and_translate_live_tiles() {
    let mut cfg: AppConfig = serde_json::from_str(
        r#"{"Groups":[{"Name":"工作效率","Tiles":[{"Kind":"Clock","Title":"时钟"}]}]}"#,
    )
    .unwrap();
    assert_eq!(cfg.language, "System");
    let mut clock = Tile::new_live(TileKind::Clock);
    for (lang, title, display, progress) in [
        ("en", "Clock", "Display language", "Downloading update… 24%"),
        ("zh-TW", "時鐘", "顯示語言", "正在下載更新… 24%"),
        ("zh-CN", "时钟", "显示语言", "正在下载更新… 24%"),
    ] {
        cfg.language = lang.into();
        i18n::activate(lang);
        assert_eq!(clock.display_title(), title);
        assert_eq!(i18n::language(), display);
        assert_eq!(i18n::progress(23.9), progress);
        assert!(i18n::pinned_item("a{1}b").contains("a{1}b"));
        cfg = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(cfg.language, lang);
        assert_eq!(cfg.groups[0].name, "工作效率");
        assert_eq!(cfg.groups[0].tiles[0].display_title(), "时钟");
    }
    clock.title = "我的时钟".into();
    clock.use_default_title = false;
    i18n::activate("en");
    assert_eq!(clock.display_title(), "我的时钟");
}
