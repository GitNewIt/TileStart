//! 语言包由 build.rs 转为静态字符串及格式化函数，渲染时无需解析 JSON。
use std::sync::atomic::{AtomicU8, Ordering};
use windows::Win32::Globalization::GetUserDefaultUILanguage;

const EN: u8 = 0;
const CN: u8 = 1;
const TW: u8 = 2;
// 第一次加载配置时可能需要创建示例分组，因此先按系统语言初始化。
static ACTIVE: std::sync::LazyLock<AtomicU8> = std::sync::LazyLock::new(|| {
    AtomicU8::new(resolve("System", unsafe { GetUserDefaultUILanguage() }))
});

fn resolve(language: &str, windows_id: u16) -> u8 {
    match language {
        "zh-CN" => CN,
        "zh-TW" => TW,
        "en" => EN,
        // Windows 的中文显示语言包括中国大陆、新加坡、台湾、香港和澳门。
        _ => match windows_id {
            0x0804 | 0x1004 | 0x0004 => CN,
            0x0404 | 0x0c04 | 0x1404 | 0x7c04 => TW,
            _ => EN,
        },
    }
}

pub fn is_english() -> bool {
    ACTIVE.load(Ordering::Relaxed) == EN
}

pub fn activate(language: &str) {
    ACTIVE.store(
        resolve(language, unsafe { GetUserDefaultUILanguage() }),
        Ordering::Relaxed,
    );
}

include!(concat!(env!("OUT_DIR"), "/messages.rs"));

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn system_language_and_manual_override() {
        for id in [0x0404, 0x0c04, 0x1404] {
            assert_eq!(resolve("System", id), TW);
        }
        for id in [0x0804, 0x1004] {
            assert_eq!(resolve("System", id), CN);
        }
        assert_eq!(resolve("System", 0x0411), EN);
        assert_eq!(resolve("en", 0x0804), EN);
        assert_eq!(resolve("zh-CN", 0x0409), CN);
        assert_eq!(resolve("zh-TW", 0x0804), TW);
    }
}
