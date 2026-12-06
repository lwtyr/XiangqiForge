//! Engine catalog persistence and launch-time path/NNUE resolution.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::protocol::ProtocolKind;

/// A persisted engine definition. Loading it does not access the engine itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineConfig {
    pub id: String,
    pub name: String,
    pub executable: PathBuf,
    #[serde(default = "default_protocol")]
    pub protocol: ProtocolKind,
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    #[serde(default)]
    pub args: Vec<String>,
}

/// Paths and options checked immediately before starting an engine.
#[derive(Debug, Clone)]
pub struct ResolvedEngineConfig {
    pub executable: PathBuf,
    pub working_dir: PathBuf,
    pub args: Vec<String>,
    pub options: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EngineCatalog {
    #[serde(default)]
    pub engines: Vec<EngineConfig>,
}

/// The exact bytes read when loading a catalog, or an observed missing file.
/// Bound to its absolute path so it cannot authorize overwriting another file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineCatalogSnapshot {
    path: PathBuf,
    contents: Option<Vec<u8>>,
}

impl EngineCatalogSnapshot {
    pub fn is_missing(&self) -> bool {
        self.contents.is_none()
    }

    fn ensure_unchanged(&self) -> Result<(), ConfigError> {
        if read_catalog_contents(&self.path)? != self.contents {
            return Err(ConfigError::Conflict {
                path: self.path.clone(),
            });
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Io { path: PathBuf, source: io::Error },
    Parse(toml::de::Error),
    Serialize(toml::ser::Error),
    Invalid(String),
    Conflict { path: PathBuf },
    Busy { path: PathBuf },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(formatter, "cannot access {}: {source}", path.display())
            }
            Self::Parse(source) => write!(formatter, "invalid engine catalog TOML: {source}"),
            Self::Serialize(source) => {
                write!(formatter, "cannot serialize engine catalog TOML: {source}")
            }
            Self::Invalid(message) => write!(formatter, "invalid engine configuration: {message}"),
            Self::Conflict { path } => write!(
                formatter,
                "configuration {} changed on disk or no longer matches the loaded file; reload before saving. Unsaved edits have been kept.",
                path.display()
            ),
            Self::Busy { path } => write!(
                formatter,
                "another window is saving configuration {}; try again after it finishes, or reload. Unsaved edits have been kept.",
                path.display()
            ),
        }
    }
}

impl Error for ConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse(source) => Some(source),
            Self::Serialize(source) => Some(source),
            Self::Invalid(_) | Self::Conflict { .. } | Self::Busy { .. } => None,
        }
    }
}

impl ConfigError {
    fn io(path: &Path, source: io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

impl EngineConfig {
    pub fn new(id: impl Into<String>, executable: impl Into<PathBuf>) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            executable: executable.into(),
            protocol: ProtocolKind::AutoDetect,
            working_dir: None,
            options: BTreeMap::new(),
            args: Vec::new(),
        }
    }

    /// Checks configuration data without checking whether paths exist.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.id.trim().is_empty() {
            return Err(ConfigError::Invalid("engine id must not be empty".into()));
        }
        if self.executable.as_os_str().is_empty() {
            return Err(ConfigError::Invalid(format!(
                "engine {:?} executable must not be empty",
                self.id
            )));
        }
        let mut has_eval_file = false;
        for (name, value) in &self.options {
            if name.trim().is_empty() {
                return Err(ConfigError::Invalid("option name must not be empty".into()));
            }
            validate_protocol_text(name, "option name")?;
            validate_protocol_text(value, "option value")?;
            if is_eval_file_option(name) {
                if has_eval_file {
                    return Err(ConfigError::Invalid(
                        "duplicate EvalFile options use equivalent names".into(),
                    ));
                }
                has_eval_file = true;
            }
        }
        for argument in &self.args {
            validate_protocol_text(argument, "engine argument")?;
        }
        Ok(())
    }

    /// Resolves a relative executable against the process's current directory.
    ///
    /// An explicit relative working directory is relative to the canonical
    /// executable's parent; otherwise that parent is the working directory.
    /// Explicit relative `EvalFile` values use the resulting working directory.
    /// Its option name ignores surrounding whitespace and ASCII case; resolved
    /// options contain exactly one canonical `EvalFile` key when configured.
    /// Catalog loading has already anchored its paths to the catalog directory.
    /// Only `pikafish.nnue` is discovered automatically, first in the working
    /// directory, then alongside the executable. An absent default is allowed.
    pub fn resolve(&self) -> Result<ResolvedEngineConfig, ConfigError> {
        self.validate()?;
        let executable = canonical_file(&self.executable, "executable")?;
        let executable_dir = executable.parent().ok_or_else(|| {
            ConfigError::Invalid(format!(
                "executable has no parent directory: {}",
                executable.display()
            ))
        })?;
        let requested_working_dir = self
            .working_dir
            .as_ref()
            .map(|path| executable_dir.join(path))
            .unwrap_or_else(|| executable_dir.to_path_buf());
        let working_dir = canonical_directory(&requested_working_dir)?;
        let mut options = self.options.clone();

        if let Some((name, eval_file)) = self
            .options
            .iter()
            .find(|(name, _)| is_eval_file_option(name))
        {
            let path = canonical_file(&working_dir.join(eval_file), "EvalFile")?;
            options.remove(name);
            options.insert("EvalFile".into(), protocol_path_string(&path)?);
        } else {
            for directory in [working_dir.as_path(), executable_dir] {
                let candidate = directory.join("pikafish.nnue");
                if candidate.is_file() {
                    let path = canonical_file(&candidate, "EvalFile")?;
                    options.insert("EvalFile".into(), protocol_path_string(&path)?);
                    break;
                }
            }
        }

        Ok(ResolvedEngineConfig {
            executable,
            working_dir,
            args: self.args.clone(),
            options,
        })
    }
}

