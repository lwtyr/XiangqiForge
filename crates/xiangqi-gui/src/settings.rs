//! Startup arguments and editable engine catalog state. Nothing here launches an engine.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use xiangqi_engine::config::EngineCatalogSnapshot;
use xiangqi_engine::{ConfigError, EngineCatalog, EngineConfig, ProtocolKind};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupOptions {
    pub engine: Option<PathBuf>,
    pub config: Option<PathBuf>,
}

impl StartupOptions {
    /// Parses arguments after the program name. `None` requests help.
    /// Native path arguments remain lossless; configuration paths become absolute.
    pub fn parse_from(args: impl IntoIterator<Item = OsString>) -> Result<Option<Self>, String> {
        let mut args = args.into_iter();
        let mut options = Self::default();
        let mut help = false;
        while let Some(flag) = args.next() {
            if flag == "--help" || flag == "-h" {
                if help {
                    return Err("help was specified more than once".into());
                }
                help = true;
                continue;
            }
            let destination = if flag == "--engine" {
                &mut options.engine
            } else if flag == "--config" {
                &mut options.config
            } else {
                return Err(format!("unknown argument {:?}", flag));
            };
            if destination.is_some() {
                return Err(format!(
                    "{} was specified more than once",
                    flag.to_string_lossy()
                ));
            }
            let value = args
                .next()
                .ok_or_else(|| format!("{} requires a path", flag.to_string_lossy()))?;
            if value.is_empty() || value.to_string_lossy().starts_with('-') {
                return Err(format!(
                    "{} requires a path, received {:?}",
                    flag.to_string_lossy(),
                    value
                ));
            }
            let path = PathBuf::from(value);
            *destination = Some(if flag == "--config" {
                absolute_path(&path)?
            } else {
                path
            });
        }
        Ok(if help { None } else { Some(options) })
    }
}

#[derive(Debug, Clone)]
pub struct EngineDraft {
    pub name: String,
    pub executable: String,
    pub nnue: String,
    pub threads: String,
    pub hash: String,
    pub multipv: String,
    pub protocol: ProtocolKind,
    // Keep fields not exposed by the form, native paths, and original option
    // spelling/values. Comparing the form with this base detects explicit edits.
    base: EngineConfig,
}

impl EngineDraft {
    fn from_config(base: EngineConfig) -> Self {
        Self {
            name: base.name.clone(),
            executable: base.executable.to_string_lossy().into_owned(),
            nnue: option_value(&base.options, "EvalFile").to_owned(),
            threads: option_value(&base.options, "Threads").to_owned(),
            hash: option_value(&base.options, "Hash").to_owned(),
            multipv: option_value(&base.options, "MultiPV").to_owned(),
            protocol: base.protocol,
            base,
        }
    }

    pub fn set_executable(&mut self, path: PathBuf) {
        self.executable = path.to_string_lossy().into_owned();
        self.base.executable = path;
    }

    pub fn executable_path(&self) -> &Path {
        if self.executable == self.base.executable.to_string_lossy() {
            &self.base.executable
        } else {
            Path::new(&self.executable)
        }
    }

    fn empty() -> Self {
        let mut config = EngineConfig::new("gui-engine", PathBuf::new());
        config.name = "New engine".into();
        Self::from_config(config)
    }
}

pub struct EngineSettings {
    pub path: Option<PathBuf>,
    pub catalog: EngineCatalog,
    pub draft: EngineDraft,
    pub notice: Option<String>,
    selected: Option<String>,
    input_directory: Result<PathBuf, String>,
    load_error: Option<String>,
    snapshot: Option<EngineCatalogSnapshot>,
}

