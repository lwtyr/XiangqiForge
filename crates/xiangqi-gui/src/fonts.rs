//! Loads a Chinese font at startup without copying or downloading system fonts.

use std::env;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ab_glyph::{Font, FontRef};
use eframe::egui;

const FONT_NAME: &str = "xiangqiforge-chinese";
const MAX_FONT_BYTES: u64 = 128 * 1024 * 1024;
// The exact board faces, river caption and a small set of basic menu labels.
// Do not require an entire CJK block: a useful font need not contain every Hanzi.
const REQUIRED_GLYPHS: &str =
    "帥仕相傌俥炮兵將士象馬車砲卒楚河汉界中国棋盘红黑方新对局引擎开始停止设置退出";

// Keep the first successfully cached font alive for the process so both cloned
// FontDefinitions and epaint's parser can borrow the same file buffer.
static LOADED_FONT: OnceLock<LoadedFont> = OnceLock::new();

struct LoadedFont {
    path: PathBuf,
    bytes: Vec<u8>,
    index: u32,
}

/// Installs validated Chinese fallbacks while preserving egui's default fonts.
///
/// Call during app creation, before drawing Chinese text. The returned path can
/// be shown in diagnostics. For initial selection, `XIANGQIFORGE_FONT`, when set,
/// is authoritative: a bad override returns an error so that a typo cannot
/// silently go unnoticed. Otherwise, only known system locations are checked.
///
/// After the first success, all contexts reuse the cached path, bytes and face.
/// Environment or font file changes require a restart. Failed loads are not cached.
/// Errors are bilingual and leave the context's current font definitions intact.
/// This module needs a direct `ab_glyph = "0.2"` dependency.
pub fn install(ctx: &egui::Context) -> Result<PathBuf, String> {
    let font = cached_font(&LOADED_FONT, load_chinese_font)?;
    ctx.set_fonts(font_definitions(&font.bytes, font.index));
    Ok(font.path.clone())
}

fn cached_font(
    cache: &OnceLock<LoadedFont>,
    loader: impl FnOnce() -> Result<LoadedFont, String>,
) -> Result<&LoadedFont, String> {
    if let Some(font) = cache.get() {
        return Ok(font);
    }
    let loaded = loader()?;
    // Another successful loader may win the race. Drop our losing buffer and
    // always return the cached winner, including its path and collection index.
    let _ = cache.set(loaded);
    Ok(cache
        .get()
        .expect("a successful font load initialized the cache"))
}

fn font_definitions(bytes: &'static [u8], index: u32) -> egui::FontDefinitions {
    let mut font = egui::FontData::from_static(bytes);
    font.index = index;
    let mut definitions = egui::FontDefinitions::default();
    definitions.font_data.insert(FONT_NAME.to_owned(), font);
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        definitions
            .families
            .entry(family)
            .or_default()
            .push(FONT_NAME.to_owned());
    }
    definitions
}

fn load_chinese_font() -> Result<LoadedFont, String> {
    let override_path = env::var_os("XIANGQIFORGE_FONT");
    if override_path.as_ref().is_some_and(|path| path.is_empty()) {
        return Err(font_error("XIANGQIFORGE_FONT is empty. 字体环境变量为空。"));
    }
    let candidates = match override_path {
        Some(path) => vec![PathBuf::from(path)],
        None => system_candidates(),
    };
    let mut errors = Vec::new();
    for path in &candidates {
        match load_font(path) {
            Ok((bytes, index)) => {
                return Ok(LoadedFont {
                    path: path.clone(),
                    bytes,
                    index,
                });
            }
            Err(error) => errors.push(format!("{}: {error}", path.display())),
        }
    }
    Err(font_error(&format!(
        "Checked / 已尝试：\n{}",
        errors.join("\n")
    )))
}

fn font_error(detail: &str) -> String {
    format!(
        "Could not load a Chinese font with all required chess characters. \
         无法加载包含所需棋子字形的中文字体。\n\
         Set XIANGQIFORGE_FONT to the path of an existing .ttf, .otf or .ttc font, then restart. \
         请将 XIANGQIFORGE_FONT 设为已有中文字体文件路径后重启。\n{detail}"
    )
}