impl EngineCatalog {
    /// Reads TOML and anchors relative executable, working-directory, and
    /// `EvalFile` paths to the configuration file's directory. No engine or NNUE
    /// files are read, checked for existence, or executed here.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let absolute_path =
            std::path::absolute(path).map_err(|source| ConfigError::io(path, source))?;
        let contents =
            fs::read(&absolute_path).map_err(|source| ConfigError::io(&absolute_path, source))?;
        Self::parse_contents(&absolute_path, &contents)
    }

    /// Loads a catalog and the exact bytes used to parse it in a single read.
    /// A missing file yields an empty catalog and a missing-file snapshot;
    /// unreadable, invalid UTF-8, or invalid TOML files still return an error.
    pub fn load_with_snapshot(
        path: impl AsRef<Path>,
    ) -> Result<(Self, EngineCatalogSnapshot), ConfigError> {
        let path = path.as_ref();
        let path = std::path::absolute(path).map_err(|source| ConfigError::io(path, source))?;
        let contents = read_catalog_contents(&path)?;
        let catalog = match &contents {
            Some(contents) => Self::parse_contents(&path, contents)?,
            None => Self::default(),
        };
        Ok((catalog, EngineCatalogSnapshot { path, contents }))
    }

    fn parse_contents(absolute_path: &Path, contents: &[u8]) -> Result<Self, ConfigError> {
        let text = std::str::from_utf8(contents).map_err(|source| {
            ConfigError::io(
                absolute_path,
                io::Error::new(io::ErrorKind::InvalidData, source),
            )
        })?;
        let mut catalog: Self = toml::from_str(text).map_err(ConfigError::Parse)?;
        // Validate before joining paths so an empty executable stays invalid.
        catalog.validate()?;
        let directory = absolute_path.parent().ok_or_else(|| {
            ConfigError::Invalid(format!(
                "catalog has no parent directory: {}",
                absolute_path.display()
            ))
        })?;
        for engine in &mut catalog.engines {
            engine.executable = directory.join(&engine.executable);
            if let Some(working_dir) = &mut engine.working_dir {
                *working_dir = directory.join(working_dir.as_path());
            }
            if let Some((_, eval_file)) = engine
                .options
                .iter_mut()
                .find(|(name, _)| is_eval_file_option(name))
            {
                *eval_file = protocol_path_string(&directory.join(eval_file.as_str()))?;
            }
        }
        catalog.validate()?;
        Ok(catalog)
    }

    /// Saves valid configuration data unconditionally, including unavailable paths.
    /// Editors should use `load_with_snapshot` and `save_if_unchanged` instead.
    /// Relative paths are written as provided and will be relative to this file
    /// when loaded; already-loaded paths remain absolute even after relocation.
    /// Writes and syncs a uniquely created sibling file before replacing the
    /// destination. A failed write or replacement leaves the old catalog intact.
    /// The caller is responsible for creating the parent directory.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        self.validate()?;
        let text = toml::to_string_pretty(self).map_err(ConfigError::Serialize)?;
        let path = path.as_ref();
        let path = std::path::absolute(path).map_err(|source| ConfigError::io(path, source))?;
        write_catalog_atomically(&path, text.as_bytes(), None)
    }

    /// Saves only if the destination still matches the loaded snapshot, including
    /// whether it exists. Updates the snapshot to the bytes written on success;
    /// every failure leaves both the snapshot and existing catalog untouched.
    /// The caller is responsible for creating the parent directory.
    ///
    /// A persistent sibling `.lock` file serializes participating writers of the
    /// same catalog path from comparison through replacement. Lock acquisition
    /// never waits. External editors and unconditional `save` calls do not take
    /// this lock: a second comparison just before rename narrows their race, but
    /// filesystem APIs cannot make that comparison and rename a strict CAS.
    pub fn save_if_unchanged(
        &self,
        path: impl AsRef<Path>,
        snapshot: &mut EngineCatalogSnapshot,
    ) -> Result<(), ConfigError> {
        self.validate()?;
        let contents = toml::to_string_pretty(self)
            .map_err(ConfigError::Serialize)?
            .into_bytes();
        let path = path.as_ref();
        let path = std::path::absolute(path).map_err(|source| ConfigError::io(path, source))?;
        if path != snapshot.path {
            return Err(ConfigError::Conflict { path });
        }
        let _lock = try_lock_catalog(&path)?;
        snapshot.ensure_unchanged()?;
        write_catalog_atomically(&path, &contents, Some(snapshot))?;
        // Do not re-read: an external edit after replacement must cause the next
        // save to conflict, not become the baseline of this in-memory catalog.
        snapshot.contents = Some(contents);
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut ids = BTreeSet::new();
        for engine in &self.engines {
            engine.validate()?;
            if !ids.insert(engine.id.as_str()) {
                return Err(ConfigError::Invalid(format!(
                    "duplicate engine id {:?}",
                    engine.id
                )));
            }
        }
        Ok(())
    }
}

fn read_catalog_contents(path: &Path) -> Result<Option<Vec<u8>>, ConfigError> {
    match fs::read(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigError::io(path, source)),
    }
}

fn try_lock_catalog(path: &Path) -> Result<fs::File, ConfigError> {
    let mut name = path
        .file_name()
        .ok_or_else(|| ConfigError::Invalid("catalog path has no file name".into()))?
        .to_os_string();
    name.push(".lock");
    let lock_path = path.with_file_name(name);
    // Never unlink this file: another process may already have its inode open.
    // The OS releases the lock when this handle closes, including on a crash.
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|source| ConfigError::io(&lock_path, source))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(ConfigError::Busy {
            path: path.to_path_buf(),
        }),
        Err(fs::TryLockError::Error(source)) => Err(ConfigError::io(&lock_path, source)),
    }
}

fn write_catalog_atomically(
    path: &Path,
    contents: &[u8],
    snapshot: Option<&EngineCatalogSnapshot>,
) -> Result<(), ConfigError> {
    let directory = path.parent().ok_or_else(|| {
        ConfigError::Invalid(format!(
            "catalog has no parent directory: {}",
            path.display()
        ))
    })?;
    let (temporary_path, mut file) =
        create_temporary_catalog(directory).map_err(|source| ConfigError::io(path, source))?;
    let result = file.write_all(contents).and_then(|()| file.sync_all());
    // Close before renaming or removing, including on Windows.
    drop(file);
    let result = result
        .map_err(|source| ConfigError::io(path, source))
        .and_then(|()| match snapshot {
            Some(snapshot) => snapshot.ensure_unchanged(),
            None => Ok(()),
        })
        .and_then(|()| {
            fs::rename(&temporary_path, path).map_err(|source| ConfigError::io(path, source))
        });
    if result.is_err() {
        // Only remove the file whose create_new succeeded in this call.
        let _ = fs::remove_file(&temporary_path);
    }
    result
}

static NEXT_TEMPORARY_CATALOG: AtomicU64 = AtomicU64::new(0);

fn create_temporary_catalog(directory: &Path) -> io::Result<(PathBuf, fs::File)> {
    for _ in 0..128 {
        let counter = NEXT_TEMPORARY_CATALOG.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            ".xiangqi-forge-{}-{counter}.tmp",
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
        "cannot allocate a unique temporary catalog file",
    ))
}