impl EngineSettings {
    pub fn new(config_override: Option<PathBuf>, engine_override: Option<PathBuf>) -> Self {
        let input_directory = std::env::current_dir().map_err(|error| {
            format!("cannot determine the directory for relative engine paths: {error}")
        });
        let path = match config_override {
            Some(path) => absolute_path(&path),
            None => default_config_path(std::env::consts::OS, |name| std::env::var_os(name)),
        };
        let (path, error) = match path {
            Ok(path) => (Some(path), None),
            Err(error) => (None, Some(error)),
        };
        let mut settings = Self {
            path,
            catalog: EngineCatalog::default(),
            draft: EngineDraft::empty(),
            notice: error.clone(),
            selected: None,
            input_directory,
            load_error: error,
            snapshot: None,
        };
        if settings.path.is_some() {
            // reload records any error and retains an empty, editable draft.
            let _ = settings.reload();
        }
        if let Some(executable) = engine_override {
            // A CLI request must not inherit another engine's options/arguments
            // or select an existing entry for an accidental later overwrite.
            settings.new_draft();
            let mut config = EngineConfig::new("gui-engine", executable);
            config.name = config
                .executable
                .file_stem()
                .unwrap_or_else(|| OsStr::new("Engine"))
                .to_string_lossy()
                .into_owned();
            settings.draft = EngineDraft::from_config(config);
        }
        settings
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub fn select(&mut self, id: &str) -> Result<(), String> {
        let engine = self
            .catalog
            .engines
            .iter()
            .find(|engine| engine.id == id)
            .ok_or_else(|| format!("engine {id:?} is not in the catalog"))?;
        self.draft = EngineDraft::from_config(engine.clone());
        self.selected = Some(engine.id.clone());
        Ok(())
    }

    /// Returns an independent, validated snapshot of a saved catalog entry.
    /// Pending edits and the selected draft are ignored. Paths, arguments, and
    /// option spelling/values are preserved without filesystem access or launch.
    pub fn participant_config(&self, id: &str) -> Result<EngineConfig, String> {
        let config = self
            .catalog
            .engines
            .iter()
            .find(|engine| engine.id == id)
            .ok_or_else(|| format!("engine {id:?} is not in the catalog"))?;
        validate_config(config)?;
        Ok(config.clone())
    }

    pub fn new_draft(&mut self) {
        self.selected = None;
        self.draft = EngineDraft::empty();
    }

    /// Only replaces the catalog and draft after a successful read/validation.
    /// A missing file is a new catalog; other errors block saves until reload.
    pub fn reload(&mut self) -> Result<(), String> {
        let result = self
            .path
            .as_deref()
            .ok_or_else(|| {
                "no user configuration directory is available; use --config <path>".to_owned()
            })
            .and_then(load_or_new);
        let (catalog, snapshot) = match result {
            Ok(loaded) => loaded,
            Err(error) => {
                self.notice = Some(error.clone());
                self.load_error = Some(error.clone());
                return Err(error);
            }
        };
        let selected = self
            .selected
            .as_ref()
            .and_then(|id| catalog.engines.iter().find(|engine| &engine.id == id))
            .or_else(|| catalog.engines.first());
        let draft = selected
            .cloned()
            .map(EngineDraft::from_config)
            .unwrap_or_else(EngineDraft::empty);
        self.selected = selected.map(|engine| engine.id.clone());
        self.catalog = catalog;
        self.draft = draft;
        self.load_error = None;
        self.notice = Some(if snapshot.is_missing() {
            "Configuration file does not exist yet. Save creates it.".into()
        } else {
            "Engine configuration loaded; no engine has been started.".into()
        });
        self.snapshot = Some(snapshot);
        Ok(())
    }

    /// Saves only on explicit request, committing in-memory changes afterwards.
    pub fn save(&mut self) -> Result<(), String> {
        let result = self.save_draft();
        if let Err(error) = &result {
            self.notice = Some(error.clone());
        }
        result
    }

    fn save_draft(&mut self) -> Result<(), String> {
        if let Some(error) = &self.load_error {
            return Err(format!(
                "configuration was not loaded safely; fix it and reload before saving: {error}"
            ));
        }
        let path = self.path.as_ref().ok_or_else(|| {
            "no user configuration directory is available; use --config <path>".to_owned()
        })?;
        let config = self.connection_config()?;
        let mut catalog = self.catalog.clone();
        if let Some(existing) = catalog
            .engines
            .iter_mut()
            .find(|engine| engine.id == config.id)
        {
            *existing = config.clone();
        } else {
            catalog.engines.push(config.clone());
        }
        catalog.validate().map_err(|error| error.to_string())?;
        let snapshot = self.snapshot.as_mut().ok_or_else(|| {
            "configuration has no loaded snapshot; reload before saving".to_owned()
        })?;
        let parent = path.parent().ok_or_else(|| {
            format!(
                "configuration path has no parent directory: {}",
                path.display()
            )
        })?;
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "cannot create configuration directory {}: {error}",
                parent.display()
            )
        })?;
        if let Err(error) = catalog.save_if_unchanged(path, snapshot) {
            let message = error.to_string();
            if matches!(error, ConfigError::Conflict { .. }) {
                // Keep the conflict latched until a successful reload. A failed
                // reload must not let an old catalog overwrite external edits.
                self.load_error = Some(message.clone());
            }
            return Err(message);
        }
        self.notice = Some(format!("Saved engine configuration to {}", path.display()));
        self.selected = Some(config.id.clone());
        self.draft = EngineDraft::from_config(config);
        self.catalog = catalog;
        Ok(())
    }

    /// Builds the same complete definition used by Save, without path existence
    /// checks, writes, or process creation. GUI-relative executables use the
    /// startup directory; GUI-relative NNUE files use the engine's working dir.
    pub fn connection_config(&self) -> Result<EngineConfig, String> {
        let draft = &self.draft;
        let mut config = draft.base.clone();
        config.id = self.selected.clone().unwrap_or_else(|| self.available_id());
        if draft.name != config.name {
            config.name = draft.name.trim().to_owned();
        }
        config.protocol = draft.protocol;
        config.executable = draft.executable_path().to_path_buf();
        if config.executable.as_os_str().is_empty() {
            return Err("enter an engine executable path".into());
        }
        if !config.executable.is_absolute() {
            let directory = self.input_directory.as_ref().map_err(Clone::clone)?;
            config.executable = absolute_path(&directory.join(&config.executable))?;
        }
        let original_nnue = option_value(&draft.base.options, "EvalFile");
        if draft.nnue != original_nnue {
            let value = if draft.nnue.is_empty() {
                None
            } else {
                let requested = PathBuf::from(&draft.nnue);
                let path = if requested.is_absolute() {
                    requested
                } else {
                    let executable_directory = config
                        .executable
                        .parent()
                        .ok_or_else(|| "engine executable has no parent directory".to_owned())?;
                    let working_directory = config
                        .working_dir
                        .as_ref()
                        .map(|directory| executable_directory.join(directory))
                        .unwrap_or_else(|| executable_directory.to_path_buf());
                    absolute_path(&working_directory.join(requested))?
                };
                Some(
                    path.into_os_string()
                        .into_string()
                        .map_err(|_| "NNUE path cannot be represented as UTF-8".to_owned())?,
                )
            };
            replace_option(&mut config.options, "EvalFile", value);
        }
        for (name, value) in [
            ("Threads", &draft.threads),
            ("Hash", &draft.hash),
            ("MultiPV", &draft.multipv),
        ] {
            if value == option_value(&draft.base.options, name) {
                continue;
            }
            let value = value.trim();
            let value = if value.is_empty() {
                None
            } else {
                if !value.bytes().all(|byte| byte.is_ascii_digit())
                    || value.parse::<u32>().map_or(true, |number| number == 0)
                {
                    return Err(format!("{name} must be a positive whole number or empty"));
                }
                Some(value.to_owned())
            };
            replace_option(&mut config.options, name, value);
        }
        validate_config(&config)?;
        Ok(config)
    }

    fn available_id(&self) -> String {
        let mut index = 1_u64;
        loop {
            let id = if index == 1 {
                "gui-engine".to_owned()
            } else {
                format!("gui-engine-{index}")
            };
            if !self.catalog.engines.iter().any(|engine| engine.id == id) {
                return id;
            }
            index += 1;
        }
    }
}

fn validate_config(config: &EngineConfig) -> Result<(), String> {
    // A hand-written catalog may contain ambiguous aliases. Editing that field
    // repairs them; do not silently choose one for an unchanged saved entry.
    for name in ["EvalFile", "Threads", "Hash", "MultiPV"] {
        if config
            .options
            .keys()
            .filter(|key| option_matches(key, name))
            .count()
            > 1
        {
            return Err(format!(
                "duplicate {name} option aliases; edit that field to choose one value"
            ));
        }
    }
    config.validate().map_err(|error| error.to_string())
}

fn option_matches(key: &str, name: &str) -> bool {
    key.trim().eq_ignore_ascii_case(name)
}

fn option_value<'a>(options: &'a BTreeMap<String, String>, name: &str) -> &'a str {
    options
        .iter()
        .find(|(key, _)| option_matches(key, name))
        .map(|(_, value)| value.as_str())
        .unwrap_or("")
}

fn replace_option(options: &mut BTreeMap<String, String>, name: &str, value: Option<String>) {
    let key = options
        .keys()
        .find(|key| option_matches(key, name))
        .cloned();
    options.retain(|key, _| !option_matches(key, name));
    if let Some(value) = value {
        options.insert(key.unwrap_or_else(|| name.to_owned()), value);
    }
}

