//! UI-only preferences, isolated beside the selected engine catalog.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiPreferences {
    pub sound_enabled: bool,
    pub sound_volume: u8,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            sound_enabled: true,
            sound_volume: 35,
        }
    }
}

impl UiPreferences {
    pub fn validate(&self) -> Result<(), String> {
        if self.sound_volume > 100 {
            return Err("音量必须在 0 到 100 之间".into());
        }
        Ok(())
    }
}

pub struct UiSettings {
    pub values: UiPreferences,
    pub path: Option<PathBuf>,
    pub notice: Option<String>,
    load_error: Option<String>,
}

impl UiSettings {
    /// Loads without creating directories or files. Appending to the complete
    /// filename also isolates catalogs that differ only by their extension.
    pub fn new(engine_config_path: Option<&Path>) -> Self {
        let path = engine_config_path.map(sidecar_path).transpose();
        let (path, error) = match path {
            Ok(path) => (path, None),
            Err(error) => (None, Some(error)),
        };
        let mut settings = Self {
            values: UiPreferences::default(),
            path,
            notice: error.clone(),
            load_error: error,
        };
        if let Some(path) = &settings.path {
            match load_or_default(path) {
                Ok(values) => settings.values = values,
                Err(error) => {
                    settings.notice = Some(error.clone());
                    settings.load_error = Some(error);
                }
            }
        }
        settings
    }

    /// Call only for an explicit user change. Invalid or unreadable existing
    /// preferences remain protected even when the UI is using default values.
    pub fn save(&mut self) -> Result<(), String> {
        let result = self.save_values();
        if let Err(error) = &result {
            self.notice = Some(error.clone());
        }
        result
    }

    fn save_values(&mut self) -> Result<(), String> {
        if let Some(error) = &self.load_error {
            return Err(format!(
                "音效偏好未能安全加载，请修复文件并重启后再保存：{error}"
            ));
        }
        self.values.validate()?;
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| "未找到引擎配置路径，无法保存音效偏好".to_owned())?;
        // Also protect a malformed file created or edited since startup.
        if let Err(error) = load_or_default(path) {
            self.load_error = Some(error.clone());
            return Err(error);
        }
        let text = toml::to_string_pretty(&self.values)
            .map_err(|error| format!("无法生成音效偏好配置：{error}"))?;
        let directory = path
            .parent()
            .ok_or_else(|| format!("音效偏好路径缺少父目录：{}", path.display()))?;
        fs::create_dir_all(directory)
            .map_err(|error| format!("无法创建音效偏好目录 {}：{error}", directory.display()))?;
        write_atomic(path, &text, |temporary, destination| {
            fs::rename(temporary, destination)
        })
        .map_err(|error| format!("无法保存音效偏好 {}：{error}", path.display()))?;
        self.notice = Some(format!("音效偏好已保存：{}", path.display()));
        Ok(())
    }
}

fn sidecar_path(engine_config_path: &Path) -> Result<PathBuf, String> {
    let mut filename = engine_config_path
        .file_name()
        .ok_or_else(|| "引擎配置路径必须包含文件名".to_owned())?
        .to_os_string();
    filename.push(".ui.toml");
    let path = engine_config_path.with_file_name(filename);
    std::path::absolute(&path)
        .map_err(|error| format!("无法解析音效偏好路径 {}：{error}", path.display()))
}

fn load_or_default(path: &Path) -> Result<UiPreferences, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(UiPreferences::default());
        }
        Err(error) => {
            return Err(format!("无法读取音效偏好 {}：{error}", path.display()));
        }
    };
    let values: UiPreferences = toml::from_str(&text)
        .map_err(|error| format!("音效偏好配置无效 {}：{error}", path.display()))?;
    values
        .validate()
        .map_err(|error| format!("音效偏好配置无效 {}：{error}", path.display()))?;
    Ok(values)
}

static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);

fn create_temporary(directory: &Path) -> io::Result<(PathBuf, fs::File)> {
    for _ in 0..128 {
        let counter = NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            ".xiangqi-forge-ui-{}-{counter}.tmp",
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "无法创建名称唯一的音效偏好临时文件",
    ))
}