fn load_font(path: &Path) -> Result<(Vec<u8>, u32), String> {
    let file = File::open(path).map_err(|error| format!("cannot open / 无法打开：{error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect / 无法读取属性：{error}"))?;
    if !metadata.is_file() {
        return Err("not a regular file / 不是普通文件".to_owned());
    }
    if metadata.len() == 0 || metadata.len() > MAX_FONT_BYTES {
        return Err("font is empty or larger than 128 MiB / 字体为空或大于128 MiB".to_owned());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_FONT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read / 无法读取：{error}"))?;
    if bytes.len() as u64 > MAX_FONT_BYTES {
        return Err("font is larger than 128 MiB / 字体大于128 MiB".to_owned());
    }
    // Validate with the same parser used by egui before passing it to set_fonts,
    // where invalid data would otherwise cause a panic during the next frame.
    let index = validate_font(&bytes)?;
    Ok((bytes, index))
}

fn validate_font(bytes: &[u8]) -> Result<u32, String> {
    std::panic::catch_unwind(|| select_face(bytes)).unwrap_or_else(|_| {
        Err("font parser rejected damaged data / 字体解析器拒绝损坏的数据".to_owned())
    })
}

fn select_face(bytes: &[u8]) -> Result<u32, String> {
    let count = if bytes.starts_with(b"ttcf") {
        let count: [u8; 4] = bytes
            .get(8..12)
            .ok_or("truncated font collection / 字体集合不完整")?
            .try_into()
            .map_err(|_| "invalid font collection / 字体集合无效")?;
        let count = u32::from_be_bytes(count);
        if count == 0 || count > 64 {
            return Err("invalid font collection face count / 字体集合字面数量无效".to_owned());
        }
        count
    } else {
        1
    };
    let mut best_missing: Option<Vec<char>> = None;
    for index in 0..count {
        let Ok(font) = FontRef::try_from_slice_and_index(bytes, index) else {
            continue;
        };
        let height = font.height_unscaled();
        if !height.is_finite()
            || height <= 0.0
            || !font
                .units_per_em()
                .is_some_and(|em| em.is_finite() && em > 0.0)
        {
            continue;
        }
        let missing: Vec<char> = REQUIRED_GLYPHS
            .chars()
            .filter(|&character| {
                let id = font.glyph_id(character);
                // Bitmap-only or empty glyphs cannot be rendered by egui either.
                id.0 == 0 || font.outline_glyph(id.with_scale(32.0)).is_none()
            })
            .collect();
        if missing.is_empty() {
            return Ok(index);
        }
        if best_missing
            .as_ref()
            .is_none_or(|previous| missing.len() < previous.len())
        {
            best_missing = Some(missing);
        }
    }
    match best_missing {
        Some(missing) => Err(format!(
            "missing required glyphs / 缺少必要字形：{}",
            missing.into_iter().collect::<String>()
        )),
        None => Err("invalid or unsupported font data / 字体数据无效或格式不支持".to_owned()),
    }
}

fn system_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(target_os = "windows")]
    {
        let mut roots = Vec::new();
        if let Some(windows) = env::var_os("WINDIR").filter(|value| !value.is_empty()) {
            roots.push(PathBuf::from(windows).join("Fonts"));
        }
        roots.push(PathBuf::from("C:/Windows/Fonts"));
        for root in roots {
            for name in [
                "msyh.ttc",
                "simhei.ttf",
                "msyhbd.ttc",
                "simsun.ttc",
                "msjh.ttc",
                "Deng.ttf",
                "arialuni.ttf",
            ] {
                paths.push(root.join(name));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for path in [
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/STHeiti Light.ttc",
            "/System/Library/Fonts/STHeiti Medium.ttc",
            "/System/Library/Fonts/Supplemental/Songti.ttc",
            "/Library/Fonts/Arial Unicode.ttf",
            "/Library/Fonts/NotoSansCJKsc-Regular.otf",
        ] {
            paths.push(PathBuf::from(path));
        }
        if let Some(home) = env::var_os("HOME") {
            paths.push(PathBuf::from(home).join("Library/Fonts/NotoSansCJKsc-Regular.otf"));
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        for path in [
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
            "/usr/share/fonts/truetype/arphic/uming.ttc",
            "/usr/local/share/fonts/NotoSansCJKsc-Regular.otf",
        ] {
            paths.push(PathBuf::from(path));
        }
        if let Some(home) = env::var_os("HOME") {
            let home = PathBuf::from(home);
            paths.push(home.join(".local/share/fonts/NotoSansCJKsc-Regular.otf"));
            paths.push(home.join(".fonts/NotoSansCJKsc-Regular.otf"));
        }
        if let Some(data) = env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
            paths.push(PathBuf::from(data).join("fonts/NotoSansCJKsc-Regular.otf"));
        }
    }
    // WINDIR commonly equals C:/Windows; try each location just once.
    let mut unique = Vec::new();
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    fn default_font() -> (&'static [u8], u32) {
        let font = egui::FontDefinitions::default()
            .font_data
            .into_values()
            .next()
            .expect("egui default_fonts is enabled");
        match font.font {
            Cow::Borrowed(bytes) => (bytes, font.index),
            Cow::Owned(_) => panic!("egui default font must have static bytes"),
        }
    }

    fn loaded_font(path: &str) -> LoadedFont {
        let (bytes, index) = default_font();
        LoadedFont {
            path: PathBuf::from(path),
            bytes: bytes.to_vec(),
            index,
        }
    }

    #[test]
    fn failed_load_leaves_cache_retryable() {
        let cache = OnceLock::new();
        let error = cached_font(&cache, || Err("font unavailable".to_owned())).err();
        assert_eq!(error.as_deref(), Some("font unavailable"));
        assert!(cache.get().is_none());

        let font = cached_font(&cache, || Ok(loaded_font("retry.ttf"))).unwrap();
        assert_eq!(font.path, PathBuf::from("retry.ttf"));
        assert!(std::ptr::eq(font, cache.get().unwrap()));
    }

    #[test]
    fn successful_load_is_cached_without_reloading() {
        let cache = OnceLock::new();
        let loaded = loaded_font("first.ttf");
        let bytes_ptr = loaded.bytes.as_ptr();
        let index = loaded.index;
        let first = cached_font(&cache, || Ok(loaded)).unwrap();
        let second = cached_font(&cache, || panic!("a cached font must skip the loader")).unwrap();

        assert!(std::ptr::eq(first, second));
        assert_eq!(second.path, PathBuf::from("first.ttf"));
        assert_eq!(second.bytes.as_ptr(), bytes_ptr);
        assert_eq!(second.index, index);
    }

    #[test]
    fn competing_load_returns_cached_winner() {
        let cache = OnceLock::new();
        let winner = loaded_font("winner.ttf");
        let bytes_ptr = winner.bytes.as_ptr();
        let index = winner.index;
        let font = cached_font(&cache, || {
            // Deterministically model another loader publishing between our
            // initial get and set, without depending on thread scheduling.
            assert!(cache.set(winner).is_ok());
            Ok(loaded_font("loser.ttf"))
        })
        .unwrap();

        assert!(std::ptr::eq(font, cache.get().unwrap()));
        assert_eq!(font.path, PathBuf::from("winner.ttf"));
        assert_eq!(font.bytes.as_ptr(), bytes_ptr);
        assert_eq!(font.index, index);
    }

    #[test]
    fn definitions_and_clones_borrow_the_same_font_bytes() {
        let (bytes, index) = default_font();
        assert!(FontRef::try_from_slice_and_index(bytes, index).is_ok());
        let definitions = font_definitions(bytes, index);
        let cloned = definitions.clone();

        for definitions in [&definitions, &cloned] {
            let font = &definitions.font_data[FONT_NAME];
            match &font.font {
                Cow::Borrowed(borrowed) => assert!(std::ptr::eq(*borrowed, bytes)),
                Cow::Owned(_) => panic!("font definitions must borrow the font buffer"),
            }
            assert_eq!(font.index, index);
        }
    }

    #[test]
    fn definitions_preserve_face_index_and_default_fallbacks() {
        let (bytes, _) = default_font();
        // Exercise collection metadata without asking the single-face fixture
        // to render this index.
        let definitions = font_definitions(bytes, 3);
        assert_eq!(definitions.font_data[FONT_NAME].index, 3);

        let defaults = egui::FontDefinitions::default();
        for (name, font) in &defaults.font_data {
            assert_eq!(definitions.font_data.get(name), Some(font));
        }
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            let original = &defaults.families[&family];
            let fallbacks = &definitions.families[&family];
            assert!(fallbacks.starts_with(original));
            assert_eq!(fallbacks.len(), original.len() + 1);
            assert_eq!(fallbacks.last().map(String::as_str), Some(FONT_NAME));
        }
    }

    #[test]
    fn corrupt_or_non_font_data_returns_errors_without_panicking() {
        for bytes in [
            &b""[..],
            &b"not a font"[..],
            &b"ttcf"[..],
            &b"ttcf\0\x01\0\0\0\0\0\0"[..],
            &b"ttcf\0\x01\0\0\0\0\0\x01"[..],
            &b"ttcf\0\x01\0\0\xff\xff\xff\xff"[..],
        ] {
            assert!(validate_font(bytes).is_err());
        }
    }

    #[test]
    fn required_glyphs_include_all_design_piece_faces() {
        for character in "帥仕相傌俥炮兵將士象馬車砲卒楚河汉界".chars() {
            assert!(REQUIRED_GLYPHS.contains(character));
        }
    }
}