fn load_or_new(path: &Path) -> Result<(EngineCatalog, EngineCatalogSnapshot), String> {
    EngineCatalog::load_with_snapshot(path)
        .map_err(|error| format!("cannot load configuration {}: {error}", path.display()))
}

fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("configuration or engine path must not be empty".into());
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let directory = std::env::current_dir()
            .map_err(|error| format!("cannot make path {} absolute: {error}", path.display()))?;
        let joined = directory.join(path);
        if joined.is_absolute() {
            joined
        } else {
            // Windows drive-relative paths such as C:engine need the OS's
            // per-drive directory. Ordinary paths avoid Win32 whitespace edits.
            std::path::absolute(path)
                .map_err(|error| format!("cannot make path {} absolute: {error}", path.display()))?
        }
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    Ok(normalized)
}

// Environment lookup is injected so tests cover every platform without changing
// process-global variables while other tests are running.
fn default_config_path(
    platform: &str,
    mut environment: impl FnMut(&str) -> Option<OsString>,
) -> Result<PathBuf, String> {
    let mut directory = |name: &str| {
        environment(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let root = match platform {
        "windows" => directory("LOCALAPPDATA"),
        "macos" => directory("HOME").map(|home| home.join("Library/Application Support")),
        _ => directory("XDG_CONFIG_HOME")
            .filter(|path| path.is_absolute())
            .or_else(|| directory("HOME").map(|home| home.join(".config"))),
    }
    .filter(|path| path.is_absolute())
    .ok_or_else(|| {
        "no absolute user configuration directory is available; use --config <path>".to_owned()
    })?;
    absolute_path(&root.join("XiangqiForge/engines.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    struct TempDirectory(PathBuf);

    impl TempDirectory {
        fn new() -> Self {
            loop {
                let counter = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "xiangqi-forge-settings-{}-{counter}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create test directory: {error}"),
                }
            }
        }

        fn path(&self) -> PathBuf {
            self.0.join("配置 with spaces/engines.toml")
        }

        fn populated(&self) -> (PathBuf, EngineCatalog) {
            let mut first =
                EngineConfig::new("saved engine 中文", self.0.join("引擎 with spaces/missing"));
            first.name = "  自定义引擎  ".into();
            first.protocol = ProtocolKind::Ucci;
            first.working_dir = Some(self.0.join("工作目录 with spaces"));
            first.args = vec!["--label".into(), "值 with spaces".into(), String::new()];
            first.options = BTreeMap::from([
                (
                    " \teVaLfIlE \t".into(),
                    self.0.join("网络 权重.nnue").to_str().unwrap().into(),
                ),
                (" threads ".into(), " 004 ".into()),
                ("HASH".into(), " 128 ".into()),
                ("multiPV".into(), "03".into()),
                ("Unknown Book".into(), "  相对 书库.bin  ".into()),
                ("Unknown Empty".into(), String::new()),
            ]);
            let mut second = EngineConfig::new("gui-engine", self.0.join("另一个 missing engine"));
            second.name = "Second engine".into();
            second.protocol = ProtocolKind::Uci;
            second.args = vec!["--second".into()];
            second.options.insert("Custom Option".into(), "yes".into());
            let catalog = EngineCatalog {
                engines: vec![first, second],
            };
            let path = self.path();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            catalog.save(&path).unwrap();
            (path, catalog)
        }
    }

    impl Drop for TempDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn assert_config_eq(actual: &EngineConfig, expected: &EngineConfig) {
        assert_eq!(actual.id, expected.id);
        assert_eq!(actual.name, expected.name);
        assert_eq!(actual.executable, expected.executable);
        assert_eq!(actual.protocol, expected.protocol);
        assert_eq!(actual.working_dir, expected.working_dir);
        assert_eq!(actual.args, expected.args);
        assert_eq!(actual.options, expected.options);
    }

    fn parse(args: &[&str]) -> Result<Option<StartupOptions>, String> {
        StartupOptions::parse_from(args.iter().map(OsString::from))
    }

    #[test]
    fn startup_loads_complete_configuration_without_resolving_or_writing() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let original_bytes = fs::read(&path).unwrap();
        let settings = EngineSettings::new(Some(path.clone()), None);
        assert_eq!(settings.selected_id(), Some(catalog.engines[0].id.as_str()));
        assert_eq!(settings.draft.name, "  自定义引擎  ");
        assert_eq!(settings.draft.threads, " 004 ");
        assert_eq!(settings.draft.hash, " 128 ");
        assert_eq!(settings.draft.multipv, "03");
        assert_eq!(settings.draft.protocol, ProtocolKind::Ucci);
        assert_config_eq(&settings.connection_config().unwrap(), &catalog.engines[0]);
        assert!(!catalog.engines[0].executable.exists());
        assert_eq!(fs::read(&path).unwrap(), original_bytes);
    }

    #[test]
    fn participant_config_clones_complete_catalog_data_without_resolving_paths() {
        let mut engine = EngineConfig::new("saved engine 中文", "missing/../ 引擎 with spaces ");
        engine.name = "  自定义引擎  ".into();
        engine.protocol = ProtocolKind::Ucci;
        engine.working_dir = Some("missing/../ 工作目录 with spaces ".into());
        engine.args = vec!["--label".into(), "值 with spaces".into(), String::new()];
        engine.options = BTreeMap::from([
            (" \teVaLfIlE \t".into(), "  相对 网络 weights.nnue  ".into()),
            (" threads ".into(), " 004 ".into()),
            ("HASH".into(), " 128 ".into()),
            ("multiPV".into(), "03".into()),
            ("Unknown Book".into(), "  相对 书库.bin  ".into()),
            ("Unknown Empty".into(), String::new()),
        ]);
        let settings = EngineSettings {
            path: None,
            catalog: EngineCatalog {
                engines: vec![engine.clone()],
            },
            draft: EngineDraft::empty(),
            notice: None,
            selected: None,
            input_directory: Err("no input directory is available".into()),
            load_error: None,
            snapshot: None,
        };
        assert_config_eq(&settings.participant_config(&engine.id).unwrap(), &engine);
        assert_config_eq(&settings.catalog.engines[0], &engine);
        assert!(settings.selected_id().is_none());
        assert!(settings.draft.executable.is_empty());
    }

    #[test]
    fn participant_configs_for_the_same_id_are_independent_snapshots() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let mut settings = EngineSettings::new(Some(path), None);
        let saved = &catalog.engines[0];
        let mut red = settings.participant_config(&saved.id).unwrap();
        let black = settings.participant_config(&saved.id).unwrap();
        assert_config_eq(&red, saved);
        assert_config_eq(&black, saved);

        red.id.push_str(" red");
        red.name.push_str(" red");
        red.executable.push("red");
        red.protocol = ProtocolKind::Uci;
        red.working_dir.as_mut().unwrap().push("red");
        red.args[0].push_str(" red");
        red.options.get_mut(" threads ").unwrap().push_str(" red");
        assert_config_eq(&black, saved);
        assert_config_eq(&settings.catalog.engines[0], saved);
        assert_config_eq(&settings.participant_config(&saved.id).unwrap(), saved);

        settings.draft.threads = "8".into();
        settings.save().unwrap();
        assert_eq!(
            settings.participant_config(&saved.id).unwrap().options[" threads "],
            "8"
        );
        assert_config_eq(&black, saved);
        assert_eq!(red.options[" threads "], " 004  red");
    }

    #[test]
    fn participant_config_ignores_pending_edits_and_current_selection() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let original_bytes = fs::read(&path).unwrap();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        for selected in [
            Some(catalog.engines[0].id.as_str()),
            Some(catalog.engines[1].id.as_str()),
            None,
        ] {
            if let Some(id) = selected {
                settings.select(id).unwrap();
            } else {
                settings.new_draft();
            }
            settings.draft.name = "Unsaved edit".into();
            settings.draft.executable.clear();
            settings.draft.nnue = "unsaved.nnue".into();
            settings.draft.threads = "invalid".into();
            settings.draft.hash = "0".into();
            settings.draft.multipv = "-1".into();
            settings.draft.protocol = ProtocolKind::AutoDetect;
            for saved in &catalog.engines {
                assert_config_eq(&settings.participant_config(&saved.id).unwrap(), saved);
            }
            assert_eq!(settings.selected_id(), selected);
            assert_eq!(settings.draft.name, "Unsaved edit");
            assert!(settings.draft.executable.is_empty());
            assert_eq!(settings.draft.nnue, "unsaved.nnue");
            assert_eq!(settings.draft.threads, "invalid");
        }
        assert_eq!(fs::read(path).unwrap(), original_bytes);
    }

    #[test]
    fn participant_config_rejects_normalized_duplicate_aliases() {
        let temp = TempDirectory::new();
        let mut settings = EngineSettings::new(Some(temp.path()), None);
        for name in ["Threads", "Hash", "MultiPV", "EvalFile"] {
            let mut engine = EngineConfig::new("aliases", temp.0.join("missing engine"));
            engine.options.insert(name.into(), "same value".into());
            engine.options.insert(
                format!(" \t{}\u{3000}", name.to_ascii_lowercase()),
                "same value".into(),
            );
            settings.catalog.engines = vec![engine];
            settings.select("aliases").unwrap();
            let error = settings.participant_config("aliases").unwrap_err();
            assert!(error.contains(&format!("duplicate {name} option aliases")));
            assert_eq!(error, settings.connection_config().unwrap_err());
        }
    }

    #[test]
    fn participant_config_applies_existing_engine_config_validation() {
        let temp = TempDirectory::new();
        let mut settings = EngineSettings::new(Some(temp.path()), None);
        let mut invalid = vec![
            EngineConfig::new("empty executable", PathBuf::new()),
            EngineConfig::new(" ", "missing engine"),
        ];
        for (name, value) in [
            (" \t ", "value"),
            ("EvalFile", "weights.nnue\nquit"),
            ("Unknown\0Name", "value"),
            ("Unknown", "value\rquit"),
        ] {
            let mut engine = EngineConfig::new("invalid option", "missing engine");
            engine.options.insert(name.into(), value.into());
            invalid.push(engine);
        }
        let mut engine = EngineConfig::new("invalid argument", "missing engine");
        engine.args.push("--label=value\nquit".into());
        invalid.push(engine);
        for engine in invalid {
            let expected = engine.validate().unwrap_err().to_string();
            let id = engine.id.clone();
            settings.catalog.engines = vec![engine];
            assert_eq!(settings.participant_config(&id).unwrap_err(), expected);
        }
    }

    #[test]
    fn participant_config_rejects_missing_ids_including_an_unsaved_draft() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let mut settings = EngineSettings::new(Some(path), None);
        settings.new_draft();
        settings.draft.executable = "unsaved engine".into();
        let unsaved_id = settings.connection_config().unwrap().id;
        for id in [
            "",
            "does not exist",
            "SAVED ENGINE 中文",
            unsaved_id.as_str(),
        ] {
            assert_eq!(
                settings.participant_config(id).unwrap_err(),
                format!("engine {id:?} is not in the catalog")
            );
        }
        assert!(settings.selected_id().is_none());
        assert_eq!(settings.draft.executable, "unsaved engine");
        for (actual, expected) in settings.catalog.engines.iter().zip(&catalog.engines) {
            assert_config_eq(actual, expected);
        }
    }

    #[test]
    fn save_changes_only_selected_id_and_preserves_unknown_data_and_aliases() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        settings.draft.name = "  更新名称  ".into();
        settings.draft.threads = " 8 ".into();
        settings.draft.multipv = "5".into();
        settings.draft.nnue = "新网络 with spaces.nnue".into();
        let before_save = settings.connection_config().unwrap();
        settings.save().unwrap();
        assert_eq!(settings.selected_id(), Some(catalog.engines[0].id.as_str()));
        assert_config_eq(&settings.connection_config().unwrap(), &before_save);
        let loaded = EngineCatalog::load(&path).unwrap();
        assert_eq!(loaded.engines.len(), 2);
        assert_config_eq(&loaded.engines[1], &catalog.engines[1]);
        let edited = &loaded.engines[0];
        assert_eq!(edited.id, catalog.engines[0].id);
        assert_eq!(edited.name, "更新名称");
        assert_eq!(edited.args, catalog.engines[0].args);
        assert_eq!(edited.working_dir, catalog.engines[0].working_dir);
        assert_eq!(edited.protocol, ProtocolKind::Ucci);
        assert_eq!(edited.options.len(), catalog.engines[0].options.len());
        assert_eq!(edited.options[" threads "], "8");
        assert_eq!(edited.options["HASH"], " 128 ");
        assert_eq!(edited.options["multiPV"], "5");
        assert_eq!(edited.options["Unknown Book"], "  相对 书库.bin  ");
        assert_eq!(edited.options["Unknown Empty"], "");
        assert_eq!(
            Path::new(&edited.options[" \teVaLfIlE \t"]),
            catalog.engines[0]
                .working_dir
                .as_ref()
                .unwrap()
                .join("新网络 with spaces.nnue")
        );
        assert!(!edited.options.contains_key("EvalFile"));
        assert!(!edited.options.contains_key("MultiPV"));
    }

    #[test]
    fn explicit_clears_remove_only_the_corresponding_aliases() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let mut settings = EngineSettings::new(Some(path), None);
        settings.draft.nnue.clear();
        settings.draft.threads.clear();
        settings.draft.hash = "  ".into();
        settings.draft.multipv.clear();
        settings.save().unwrap();
        let config = settings.connection_config().unwrap();
        assert_eq!(config.options.len(), 2);
        assert_eq!(
            config.options["Unknown Book"],
            catalog.engines[0].options["Unknown Book"]
        );
        assert_eq!(config.options["Unknown Empty"], "");
    }

    #[test]
    fn blank_absent_controls_do_not_add_options_or_defaults() {
        let temp = TempDirectory::new();
        let mut settings = EngineSettings::new(Some(temp.path()), None);
        settings.draft.executable = temp.0.join("missing engine").to_str().unwrap().into();
        assert!(settings.connection_config().unwrap().options.is_empty());
        settings.save().unwrap();
        assert!(EngineCatalog::load(temp.path()).unwrap().engines[0]
            .options
            .is_empty());
        assert!(settings.draft.threads.is_empty());
        assert!(settings.draft.hash.is_empty());
        assert!(settings.draft.multipv.is_empty());
    }

    #[test]
    fn imported_empty_and_unusual_numeric_values_are_retained_until_edited() {
        let temp = TempDirectory::new();
        let mut engine = EngineConfig::new("imported", temp.0.join("missing"));
        engine.options.insert("threads".into(), String::new());
        engine
            .options
            .insert("HASH".into(), "engine-specific".into());
        engine.options.insert("MULTIPV".into(), "0".into());
        let catalog = EngineCatalog {
            engines: vec![engine.clone()],
        };
        let path = temp.0.join("engines.toml");
        catalog.save(&path).unwrap();
        let mut settings = EngineSettings::new(Some(path), None);
        assert_config_eq(&settings.connection_config().unwrap(), &engine);
        assert_config_eq(&settings.participant_config("imported").unwrap(), &engine);
        settings.save().unwrap();
        assert_config_eq(&settings.connection_config().unwrap(), &engine);
        settings.draft.threads = " ".into();
        settings.draft.hash = "16".into();
        settings.draft.multipv = "2".into();
        let edited = settings.connection_config().unwrap();
        assert!(!edited.options.contains_key("threads"));
        assert_eq!(edited.options["HASH"], "16");
        assert_eq!(edited.options["MULTIPV"], "2");
    }

    #[test]
    fn picked_executable_preserves_other_edits_and_saved_configuration() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let bytes = fs::read(&path).unwrap();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        settings.draft.name = "编辑中的名称".into();
        settings.draft.threads = "8".into();
        let mut expected = settings.connection_config().unwrap();
        let picked = temp.0.join("象棋 引擎").join("皮卡鱼.exe");
        expected.executable = picked.clone();
        settings.draft.set_executable(picked.clone());
        assert_eq!(settings.draft.executable_path(), picked);
        assert_config_eq(&settings.connection_config().unwrap(), &expected);
        assert_config_eq(&settings.catalog.engines[0], &catalog.engines[0]);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let typed = temp.0.join("手动修改.exe");
        settings.draft.executable = typed.to_str().unwrap().into();
        expected.executable = typed;
        assert_config_eq(&settings.connection_config().unwrap(), &expected);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn picked_native_path_is_not_lossily_rewritten() {
        #[cfg(windows)]
        let native_name = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[b'e' as u16, 0xd800])
        };
        #[cfg(unix)]
        let native_name = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![b'e', 0xff])
        };
        let temp = TempDirectory::new();
        let mut settings = EngineSettings::new(Some(temp.path()), None);
        let path = temp.0.join(native_name);
        settings.draft.set_executable(path.clone());
        assert_eq!(settings.draft.executable_path(), path);
        assert_eq!(settings.connection_config().unwrap().executable, path);
        assert!(!temp.path().exists());
    }

    #[test]
    fn gui_relative_paths_keep_the_same_meaning_before_save_and_after_reload() {
        let temp = TempDirectory::new();
        let mut settings = EngineSettings::new(Some(temp.path()), None);
        settings.draft.executable = "unused directory/../引擎 with spaces/engine".into();
        settings.draft.nnue = "unused weights/../网络 权重.nnue".into();
        let expected_directory = std::env::current_dir().unwrap().join("引擎 with spaces");
        let before = settings.connection_config().unwrap();
        assert_eq!(before.executable, expected_directory.join("engine"));
        assert_eq!(
            Path::new(&before.options["EvalFile"]),
            expected_directory.join("网络 权重.nnue")
        );
        settings.save().unwrap();
        assert_config_eq(&settings.connection_config().unwrap(), &before);
        settings.reload().unwrap();
        assert_config_eq(&settings.connection_config().unwrap(), &before);
        assert_eq!(
            settings.draft.executable,
            before.executable.to_str().unwrap()
        );
        assert_config_eq(
            &EngineCatalog::load(temp.path()).unwrap().engines[0],
            &before,
        );
    }

    #[test]
    fn path_whitespace_is_significant_and_is_never_trimmed() {
        let temp = TempDirectory::new();
        let mut settings = EngineSettings::new(Some(temp.path()), None);
        settings.draft.executable = temp.0.join(" engine with spaces ").to_str().unwrap().into();
        settings.draft.nnue = " weights with spaces.nnue ".into();
        let config = settings.connection_config().unwrap();
        assert_eq!(config.executable, temp.0.join(" engine with spaces "));
        assert_eq!(
            Path::new(&config.options["EvalFile"]),
            temp.0.join(" weights with spaces.nnue ")
        );
        settings.save().unwrap();
        assert_config_eq(
            &EngineCatalog::load(temp.path()).unwrap().engines[0],
            &config,
        );
    }

    #[test]
    fn new_draft_uses_a_free_id_and_selects_the_saved_record() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        settings.new_draft();
        assert!(settings.selected_id().is_none());
        assert!(settings.draft.executable.is_empty());
        assert_eq!(settings.draft.protocol, ProtocolKind::AutoDetect);
        settings.draft.name = "Third engine".into();
        settings.draft.executable = temp
            .0
            .join("new unavailable engine")
            .to_str()
            .unwrap()
            .into();
        assert_eq!(settings.connection_config().unwrap().id, "gui-engine-2");
        settings.save().unwrap();
        assert_eq!(settings.selected_id(), Some("gui-engine-2"));
        let loaded = EngineCatalog::load(path).unwrap();
        assert_eq!(loaded.engines.len(), 3);
        for (actual, expected) in loaded.engines.iter().zip(&catalog.engines) {
            assert_config_eq(actual, expected);
        }
        settings.draft.name = "Renamed third engine".into();
        settings.save().unwrap();
        assert_eq!(settings.catalog.engines.len(), 3);
    }

    #[test]
    fn cli_engine_creates_an_unsaved_draft_without_inheriting_selected_options() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let original = fs::read(&path).unwrap();
        let executable = temp.0.join("CLI 引擎 with spaces");
        let settings = EngineSettings::new(Some(path.clone()), Some(executable.clone()));
        assert!(settings.selected_id().is_none());
        assert_eq!(settings.catalog.engines.len(), catalog.engines.len());
        let config = settings.connection_config().unwrap();
        assert_eq!(config.executable, executable);
        assert!(config.args.is_empty());
        assert!(config.options.is_empty());
        assert!(config.working_dir.is_none());
        assert_eq!(config.protocol, ProtocolKind::AutoDetect);
        assert_eq!(fs::read(path).unwrap(), original);
    }

    #[test]
    fn selection_and_reload_preserve_the_selected_id_and_replace_only_on_success() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        settings.select(&catalog.engines[1].id).unwrap();
        settings.draft.name = "Unsaved edit".into();
        assert!(settings.select("does not exist").is_err());
        assert_eq!(settings.selected_id(), Some(catalog.engines[1].id.as_str()));
        assert_eq!(settings.draft.name, "Unsaved edit");
        fs::write(&path, "[[engines\ncorrupt").unwrap();
        assert!(settings.reload().is_err());
        assert_eq!(settings.draft.name, "Unsaved edit");
        assert_config_eq(&settings.catalog.engines[1], &catalog.engines[1]);
        assert!(settings.save().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "[[engines\ncorrupt");
        catalog.save(&path).unwrap();
        settings.reload().unwrap();
        assert_eq!(settings.selected_id(), Some(catalog.engines[1].id.as_str()));
        assert_config_eq(&settings.connection_config().unwrap(), &catalog.engines[1]);
        settings.save().unwrap();
    }

    #[test]
    fn missing_explicit_and_default_files_are_new_catalogs_without_side_effects() {
        let temp = TempDirectory::new();
        let default = default_config_path("linux", |name| {
            (name == "HOME").then(|| temp.0.clone().into_os_string())
        })
        .unwrap();
        for path in [temp.path(), default] {
            let (catalog, snapshot) = load_or_new(&path).unwrap();
            assert!(snapshot.is_missing());
            assert!(catalog.engines.is_empty());
            let settings = EngineSettings::new(Some(path.clone()), None);
            assert!(settings.load_error.is_none());
            assert!(settings.catalog.engines.is_empty());
            assert!(settings.selected_id().is_none());
            assert!(!path.parent().unwrap().exists());
        }
    }

    #[test]
    fn corrupt_or_invalid_files_are_reported_and_never_overwritten() {
        let temp = TempDirectory::new();
        let path = temp.0.join("engines.toml");
        for contents in [
            "[[engines\ncorrupt",
            "[[engines]]\nid = 'bad'\nname = 'Bad'\nexecutable = ''",
            "[[engines]]\nid = 'bad'\nname = 'Bad'\nexecutable = 'engine'\nprotocol = 'invalid'",
        ] {
            fs::write(&path, contents).unwrap();
            let mut settings = EngineSettings::new(Some(path.clone()), None);
            assert!(settings.notice.as_ref().unwrap().contains("cannot load"));
            settings.draft.executable = "user entered engine".into();
            assert!(settings
                .save()
                .unwrap_err()
                .contains("reload before saving"));
            assert_eq!(settings.draft.executable, "user entered engine");
            assert!(settings.catalog.engines.is_empty());
            assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        }
    }

    #[test]
    fn stale_window_cannot_remove_another_windows_new_engine_and_can_reload_retry() {
        let temp = TempDirectory::new();
        let (path, mut catalog) = temp.populated();
        catalog.engines.truncate(1);
        catalog.save(&path).unwrap();
        let mut first = EngineSettings::new(Some(path.clone()), None);
        let mut second = EngineSettings::new(Some(path.clone()), None);
        first.draft.name = "  Unsaved rename  ".into();
        first.draft.threads = " 8 ".into();
        let draft = first.connection_config().unwrap();
        let snapshot = first.snapshot.clone();
        second.new_draft();
        second.draft.executable = "second missing engine".into();
        second.save().unwrap();
        let added = second.connection_config().unwrap();
        let disk = fs::read(&path).unwrap();
        assert_eq!(EngineCatalog::load(&path).unwrap().engines.len(), 2);

        let error = first.save().unwrap_err();
        assert!(error.contains("reload before saving"));
        assert_eq!(first.notice.as_deref(), Some(error.as_str()));
        assert_eq!(first.snapshot, snapshot);
        assert_eq!(first.draft.name, "  Unsaved rename  ");
        assert_eq!(first.draft.threads, " 8 ");
        assert_config_eq(&first.connection_config().unwrap(), &draft);
        assert_eq!(first.selected_id(), Some(catalog.engines[0].id.as_str()));
        assert_eq!(first.catalog.engines.len(), 1);
        assert_config_eq(&first.catalog.engines[0], &catalog.engines[0]);
        assert_eq!(fs::read(&path).unwrap(), disk);
        assert!(first.save().is_err());

        first.reload().unwrap();
        assert!(first.load_error.is_none());
        assert_eq!(first.catalog.engines.len(), 2);
        first.draft.name = draft.name.clone();
        first.draft.threads = "8".into();
        first.save().unwrap();
        let saved = EngineCatalog::load(&path).unwrap();
        assert_eq!(saved.engines.len(), 2);
        assert_config_eq(&saved.engines[0], &draft);
        assert_config_eq(&saved.engines[1], &added);
    }

    #[test]
    fn corruption_after_startup_keeps_draft_and_snapshot_until_successful_reload() {
        let temp = TempDirectory::new();
        for contents in [
            b"[[engines\ncorrupt".as_slice(),
            b"\xff\xfe".as_slice(),
            b"[[engines]]\nid = 'bad'\nname = 'Bad'\nexecutable = ''".as_slice(),
        ] {
            let (path, catalog) = temp.populated();
            let original = fs::read(&path).unwrap();
            let mut settings = EngineSettings::new(Some(path.clone()), None);
            let snapshot = settings.snapshot.clone();
            settings.draft.name = "Unsaved rename".into();
            settings.draft.hash = " 256 ".into();
            let draft = settings.connection_config().unwrap();
            fs::write(&path, contents).unwrap();
            assert!(settings
                .save()
                .unwrap_err()
                .contains("reload before saving"));
            assert_eq!(fs::read(&path).unwrap(), contents);
            assert!(settings.reload().is_err());
            assert!(settings.save().is_err());
            assert_eq!(settings.snapshot, snapshot);
            assert_eq!(settings.draft.name, "Unsaved rename");
            assert_eq!(settings.draft.hash, " 256 ");
            assert_config_eq(&settings.connection_config().unwrap(), &draft);
            assert_eq!(settings.catalog.engines.len(), catalog.engines.len());
            for (actual, expected) in settings.catalog.engines.iter().zip(&catalog.engines) {
                assert_config_eq(actual, expected);
            }
            assert_eq!(fs::read(&path).unwrap(), contents);
            fs::write(&path, &original).unwrap();
            // A restored file alone does not clear a latched reload error.
            assert!(settings.save().is_err());
            settings.reload().unwrap();
            settings.draft.name = "Retried rename".into();
            settings.save().unwrap();
            assert_eq!(
                EngineCatalog::load(&path).unwrap().engines[0].name,
                "Retried rename"
            );
        }
    }

    #[test]
    fn deletion_after_startup_is_not_silently_recreated_and_reload_accepts_missing() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        let snapshot = settings.snapshot.clone();
        settings.draft.name = "Unsaved rename".into();
        fs::remove_file(&path).unwrap();
        assert!(settings
            .save()
            .unwrap_err()
            .contains("reload before saving"));
        assert!(!path.exists());
        assert_eq!(settings.draft.name, "Unsaved rename");
        assert_eq!(settings.snapshot, snapshot);
        assert_eq!(settings.catalog.engines.len(), catalog.engines.len());
        assert_eq!(settings.selected_id(), Some(catalog.engines[0].id.as_str()));
        settings.reload().unwrap();
        assert!(settings.load_error.is_none());
        assert!(settings.snapshot.as_ref().unwrap().is_missing());
        assert!(settings.catalog.engines.is_empty());
        assert!(settings.selected_id().is_none());
        settings.draft.executable = "new missing engine".into();
        settings.save().unwrap();
        assert_eq!(EngineCatalog::load(&path).unwrap().engines.len(), 1);
    }

    #[test]
    fn missing_file_created_externally_blocks_save_even_if_empty_or_corrupt() {
        for contents in ["", "engines = []\n", "[[engines\ncorrupt"] {
            let temp = TempDirectory::new();
            let path = temp.path();
            let mut settings = EngineSettings::new(Some(path.clone()), None);
            settings.draft.executable = "unsaved engine".into();
            settings.draft.name = "Unsaved new entry".into();
            let snapshot = settings.snapshot.clone();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            assert!(settings
                .save()
                .unwrap_err()
                .contains("reload before saving"));
            assert_eq!(fs::read_to_string(&path).unwrap(), contents);
            assert_eq!(settings.snapshot, snapshot);
            assert!(settings.catalog.engines.is_empty());
            assert!(settings.selected_id().is_none());
            assert_eq!(settings.draft.executable, "unsaved engine");
            assert_eq!(settings.draft.name, "Unsaved new entry");
        }
    }

    #[test]
    fn consecutive_saves_refresh_snapshot_without_losing_unknown_options() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        for name in ["First rename", "Second rename", "Second rename"] {
            settings.draft.name = name.into();
            settings.save().unwrap();
            let (_, disk_snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
            assert_eq!(settings.snapshot.as_ref(), Some(&disk_snapshot));
            let loaded = EngineCatalog::load(&path).unwrap();
            assert_eq!(loaded.engines.len(), catalog.engines.len());
            assert_eq!(loaded.engines[0].name, name);
            assert_eq!(loaded.engines[0].options, catalog.engines[0].options);
            assert_config_eq(&loaded.engines[1], &catalog.engines[1]);
        }
        let saved_snapshot = settings.snapshot.clone();
        let mut contents = fs::read(&path).unwrap();
        contents.extend_from_slice(b"\n# edited outside the app\n");
        fs::write(&path, &contents).unwrap();
        settings.draft.name = "Pending third rename".into();
        assert!(settings
            .save()
            .unwrap_err()
            .contains("reload before saving"));
        assert_eq!(settings.snapshot, saved_snapshot);
        assert_eq!(settings.draft.name, "Pending third rename");
        assert_eq!(fs::read(&path).unwrap(), contents);
    }

    #[test]
    fn busy_save_retains_draft_and_retries_after_the_other_window_releases_lock() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        settings.draft.name = "Pending rename".into();
        let snapshot = settings.snapshot.clone();
        let disk = fs::read(&path).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_file_name("engines.toml.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        let error = settings.save().unwrap_err();
        drop(lock);
        assert!(error.contains("another window is saving"));
        assert_eq!(settings.notice.as_deref(), Some(error.as_str()));
        assert_eq!(settings.snapshot, snapshot);
        assert_eq!(settings.draft.name, "Pending rename");
        assert!(settings.load_error.is_none());
        assert_config_eq(&settings.catalog.engines[0], &catalog.engines[0]);
        assert_eq!(fs::read(&path).unwrap(), disk);
        settings.save().unwrap();
        let loaded = EngineCatalog::load(&path).unwrap();
        assert_eq!(loaded.engines[0].name, "Pending rename");
        assert_config_eq(&loaded.engines[1], &catalog.engines[1]);
    }

    #[test]
    fn unreadable_catalog_is_not_treated_as_a_missing_file() {
        let temp = TempDirectory::new();
        let path = temp.0.join("catalog directory");
        fs::create_dir(&path).unwrap();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        assert!(settings.load_error.is_some());
        assert!(settings.notice.is_some());
        settings.draft.executable = "engine".into();
        assert!(settings.save().is_err());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
    }

    #[test]
    fn invalid_save_preserves_draft_and_does_not_create_parent_directories() {
        let temp = TempDirectory::new();
        let path = temp.path();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        settings.draft.executable = "nonexistent engine".into();
        for value in ["0", "-1", "one", "2.5", "1\nquit", "4294967296"] {
            settings.draft.threads = value.into();
            assert!(settings.save().is_err());
            assert_eq!(settings.draft.threads, value);
            assert_eq!(settings.draft.executable, "nonexistent engine");
            assert!(settings.catalog.engines.is_empty());
            assert!(settings.selected_id().is_none());
            assert!(!path.parent().unwrap().exists());
        }
    }

    #[test]
    fn failed_replacement_preserves_draft_catalog_and_destination_contents() {
        let temp = TempDirectory::new();
        let (path, catalog) = temp.populated();
        let original = fs::read(&path).unwrap();
        let mut settings = EngineSettings::new(Some(path.clone()), None);
        let destination = temp.0.join("not a file");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("keep"), "keep this intact").unwrap();
        settings.path = Some(destination.clone());
        settings.draft.name = "Unsaved edit".into();
        settings.draft.threads = "7".into();
        assert!(settings.save().is_err());
        assert_eq!(settings.draft.name, "Unsaved edit");
        assert_eq!(settings.draft.threads, "7");
        assert_eq!(settings.selected_id(), Some(catalog.engines[0].id.as_str()));
        for (actual, expected) in settings.catalog.engines.iter().zip(&catalog.engines) {
            assert_config_eq(actual, expected);
        }
        assert_eq!(fs::read(path).unwrap(), original);
        assert_eq!(
            fs::read_to_string(destination.join("keep")).unwrap(),
            "keep this intact"
        );
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
    }

    #[test]
    fn editing_ambiguous_numeric_aliases_repairs_them_without_creating_duplicates() {
        let temp = TempDirectory::new();
        let path = temp.0.join("engines.toml");
        let mut engine = EngineConfig::new("aliases", temp.0.join("engine"));
        engine.options.insert("MULTIPV".into(), "2".into());
        engine.options.insert(" multiPV ".into(), "3".into());
        EngineCatalog {
            engines: vec![engine],
        }
        .save(&path)
        .unwrap();
        let mut settings = EngineSettings::new(Some(path), None);
        assert!(settings
            .connection_config()
            .unwrap_err()
            .contains("duplicate MultiPV"));
        settings.draft.multipv = "4".into();
        assert!(settings
            .participant_config("aliases")
            .unwrap_err()
            .contains("duplicate MultiPV"));
        settings.save().unwrap();
        let config = settings.connection_config().unwrap();
        assert_eq!(config.options.len(), 1);
        assert_eq!(config.options[" multiPV "], "4");
        assert_config_eq(&settings.participant_config("aliases").unwrap(), &config);
    }

    #[test]
    fn platform_default_paths_use_only_absolute_user_directories() {
        let temp = TempDirectory::new();
        let home = temp.0.join("用户 Home");
        let local = temp.0.join("Local AppData");
        let xdg = temp.0.join("XDG 配置");
        for (platform, expected) in [
            ("windows", local.join("XiangqiForge/engines.toml")),
            (
                "macos",
                home.join("Library/Application Support/XiangqiForge/engines.toml"),
            ),
            ("linux", xdg.join("XiangqiForge/engines.toml")),
        ] {
            let actual = default_config_path(platform, |name| match name {
                "HOME" => Some(home.clone().into_os_string()),
                "LOCALAPPDATA" => Some(local.clone().into_os_string()),
                "XDG_CONFIG_HOME" => Some(xdg.clone().into_os_string()),
                _ => None,
            })
            .unwrap();
            assert_eq!(actual, expected);
        }
        let expected = home.join(".config/XiangqiForge/engines.toml");
        for xdg_value in [
            None,
            Some(OsString::new()),
            Some(OsString::from("relative xdg")),
        ] {
            let actual = default_config_path("linux", |name| match name {
                "HOME" => Some(home.clone().into_os_string()),
                "XDG_CONFIG_HOME" => xdg_value.clone(),
                _ => None,
            })
            .unwrap();
            assert_eq!(actual, expected);
        }
        for platform in ["windows", "macos", "linux"] {
            assert!(default_config_path(platform, |_| None).is_err());
            assert!(default_config_path(platform, |_| Some(OsString::new())).is_err());
            assert!(default_config_path(platform, |_| Some("relative directory".into())).is_err());
        }
        assert!(default_config_path("windows", |name| {
            (name == "HOME").then(|| home.clone().into_os_string())
        })
        .is_err());
    }

    #[test]
    fn cli_parses_both_flags_in_either_order_and_preserves_unicode_and_spaces() {
        assert_eq!(parse(&[]).unwrap(), Some(StartupOptions::default()));
        let expected = StartupOptions {
            engine: Some("引擎 with spaces/engine".into()),
            config: Some(
                std::env::current_dir()
                    .unwrap()
                    .join("配置 with spaces.toml"),
            ),
        };
        for args in [
            [
                "--engine",
                "引擎 with spaces/engine",
                "--config",
                "unused/../配置 with spaces.toml",
            ],
            [
                "--config",
                "unused/../配置 with spaces.toml",
                "--engine",
                "引擎 with spaces/engine",
            ],
        ] {
            assert_eq!(parse(&args).unwrap(), Some(expected.clone()));
        }
        assert!(parse(&["--help"]).unwrap().is_none());
        assert!(parse(&["-h"]).unwrap().is_none());
        assert!(parse(&["--engine", "engine", "--help"]).unwrap().is_none());
    }

    #[test]
    fn cli_rejects_unknown_duplicate_empty_and_missing_arguments() {
        for args in [
            vec!["--engine"],
            vec!["--config"],
            vec!["--engine", "--config", "catalog.toml"],
            vec!["--config", "--help"],
            vec!["--engine", ""],
            vec!["--config", ""],
            vec!["--engine", "one", "--engine", "two"],
            vec!["--config", "one", "--config", "two"],
            vec!["--help", "-h"],
            vec!["--unknown"],
            vec!["--help", "--unknown"],
            vec!["engine"],
            vec!["--engine", "engine", "extra"],
        ] {
            assert!(parse(&args).is_err(), "accepted {args:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn native_non_utf8_cli_paths_are_not_lossily_rewritten() {
        use std::os::unix::ffi::OsStringExt;

        let temp = TempDirectory::new();
        let engine = temp.0.join(OsString::from_vec(vec![b'e', 0xff]));
        let config = temp.0.join(OsString::from_vec(vec![b'c', 0xfe]));
        let options = StartupOptions::parse_from([
            OsString::from("--engine"),
            engine.clone().into_os_string(),
            OsString::from("--config"),
            config.clone().into_os_string(),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(options.engine.as_ref(), Some(&engine));
        assert_eq!(options.config.as_ref(), Some(&config));
        let settings = EngineSettings::new(options.config, options.engine);
        assert_eq!(settings.connection_config().unwrap().executable, engine);
        assert!(!config.exists());
    }
}