fn write_atomic(
    path: &Path,
    text: &str,
    replace: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "缺少父目录"))?;
    let (temporary_path, mut file) = create_temporary(directory)?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    // Close before replacement or cleanup, including on Windows. Never remove
    // the destination first, and only clean up the temporary file we created.
    drop(file);
    let result = result.and_then(|()| replace(&temporary_path, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    struct TempDirectory(PathBuf);

    impl TempDirectory {
        fn new() -> Self {
            loop {
                let counter = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "xiangqi-forge-ui-preferences-{}-{counter}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create test directory: {error}"),
                }
            }
        }

        fn config(&self) -> PathBuf {
            self.0.join("配置 with spaces/engines.toml")
        }

        fn existing(&self, text: &str) -> (PathBuf, PathBuf) {
            let config = self.config();
            let sidecar = sidecar_path(&config).unwrap();
            fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
            fs::write(&sidecar, text).unwrap();
            (config, sidecar)
        }
    }

    impl Drop for TempDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn defaults_and_loading_never_create_files_or_directories() {
        let temp = TempDirectory::new();
        let config = temp.config();
        let settings = UiSettings::new(Some(&config));
        assert_eq!(settings.values, UiPreferences::default());
        assert!(settings.values.sound_enabled);
        assert_eq!(settings.values.sound_volume, 35);
        assert_eq!(
            settings.path,
            Some(config.with_file_name("engines.toml.ui.toml"))
        );
        assert!(settings.notice.is_none());
        assert!(!config.parent().unwrap().exists());
        let mut no_path = UiSettings::new(None);
        assert_eq!(no_path.values, UiPreferences::default());
        assert!(no_path.path.is_none());
        assert!(no_path.save().is_err());
        assert!(fs::read_dir(&temp.0).unwrap().next().is_none());
    }

    #[test]
    fn explicit_save_roundtrips_and_replaces_only_the_sidecar() {
        let temp = TempDirectory::new();
        let config = temp.config();
        let mut settings = UiSettings::new(Some(&config));
        settings.values.sound_enabled = false;
        settings.values.sound_volume = 0;
        settings.save().unwrap();
        assert_eq!(UiSettings::new(Some(&config)).values, settings.values);
        fs::write(&config, "engine catalog is unrelated").unwrap();
        settings.values.sound_enabled = true;
        settings.values.sound_volume = 100;
        settings.save().unwrap();
        assert_eq!(UiSettings::new(Some(&config)).values, settings.values);
        assert_eq!(
            fs::read_to_string(&config).unwrap(),
            "engine catalog is unrelated"
        );
        assert_eq!(fs::read_dir(config.parent().unwrap()).unwrap().count(), 2);
    }

    #[test]
    fn config_overrides_have_independent_sidecars_even_with_same_stem() {
        let temp = TempDirectory::new();
        let first = temp.0.join("engines.toml");
        let second = temp.0.join("engines.json");
        let third = temp.0.join("engines.toml.ui.toml");
        let mut a = UiSettings::new(Some(&first));
        let b = UiSettings::new(Some(&second));
        let c = UiSettings::new(Some(&third));
        assert_ne!(a.path, b.path);
        assert_ne!(a.path, c.path);
        assert_ne!(c.path.as_deref(), Some(third.as_path()));
        a.values.sound_volume = 77;
        a.save().unwrap();
        assert_eq!(UiSettings::new(Some(&first)).values.sound_volume, 77);
        assert_eq!(UiSettings::new(Some(&second)).values.sound_volume, 35);
        assert!(!second.exists());
    }

    #[test]
    fn optional_fields_default_without_rewriting_the_existing_file() {
        let temp = TempDirectory::new();
        let text = "# user comment\nsound_enabled = false\n";
        let (config, sidecar) = temp.existing(text);
        let settings = UiSettings::new(Some(&config));
        assert!(!settings.values.sound_enabled);
        assert_eq!(settings.values.sound_volume, 35);
        assert!(settings.notice.is_none());
        assert_eq!(fs::read_to_string(sidecar).unwrap(), text);
    }

    #[test]
    fn malformed_invalid_and_unknown_fields_block_overwrite() {
        for text in [
            "sound_enabled = [",
            "sound_enabled = 'yes'",
            "sound_volume = 101",
            "sound_volume = 256",
            "sound_volume = -1",
            "sound_volume = 2.5",
            "sound_enabled = true\nsound_enabled = false",
            "unrecognized_preference = true",
        ] {
            let temp = TempDirectory::new();
            let (config, sidecar) = temp.existing(text);
            let mut settings = UiSettings::new(Some(&config));
            assert_eq!(settings.values, UiPreferences::default());
            assert!(settings.notice.is_some());
            settings.notice = None;
            settings.values.sound_volume = 50;
            assert!(settings.save().is_err());
            assert!(settings.notice.is_some());
            assert_eq!(fs::read_to_string(sidecar).unwrap(), text);
        }
    }

    #[test]
    fn invalid_edits_and_later_corruption_preserve_previous_contents() {
        let temp = TempDirectory::new();
        let (config, sidecar) = temp.existing("sound_volume = 22\n");
        let mut settings = UiSettings::new(Some(&config));
        settings.values.sound_volume = 101;
        assert!(settings.save().is_err());
        assert_eq!(fs::read_to_string(&sidecar).unwrap(), "sound_volume = 22\n");
        settings.values.sound_volume = 23;
        fs::write(&sidecar, "sound_volume = broken").unwrap();
        assert!(settings.save().is_err());
        assert_eq!(
            fs::read_to_string(sidecar).unwrap(),
            "sound_volume = broken"
        );
    }

    #[test]
    fn unreadable_file_and_invalid_path_use_defaults_and_block_save() {
        let temp = TempDirectory::new();
        let config = temp.config();
        let sidecar = sidecar_path(&config).unwrap();
        fs::create_dir_all(&sidecar).unwrap();
        let mut settings = UiSettings::new(Some(&config));
        assert_eq!(settings.values, UiPreferences::default());
        assert!(settings.notice.is_some());
        assert!(settings.save().is_err());
        assert!(sidecar.is_dir());
        let mut invalid = UiSettings::new(Some(Path::new("")));
        assert!(invalid.path.is_none());
        assert!(invalid.notice.is_some());
        assert!(invalid.save().is_err());
    }

    #[test]
    fn failed_atomic_replacement_preserves_old_file_and_cleans_temporary() {
        let temp = TempDirectory::new();
        let path = temp.0.join("preferences.toml");
        fs::write(&path, "old bytes").unwrap();
        let result = write_atomic(&path, "replacement bytes", |temporary, destination| {
            assert_eq!(temporary.parent(), destination.parent());
            assert_eq!(fs::read_to_string(temporary).unwrap(), "replacement bytes");
            assert_eq!(fs::read_to_string(destination).unwrap(), "old bytes");
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "test replacement failure",
            ))
        });
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old bytes");
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[test]
    fn temporary_files_are_unique_and_do_not_truncate_each_other() {
        let temp = TempDirectory::new();
        let (first_path, mut first) = create_temporary(&temp.0).unwrap();
        first.write_all(b"keep").unwrap();
        drop(first);
        let (second_path, second) = create_temporary(&temp.0).unwrap();
        drop(second);
        assert_ne!(first_path, second_path);
        assert_eq!(fs::read(first_path).unwrap(), b"keep");
    }
}