fn default_protocol() -> ProtocolKind {
    ProtocolKind::AutoDetect
}

fn is_eval_file_option(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case("EvalFile")
}

fn validate_protocol_text(value: &str, description: &str) -> Result<(), ConfigError> {
    if value.contains(['\r', '\n', '\0']) {
        return Err(ConfigError::Invalid(format!(
            "{description} must not contain CR, LF, or NUL"
        )));
    }
    Ok(())
}

fn canonical_file(path: &Path, description: &str) -> Result<PathBuf, ConfigError> {
    let canonical = fs::canonicalize(path).map_err(|source| ConfigError::io(path, source))?;
    let metadata = fs::metadata(&canonical).map_err(|source| ConfigError::io(path, source))?;
    if !metadata.is_file() {
        return Err(ConfigError::Invalid(format!(
            "{description} must be a file: {}",
            path.display()
        )));
    }
    Ok(canonical)
}

fn canonical_directory(path: &Path) -> Result<PathBuf, ConfigError> {
    let canonical = fs::canonicalize(path).map_err(|source| ConfigError::io(path, source))?;
    let metadata = fs::metadata(&canonical).map_err(|source| ConfigError::io(path, source))?;
    if !metadata.is_dir() {
        return Err(ConfigError::Invalid(format!(
            "working directory must be a directory: {}",
            path.display()
        )));
    }
    Ok(canonical)
}

fn protocol_path_string(path: &Path) -> Result<String, ConfigError> {
    let text = path.to_str().ok_or_else(|| {
        ConfigError::Invalid(format!(
            "EvalFile path cannot be represented as UTF-8: {}",
            path.display()
        ))
    })?;
    // PathBuf keeps native canonical paths for process APIs. Protocol options
    // need ordinary drive/UNC paths for engines that do not accept \\?\ paths.
    #[cfg(windows)]
    let text = normalize_windows_protocol_path(text);
    #[cfg(not(windows))]
    let text = text.to_owned();
    validate_protocol_text(&text, "resolved EvalFile path")?;
    Ok(text)
}

#[cfg(any(windows, test))]
fn normalize_windows_protocol_path(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    if let Some(drive_path) = path.strip_prefix(r"\\?\") {
        let bytes = drive_path.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            return drive_path.to_owned();
        }
    }
    // Preserve ordinary UNC paths and other device namespaces verbatim.
    path.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    struct TempDirectory(PathBuf);

    impl TempDirectory {
        fn new() -> Self {
            loop {
                let counter = NEXT_TEMP_DIRECTORY.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "xiangqi-forge-config-{}-{counter}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create test directory: {error}"),
                }
            }
        }

        fn dir(&self, relative: impl AsRef<Path>) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn file(&self, relative: impl AsRef<Path>) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            // Deliberately not an executable: resolving must never run it.
            fs::write(&path, b"configuration test fixture").unwrap();
            path
        }

        fn catalog(&self, text: &str) -> PathBuf {
            let path = self.0.join("engines.toml");
            fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for TempDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn assert_eval_file(resolved: &ResolvedEngineConfig, expected: &Path) {
        let value = resolved.options.get("EvalFile").unwrap();
        assert!(Path::new(value).is_absolute());
        assert_eq!(
            fs::canonicalize(value).unwrap(),
            fs::canonicalize(expected).unwrap()
        );
        #[cfg(windows)]
        assert!(!value.starts_with(r"\\?\"));
    }

    #[test]
    fn new_uses_id_as_name_and_auto_detect_defaults() {
        let engine = EngineConfig::new("pikafish", "engine without extension");
        assert_eq!(engine.id, "pikafish");
        assert_eq!(engine.name, "pikafish");
        assert_eq!(engine.executable, Path::new("engine without extension"));
        assert!(matches!(engine.protocol, ProtocolKind::AutoDetect));
        assert!(engine.working_dir.is_none());
        assert!(engine.options.is_empty());
        assert!(engine.args.is_empty());
    }

    #[test]
    fn serde_defaults_optional_fields_and_accepts_empty_catalog() {
        let catalog: EngineCatalog = toml::from_str(
            r#"
[[engines]]
id = "simple"
name = "Simple engine"
executable = "unavailable"
"#,
        )
        .unwrap();
        let engine = &catalog.engines[0];
        assert!(matches!(engine.protocol, ProtocolKind::AutoDetect));
        assert!(engine.working_dir.is_none());
        assert!(engine.options.is_empty());
        assert!(engine.args.is_empty());
        assert!(toml::from_str::<EngineCatalog>("")
            .unwrap()
            .engines
            .is_empty());
    }

    #[test]
    fn load_anchors_all_relative_paths_without_requiring_files() {
        let temp = TempDirectory::new();
        let directory = temp.dir("配置 with spaces");
        let path = directory.join("engines.toml");
        fs::write(
            &path,
            r#"
[[engines]]
id = "offline"
name = "尚未安装"
executable = "missing/bin engine"
working_dir = "missing/工作目录"
[engines.options]
EvalFile = "missing/网络 weights.nnue"
Threads = "4"
"#,
        )
        .unwrap();
        let catalog = EngineCatalog::load(&path).unwrap();
        let engine = &catalog.engines[0];
        assert_eq!(engine.executable, directory.join("missing/bin engine"));
        assert_eq!(
            engine.working_dir.as_deref(),
            Some(directory.join("missing/工作目录").as_path())
        );
        assert_eq!(
            Path::new(&engine.options["EvalFile"]),
            directory.join("missing/网络 weights.nnue")
        );
        assert_eq!(engine.options["Threads"], "4");
        assert!(engine.resolve().is_err());

        let moved_path = temp.dir("relocated catalog").join("engines.toml");
        catalog.save(&moved_path).unwrap();
        let moved = EngineCatalog::load(moved_path).unwrap();
        assert_eq!(moved.engines[0].executable, engine.executable);
        assert_eq!(moved.engines[0].working_dir, engine.working_dir);
        assert_eq!(moved.engines[0].options, engine.options);
    }

    #[test]
    fn loaded_eval_file_is_relative_to_catalog_not_working_directory() {
        let temp = TempDirectory::new();
        let executable = temp.file("bin/engine");
        let working_dir = temp.dir("run directory");
        let weights = temp.file("weights/自定义.nnue");
        let path = temp.catalog(
            r#"
[[engines]]
id = "catalog"
name = "Catalog engine"
executable = "bin/engine"
working_dir = "run directory"
[engines.options]
EvalFile = "weights/自定义.nnue"
"#,
        );
        let resolved = EngineCatalog::load(path).unwrap().engines[0]
            .resolve()
            .unwrap();
        assert_eq!(resolved.executable, executable.canonicalize().unwrap());
        assert_eq!(resolved.working_dir, working_dir.canonicalize().unwrap());
        assert_eval_file(&resolved, &weights);
    }

    #[test]
    fn save_and_load_preserve_options_args_and_toml_escaping() {
        let temp = TempDirectory::new();
        let mut engine = EngineConfig::new("中文 engine", temp.0.join("引擎 with spaces/pikafish"));
        engine.name = r#"皮卡鱼 "候选" \ 引擎"#.into();
        engine.protocol = ProtocolKind::Ucci;
        engine.working_dir = Some(temp.0.join("工作目录 with spaces"));
        engine.options.insert(
            "EvalFile".into(),
            temp.0
                .join("权重 with spaces/custom.nnue")
                .to_str()
                .unwrap()
                .into(),
        );
        engine
            .options
            .insert("Sixty Move Rule".into(), "true".into());
        engine.options.insert(
            "Book Path".into(),
            r#"C:\Program Files\象棋\book "quoted".bin"#.into(),
        );
        engine.options.insert("Empty Value".into(), String::new());
        engine.args = vec![
            "--config".into(),
            r#"C:\Program Files\象棋\设置 "引号".toml"#.into(),
            "--label=多 字".into(),
            String::new(),
            "tab\tallowed".into(),
        ];
        let catalog = EngineCatalog {
            engines: vec![engine],
        };
        let path = temp.0.join("engines.toml");
        catalog.save(&path).unwrap();
        let loaded = EngineCatalog::load(&path).unwrap();
        let expected = &catalog.engines[0];
        let actual = &loaded.engines[0];
        assert_eq!(actual.id, expected.id);
        assert_eq!(actual.name, expected.name);
        assert_eq!(actual.executable, expected.executable);
        assert_eq!(actual.working_dir, expected.working_dir);
        assert_eq!(actual.options, expected.options);
        assert_eq!(actual.args, expected.args);
        assert!(matches!(actual.protocol, ProtocolKind::Ucci));
        // Neither saving nor loading requires the referenced engine to exist.
        assert!(!actual.executable.exists());
    }

    #[test]
    fn toml_roundtrips_windows_drive_unc_and_verbatim_paths() {
        for path in [
            r"C:\Program Files\中国象棋\pikafish.exe",
            r"\\server\share name\象棋.exe",
            r"\\?\C:\Program Files\象棋\pikafish.exe",
            r"\\?\UNC\server\share name\象棋.exe",
        ] {
            let mut engine = EngineConfig::new("windows", path);
            engine.protocol = ProtocolKind::Uci;
            engine.working_dir = Some(PathBuf::from(path));
            let catalog = EngineCatalog {
                engines: vec![engine],
            };
            let text = toml::to_string_pretty(&catalog).unwrap();
            let loaded: EngineCatalog = toml::from_str(&text).unwrap();
            assert_eq!(loaded.engines[0].executable, Path::new(path));
            assert_eq!(
                loaded.engines[0].working_dir.as_deref(),
                Some(Path::new(path))
            );
            assert!(matches!(loaded.engines[0].protocol, ProtocolKind::Uci));
        }
    }

    #[test]
    fn load_rejects_invalid_toml_types_protocols_and_escapes() {
        let temp = TempDirectory::new();
        for text in [
            "[[engines]\nid = \"broken\"",
            "[[engines]]\nid = 7\nname = 'engine'\nexecutable = 'engine'",
            "[[engines]]\nid = 'engine'\nname = 'engine'\nexecutable = 'engine'\nprotocol = 'other'",
            "[[engines]]\nid = 'engine'\nexecutable = 'engine'",
            "[[engines]]\nid = 'engine'\nname = 'engine'\nexecutable = \"C:\\Program Files\\engine\"",
            "[[engines]]\nid = 'engine'\nname = 'engine'\nexecutable = 'engine'\n[engines.options]\nHash = 128",
        ] {
            let error = EngineCatalog::load(temp.catalog(text)).unwrap_err();
            assert!(matches!(error, ConfigError::Parse(_)), "{error}");
            assert!(error.source().is_some());
        }
    }

    #[test]
    fn validation_rejects_empty_ids_executables_and_duplicate_ids() {
        for id in ["", "   ", "\t\n"] {
            assert!(EngineConfig::new(id, "engine").validate().is_err());
        }
        assert!(EngineConfig::new("empty path", "").validate().is_err());
        let engine = EngineConfig::new("same", "engine");
        let catalog = EngineCatalog {
            engines: vec![engine.clone(), engine],
        };
        let error = catalog.validate().unwrap_err();
        assert!(error.to_string().contains("duplicate engine id"));
        assert!(error.source().is_none());
    }

    #[test]
    fn validation_rejects_protocol_injection_and_allows_spaces() {
        for forbidden in ['\r', '\n', '\0'] {
            let bad = format!("value{forbidden}quit");
            let mut engine = EngineConfig::new("options", "unavailable engine");
            engine.options.insert(bad.clone(), "1".into());
            assert!(engine.validate().is_err());
            engine.options.clear();
            engine.options.insert("Hash".into(), bad.clone());
            assert!(engine.validate().is_err());
            engine.options.clear();
            engine.args.push(bad);
            assert!(engine.validate().is_err());
            assert!(matches!(engine.resolve(), Err(ConfigError::Invalid(_))));
        }
        let mut engine = EngineConfig::new("spaces", "engine with spaces");
        engine
            .options
            .insert("Book File".into(), "中文 book path.bin".into());
        engine.args = vec![
            "--label=中文 name".into(),
            "two words".into(),
            String::new(),
        ];
        engine.validate().unwrap();
    }

    #[test]
    fn empty_or_whitespace_option_names_are_rejected_before_io() {
        let temp = TempDirectory::new();
        for name in ["", "   ", "\t", "\u{3000}"] {
            let mut engine = EngineConfig::new("blank option", "unavailable engine");
            engine.options.insert(name.into(), "16".into());
            let error = engine.validate().unwrap_err();
            assert!(error.to_string().contains("option name must not be empty"));
            assert!(matches!(engine.resolve(), Err(ConfigError::Invalid(_))));

            let catalog = EngineCatalog {
                engines: vec![engine],
            };
            let path = temp.catalog("leave this intact");
            assert!(matches!(catalog.save(&path), Err(ConfigError::Invalid(_))));
            assert_eq!(fs::read_to_string(&path).unwrap(), "leave this intact");

            // Bypass save to simulate a hand-edited invalid configuration file.
            let text = toml::to_string_pretty(&catalog).unwrap();
            assert!(matches!(
                EngineCatalog::load(temp.catalog(&text)),
                Err(ConfigError::Invalid(_))
            ));
        }
    }

    #[test]
    fn load_validates_before_expanding_paths() {
        let temp = TempDirectory::new();
        let path = temp.catalog("[[engines]]\nid = 'empty'\nname = 'Empty'\nexecutable = ''");
        assert!(matches!(
            EngineCatalog::load(&path),
            Err(ConfigError::Invalid(_))
        ));
        let path = temp.catalog(
            "[[engines]]\nid = 'injected'\nname = 'Injected'\nexecutable = 'engine'\nargs = [\"ok\\nquit\"]",
        );
        assert!(matches!(
            EngineCatalog::load(&path),
            Err(ConfigError::Invalid(_))
        ));
        let path = temp.catalog(
            "[[engines]]\nid = 'same'\nname = 'First'\nexecutable = 'one'\n[[engines]]\nid = 'same'\nname = 'Second'\nexecutable = 'two'",
        );
        assert!(matches!(
            EngineCatalog::load(&path),
            Err(ConfigError::Invalid(_))
        ));
    }

    #[test]
    fn invalid_save_does_not_create_or_overwrite_files() {
        let temp = TempDirectory::new();
        let engine = EngineConfig::new("duplicate", "engine");
        let catalog = EngineCatalog {
            engines: vec![engine.clone(), engine],
        };
        let existing = temp.catalog("leave this intact");
        assert!(catalog.save(&existing).is_err());
        assert_eq!(fs::read_to_string(existing).unwrap(), "leave this intact");
        let absent = temp.0.join("must-not-be-created.toml");
        assert!(catalog.save(&absent).is_err());
        assert!(!absent.exists());
    }

    #[test]
    fn atomic_save_replaces_existing_file_and_keeps_unrelated_temporary_files() {
        let temp = TempDirectory::new();
        let path = temp.catalog("old catalog contents that must be replaced completely");
        let unrelated = temp.0.join(".xiangqi-forge-unrelated.tmp");
        fs::write(&unrelated, "another writer owns this").unwrap();
        let catalog = EngineCatalog {
            engines: vec![EngineConfig::new(
                "replacement",
                temp.0.join("引擎 with spaces"),
            )],
        };
        catalog.save(&path).unwrap();
        let loaded = EngineCatalog::load(&path).unwrap();
        assert_eq!(loaded.engines.len(), 1);
        assert_eq!(loaded.engines[0].id, "replacement");
        assert_eq!(loaded.engines[0].executable, catalog.engines[0].executable);
        assert_eq!(
            fs::read_to_string(&unrelated).unwrap(),
            "another writer owns this"
        );
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
        // Replacing a longer file with an empty catalog cannot leave trailing TOML.
        EngineCatalog::default().save(&path).unwrap();
        assert!(EngineCatalog::load(&path).unwrap().engines.is_empty());
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
    }

    #[test]
    fn failed_atomic_replacement_cleans_only_its_own_temporary_file() {
        let temp = TempDirectory::new();
        let destination = temp.dir("existing directory");
        let contents = destination.join("keep.txt");
        fs::write(&contents, "keep directory contents").unwrap();
        let unrelated = temp.0.join(".xiangqi-forge-unrelated.tmp");
        fs::write(&unrelated, "keep another writer's file").unwrap();
        let error = EngineCatalog::default().save(&destination).unwrap_err();
        assert!(matches!(error, ConfigError::Io { .. }));
        assert_eq!(
            fs::read_to_string(&contents).unwrap(),
            "keep directory contents"
        );
        assert_eq!(
            fs::read_to_string(&unrelated).unwrap(),
            "keep another writer's file"
        );
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
    }

    #[test]
    fn atomic_save_requires_an_existing_parent_directory() {
        let temp = TempDirectory::new();
        let path = temp.0.join("missing parent/engines.toml");
        assert!(matches!(
            EngineCatalog::default().save(&path),
            Err(ConfigError::Io { .. })
        ));
        assert!(!path.parent().unwrap().exists());
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn failed_replacement_of_a_locked_file_preserves_original_catalog() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = TempDirectory::new();
        let path = temp.catalog("original catalog bytes");
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let result = EngineCatalog::default().save(&path);
        drop(locked);
        assert!(matches!(result, Err(ConfigError::Io { .. })));
        assert_eq!(fs::read_to_string(&path).unwrap(), "original catalog bytes");
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[test]
    fn snapshot_retains_parsed_bytes_before_path_expansion() {
        let temp = TempDirectory::new();
        let text = "# Preserve the exact source, including comments and spelling.\r\n\
            [[engines]]\n\
            id = 'offline'\nname = 'Offline'\nexecutable = 'bin/engine'\n\
            working_dir = 'run'\n[engines.options]\n\
            evalfile = 'weights/custom.nnue'\nUnknown = '  keep this  '\n";
        let path = temp.catalog(text);
        let (catalog, mut snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
        assert_eq!(snapshot.contents.as_deref(), Some(text.as_bytes()));
        assert!(!snapshot.is_missing());
        assert_eq!(catalog.engines[0].executable, temp.0.join("bin/engine"));
        assert_eq!(catalog.engines[0].working_dir, Some(temp.0.join("run")));
        assert_eq!(
            Path::new(&catalog.engines[0].options["evalfile"]),
            temp.0.join("weights/custom.nnue")
        );
        assert_eq!(catalog.engines[0].options["Unknown"], "  keep this  ");
        catalog.save_if_unchanged(&path, &mut snapshot).unwrap();
        assert_eq!(snapshot.contents, Some(fs::read(&path).unwrap()));
        assert_ne!(snapshot.contents.as_deref(), Some(text.as_bytes()));
    }

    #[test]
    fn conditional_save_preserves_other_writer_additions_until_reload() {
        let temp = TempDirectory::new();
        let path = temp.0.join("engines.toml");
        EngineCatalog {
            engines: vec![EngineConfig::new("first", temp.0.join("first engine"))],
        }
        .save(&path)
        .unwrap();
        let (mut first, mut first_snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
        let (mut second, mut second_snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
        second
            .engines
            .push(EngineConfig::new("second", "second engine"));
        second
            .save_if_unchanged(&path, &mut second_snapshot)
            .unwrap();
        let disk = fs::read(&path).unwrap();
        let old_snapshot = first_snapshot.clone();
        first.engines[0].name = "Unsaved rename".into();
        let error = first
            .save_if_unchanged(&path, &mut first_snapshot)
            .unwrap_err();
        assert!(matches!(error, ConfigError::Conflict { .. }));
        assert!(error.to_string().contains("reload before saving"));
        assert_eq!(fs::read(&path).unwrap(), disk);
        assert_eq!(first_snapshot, old_snapshot);
        assert_eq!(first.engines[0].name, "Unsaved rename");

        let (mut reloaded, mut snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
        reloaded.engines[0].name = first.engines[0].name.clone();
        reloaded.save_if_unchanged(&path, &mut snapshot).unwrap();
        let saved = EngineCatalog::load(&path).unwrap();
        assert_eq!(saved.engines.len(), 2);
        assert_eq!(saved.engines[0].name, "Unsaved rename");
        assert_eq!(saved.engines[1].id, "second");
    }

    #[test]
    fn conditional_save_detects_corruption_deletion_and_comment_only_edits() {
        let temp = TempDirectory::new();
        for changed in [
            Some(b"[[engines\ncorrupt".as_slice()),
            Some(b"\xff\xfe".as_slice()),
            Some(b"# externally edited\nengines = []\n".as_slice()),
            None,
        ] {
            let path = temp.catalog("engines = []\n");
            let (catalog, mut snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
            let original = snapshot.clone();
            match changed {
                Some(contents) => fs::write(&path, contents).unwrap(),
                None => fs::remove_file(&path).unwrap(),
            }
            assert!(matches!(
                catalog.save_if_unchanged(&path, &mut snapshot),
                Err(ConfigError::Conflict { .. })
            ));
            assert_eq!(snapshot, original);
            assert_eq!(read_catalog_contents(&path).unwrap().as_deref(), changed);
        }
    }

    #[test]
    fn missing_snapshot_distinguishes_an_empty_file_and_updates_after_each_save() {
        let temp = TempDirectory::new();
        let path = temp.0.join("engines.toml");
        let (mut catalog, mut snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
        assert!(snapshot.is_missing());
        assert!(catalog.engines.is_empty());
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 0);
        fs::write(&path, b"").unwrap();
        assert!(matches!(
            catalog.save_if_unchanged(&path, &mut snapshot),
            Err(ConfigError::Conflict { .. })
        ));
        assert!(snapshot.is_missing());
        assert_eq!(fs::read(&path).unwrap(), b"");
        fs::remove_file(&path).unwrap();
        catalog
            .engines
            .push(EngineConfig::new("new", "missing engine"));
        for name in ["First save", "Second save", "Second save"] {
            catalog.engines[0].name = name.into();
            catalog.save_if_unchanged(&path, &mut snapshot).unwrap();
            assert!(!snapshot.is_missing());
            assert_eq!(snapshot.contents, Some(fs::read(&path).unwrap()));
            assert_eq!(EngineCatalog::load(&path).unwrap().engines[0].name, name);
        }
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
    }

    #[test]
    fn snapshot_cannot_authorize_saving_a_different_path() {
        let temp = TempDirectory::new();
        let path = temp.catalog("engines = []\n");
        let other = temp.0.join("other.toml");
        let (catalog, mut snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
        let original = snapshot.clone();
        assert!(matches!(
            catalog.save_if_unchanged(&other, &mut snapshot),
            Err(ConfigError::Conflict { .. })
        ));
        assert_eq!(snapshot, original);
        assert!(!other.exists());
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[test]
    fn conditional_save_returns_busy_without_waiting_and_retries_after_unlock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let temp = TempDirectory::new();
        let path = temp.catalog("engines = []\n");
        let (catalog, snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
        let lock = try_lock_catalog(&path).unwrap();
        let (sender, receiver) = mpsc::channel();
        let worker_path = path.clone();
        let mut worker_snapshot = snapshot.clone();
        let worker = std::thread::spawn(move || {
            let result = catalog.save_if_unchanged(&worker_path, &mut worker_snapshot);
            sender.send((result, worker_snapshot)).unwrap();
        });
        let result = receiver.recv_timeout(Duration::from_secs(2));
        // Release even if a regression blocked the worker, before asserting.
        drop(lock);
        worker.join().unwrap();
        let (result, mut actual_snapshot) = result.expect("saving must not wait for the lock");
        assert!(matches!(result, Err(ConfigError::Busy { .. })));
        assert_eq!(actual_snapshot, snapshot);
        assert_eq!(fs::read(&path).unwrap(), b"engines = []\n");
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
        // The persistent lock file is reusable, not evidence of a stale lock.
        EngineCatalog::default()
            .save_if_unchanged(&path, &mut actual_snapshot)
            .unwrap();
        let _lock = try_lock_catalog(&path).unwrap();
    }

    #[test]
    fn simultaneous_conditional_saves_commit_only_one_writer() {
        use std::sync::{Arc, Barrier};

        let temp = TempDirectory::new();
        let path = temp.0.join("engines.toml");
        EngineCatalog {
            engines: vec![EngineConfig::new("same", "missing engine")],
        }
        .save(&path)
        .unwrap();
        let (catalog, snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let workers: Vec<_> = ["First writer", "Second writer"]
            .into_iter()
            .map(|name| {
                let path = path.clone();
                let mut catalog = catalog.clone();
                let mut snapshot = snapshot.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    catalog.engines[0].name = name.into();
                    barrier.wait();
                    (name, catalog.save_if_unchanged(&path, &mut snapshot))
                })
            })
            .collect();
        barrier.wait();
        let results: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert_eq!(
            results.iter().filter(|(_, result)| result.is_ok()).count(),
            1
        );
        for (_, result) in &results {
            assert!(matches!(
                result,
                Ok(()) | Err(ConfigError::Conflict { .. } | ConfigError::Busy { .. })
            ));
        }
        let winner = results.iter().find(|(_, result)| result.is_ok()).unwrap().0;
        assert_eq!(EngineCatalog::load(&path).unwrap().engines[0].name, winner);
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
    }

    #[test]
    fn atomic_replace_rechecks_snapshot_and_cleans_prepared_file_on_conflict() {
        let temp = TempDirectory::new();
        let path = temp.catalog("engines = []\n");
        let (_, snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
        snapshot.ensure_unchanged().unwrap();
        // Simulate an editor changing the file after the initial comparison.
        fs::write(&path, "# external edit\nengines = []\n").unwrap();
        let unrelated = temp.file(".xiangqi-forge-unrelated.tmp");
        let error =
            write_catalog_atomically(&path, b"engines = []\n", Some(&snapshot)).unwrap_err();
        assert!(matches!(error, ConfigError::Conflict { .. }));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# external edit\nengines = []\n"
        );
        assert!(unrelated.exists());
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn failed_conditional_replacement_keeps_snapshot_and_allows_retry() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = TempDirectory::new();
        let path = temp.catalog("# original bytes\nengines = []\n");
        let (catalog, mut snapshot) = EngineCatalog::load_with_snapshot(&path).unwrap();
        let original = snapshot.clone();
        // Permit reads for both comparisons but forbid atomic replacement.
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        let result = catalog.save_if_unchanged(&path, &mut snapshot);
        drop(locked);
        assert!(matches!(result, Err(ConfigError::Io { .. })));
        assert_eq!(snapshot, original);
        assert_eq!(snapshot.contents, Some(fs::read(&path).unwrap()));
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
        catalog.save_if_unchanged(&path, &mut snapshot).unwrap();
        assert_eq!(snapshot.contents, Some(fs::read(&path).unwrap()));
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
    }

    #[test]
    fn resolve_uses_executable_parent_and_accepts_embedded_nnue() {
        let temp = TempDirectory::new();
        let executable = temp.file("中文 引擎/engine without extension");
        let mut engine = EngineConfig::new("embedded", &executable);
        engine.args = vec!["--name=含 空格".into()];
        engine.options.insert("Threads".into(), "2".into());
        let resolved = engine.resolve().unwrap();
        assert_eq!(resolved.executable, executable.canonicalize().unwrap());
        assert_eq!(
            resolved.working_dir,
            executable.parent().unwrap().canonicalize().unwrap()
        );
        assert_eq!(resolved.args, engine.args);
        assert_eq!(resolved.options, engine.options);
        assert!(!resolved.options.contains_key("EvalFile"));
    }

    #[test]
    fn direct_relative_cwd_uses_executable_parent_and_eval_file_uses_cwd() {
        let temp = TempDirectory::new();
        let executable = temp.file("bin/engine");
        let working_dir = temp.dir("bin/工作目录 with spaces");
        let weights = temp.file("bin/工作目录 with spaces/自定义 weights.nnue");
        let mut engine = EngineConfig::new("relative", executable);
        engine.working_dir = Some("工作目录 with spaces".into());
        engine
            .options
            .insert("EvalFile".into(), "自定义 weights.nnue".into());
        let resolved = engine.resolve().unwrap();
        assert_eq!(resolved.working_dir, working_dir.canonicalize().unwrap());
        assert_eval_file(&resolved, &weights);
        assert_eq!(engine.options["EvalFile"], "自定义 weights.nnue");
        assert_eq!(
            engine.working_dir.as_deref(),
            Some(Path::new("工作目录 with spaces"))
        );
    }

    #[test]
    fn explicit_absolute_cwd_and_eval_file_override_defaults() {
        let temp = TempDirectory::new();
        let executable = temp.file("bin/engine");
        let working_dir = temp.dir("chosen working directory");
        let weights = temp.file("weights/explicit.nnue");
        temp.file("bin/pikafish.nnue");
        temp.file("chosen working directory/pikafish.nnue");
        let mut engine = EngineConfig::new("explicit", executable);
        engine.working_dir = Some(working_dir.clone());
        engine
            .options
            .insert("EvalFile".into(), weights.to_str().unwrap().into());
        let resolved = engine.resolve().unwrap();
        assert_eq!(resolved.working_dir, working_dir.canonicalize().unwrap());
        assert_eval_file(&resolved, &weights);
    }

    #[test]
    fn load_anchors_eval_file_aliases_to_catalog_directory() {
        let temp = TempDirectory::new();
        temp.file("bin/engine");
        temp.dir("run");
        let weights = temp.file("weights/配置 权重.nnue");
        temp.file("run/pikafish.nnue");
        temp.file("bin/pikafish.nnue");
        for name in ["evalfile", "EVALFILE", " \teVaLfIlE \t"] {
            let mut engine = EngineConfig::new("alias", "bin/engine");
            engine.working_dir = Some("run".into());
            engine
                .options
                .insert(name.into(), "weights/配置 权重.nnue".into());
            let catalog = EngineCatalog {
                engines: vec![engine],
            };
            let path = temp.0.join("engines.toml");
            catalog.save(&path).unwrap();
            let loaded = EngineCatalog::load(&path).unwrap();
            let engine = &loaded.engines[0];
            assert_eq!(Path::new(&engine.options[name]), weights);
            let resolved = engine.resolve().unwrap();
            assert_eval_file(&resolved, &weights);
            assert_eq!(resolved.options.len(), 1);

            // Loading unavailable aliases must still succeed without resolving.
            let mut missing = catalog.clone();
            missing.engines[0]
                .options
                .insert(name.into(), "missing.nnue".into());
            missing.save(&path).unwrap();
            let loaded = EngineCatalog::load(&path).unwrap();
            assert_eq!(
                Path::new(&loaded.engines[0].options[name]),
                temp.0.join("missing.nnue")
            );
            assert!(loaded.engines[0].resolve().is_err());
        }
    }

    #[test]
    fn explicit_eval_file_aliases_normalize_and_suppress_auto_discovery() {
        let temp = TempDirectory::new();
        let executable = temp.file("bin/engine");
        let working_dir = temp.dir("run");
        let weights = temp.file("run/custom 权重.nnue");
        temp.file("run/pikafish.nnue");
        temp.file("bin/pikafish.nnue");
        for name in ["evalfile", "EVALFILE", " \teVaLfIlE \t"] {
            let mut engine = EngineConfig::new("alias", &executable);
            engine.working_dir = Some(working_dir.clone());
            engine
                .options
                .insert(name.into(), "custom 权重.nnue".into());
            engine.options.insert("Hash".into(), "32".into());
            let resolved = engine.resolve().unwrap();
            assert_eval_file(&resolved, &weights);
            assert_eq!(resolved.options.len(), 2);
            assert_eq!(resolved.options["Hash"], "32");
            assert!(!resolved.options.contains_key(name));
            assert_eq!(engine.options[name], "custom 权重.nnue");
        }
    }

    #[test]
    fn duplicate_eval_file_aliases_are_rejected_before_path_resolution_or_save() {
        let temp = TempDirectory::new();
        for (first, second) in [
            ("EvalFile", "evalfile"),
            ("EVALFILE", "evalfile"),
            ("EvalFile", " EvalFile "),
            (" \teVaLfIlE \t", "EVALFILE"),
        ] {
            let mut engine = EngineConfig::new("duplicate aliases", "missing engine");
            engine.options.insert(first.into(), "one.nnue".into());
            engine.options.insert(second.into(), "two.nnue".into());
            assert!(engine
                .validate()
                .unwrap_err()
                .to_string()
                .contains("duplicate EvalFile"));
            assert!(matches!(engine.resolve(), Err(ConfigError::Invalid(_))));
            let catalog = EngineCatalog {
                engines: vec![engine],
            };
            let path = temp.catalog("leave this intact");
            assert!(matches!(catalog.save(&path), Err(ConfigError::Invalid(_))));
            assert_eq!(fs::read_to_string(&path).unwrap(), "leave this intact");
            let text = toml::to_string_pretty(&catalog).unwrap();
            assert!(matches!(
                EngineCatalog::load(temp.catalog(&text)),
                Err(ConfigError::Invalid(_))
            ));
        }
    }

    #[test]
    fn auto_nnue_prefers_working_directory_then_executable_directory() {
        let temp = TempDirectory::new();
        let executable = temp.file("bin/engine");
        let working_dir = temp.dir("run");
        let exe_weights = temp.file("bin/pikafish.nnue");
        let cwd_weights = temp.file("run/pikafish.nnue");
        let mut engine = EngineConfig::new("discover", executable);
        engine.working_dir = Some(working_dir);
        assert_eval_file(&engine.resolve().unwrap(), &cwd_weights);
        fs::remove_file(cwd_weights).unwrap();
        assert_eval_file(&engine.resolve().unwrap(), &exe_weights);
        fs::remove_file(exe_weights).unwrap();
        temp.file("run/another.nnue");
        temp.file("bin/some-network.nnue");
        temp.dir("run/pikafish.nnue");
        assert!(!engine.resolve().unwrap().options.contains_key("EvalFile"));
        assert!(!engine.options.contains_key("EvalFile"));
    }

    #[test]
    fn default_cwd_discovers_pikafish_nnue_alongside_executable() {
        let temp = TempDirectory::new();
        let executable = temp.file("引擎 空格/engine");
        let weights = temp.file("引擎 空格/pikafish.nnue");
        let engine = EngineConfig::new("default", executable);
        assert_eval_file(&engine.resolve().unwrap(), &weights);
    }

    #[test]
    fn explicit_missing_empty_or_directory_eval_file_never_falls_back() {
        let temp = TempDirectory::new();
        let executable = temp.file("engine");
        temp.file("pikafish.nnue");
        temp.dir("directory.nnue");
        for name in ["EvalFile", "evalfile", "EVALFILE", " \teVaLfIlE \t"] {
            for value in ["missing.nnue", "", "directory.nnue"] {
                let mut engine = EngineConfig::new("bad weights", &executable);
                engine.options.insert(name.into(), value.into());
                assert!(engine.resolve().is_err(), "{name:?} = {value:?}");
            }
        }
    }

    #[test]
    fn resolve_rejects_missing_or_directory_executable() {
        let temp = TempDirectory::new();
        assert!(EngineConfig::new("missing", temp.0.join("missing"))
            .resolve()
            .is_err());
        let directory = temp.dir("not an executable");
        let error = EngineConfig::new("directory", directory)
            .resolve()
            .unwrap_err();
        assert!(error.to_string().contains("executable must be a file"));
    }

    #[test]
    fn resolve_rejects_missing_or_file_working_directory() {
        let temp = TempDirectory::new();
        let executable = temp.file("bin/engine");
        let mut engine = EngineConfig::new("cwd", &executable);
        engine.working_dir = Some("missing".into());
        assert!(engine.resolve().is_err());
        engine.working_dir = Some(executable);
        let error = engine.resolve().unwrap_err();
        assert!(error
            .to_string()
            .contains("working directory must be a directory"));
    }

    #[test]
    fn catalog_io_errors_keep_their_sources() {
        let temp = TempDirectory::new();
        let error = EngineCatalog::load(temp.0.join("missing.toml")).unwrap_err();
        assert!(matches!(error, ConfigError::Io { .. }));
        assert!(error.source().is_some());
        assert!(error.to_string().contains("missing.toml"));
        let error = EngineCatalog::default().save(&temp.0).unwrap_err();
        assert!(matches!(error, ConfigError::Io { .. }));
        assert!(error.source().is_some());
    }

    #[test]
    fn protocol_windows_path_normalization_preserves_unc_and_device_paths() {
        for (input, expected) in [
            (
                r"\\?\C:\Program Files\象棋\pikafish.nnue",
                r"C:\Program Files\象棋\pikafish.nnue",
            ),
            (
                r"\\?\UNC\server\共享 目录\pikafish.nnue",
                r"\\server\共享 目录\pikafish.nnue",
            ),
            (
                r"\\server\共享 目录\pikafish.nnue",
                r"\\server\共享 目录\pikafish.nnue",
            ),
            (r"D:\普通路径\权重.nnue", r"D:\普通路径\权重.nnue"),
            (
                r"\\?\Volume{example}\weights.nnue",
                r"\\?\Volume{example}\weights.nnue",
            ),
        ] {
            assert_eq!(normalize_windows_protocol_path(input), expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn discovered_eval_file_cannot_inject_via_directory_name() {
        let temp = TempDirectory::new();
        let executable = temp.file("bad\nquit/engine");
        temp.file("bad\nquit/pikafish.nnue");
        assert!(matches!(
            EngineConfig::new("unsafe path", executable).resolve(),
            Err(ConfigError::Invalid(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn discovered_non_utf8_eval_path_is_rejected_without_lossy_conversion() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let temp = TempDirectory::new();
        let directory = PathBuf::from(OsString::from_vec(vec![b'n', 0xff]));
        let executable = temp.file(directory.join("engine"));
        temp.file(directory.join("pikafish.nnue"));
        assert!(matches!(
            EngineConfig::new("non UTF-8 path", executable).resolve(),
            Err(ConfigError::Invalid(_))
        ));
    }
}
