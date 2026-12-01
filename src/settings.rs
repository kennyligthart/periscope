//! The list of added programs and the window size, kept in `periscope.json` next to the
//! executable.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::Program;

const FILE_NAME: &str = "periscope.json";

/// The window's size in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct File {
    programs: Vec<Program>,
    /// Absent until the window is first closed, and in files from before sizes were saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window: Option<WindowSize>,
}

pub struct Settings {
    path: PathBuf,
    /// What is on disk: only replaced after a successful save.
    file: File,
    /// Set when an existing file could not be read; saving is then refused so the
    /// user's file is never replaced by an empty or partial list.
    load_error: Option<String>,
}

/// Where the settings of the executable at `exe` live: `periscope.json` in the same folder.
pub fn path_beside(exe: &Path) -> PathBuf {
    exe.parent().unwrap_or(Path::new("")).join(FILE_NAME)
}

impl Settings {
    /// A missing file is an empty list; an unreadable one is reported by `load_error`.
    pub fn open(path: PathBuf) -> Self {
        let parsed = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<File>(&text).map_err(|e| e.to_string()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(File::default()),
            Err(e) => Err(e.to_string()),
        };
        match parsed {
            Ok(file) => Settings {
                path,
                file,
                load_error: None,
            },
            Err(e) => Settings {
                load_error: Some(format!(
                    "Could not read {FILE_NAME}: {e}. Changes are not saved. Fix or delete the file, then restart Periscope."
                )),
                path,
                file: File::default(),
            },
        }
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn programs(&self) -> &[Program] {
        &self.file.programs
    }

    pub fn window(&self) -> Option<WindowSize> {
        self.file.window
    }

    /// Applies `edit` to the program list and saves when it reports a change. A failed save
    /// keeps the previous list, so the window never shows a change that is not on disk.
    pub fn update(&mut self, edit: impl FnOnce(&mut Vec<Program>) -> bool) -> Result<bool, String> {
        self.transact(|file| edit(&mut file.programs))
    }

    pub fn set_window_size(&mut self, size: WindowSize) -> Result<(), String> {
        if self.file.window == Some(size) {
            return Ok(());
        }
        self.transact(|file| {
            file.window = Some(size);
            true
        })
        .map(drop)
    }

    /// Applies `edit` to a copy of the file and saves it when `edit` reports a change. Only a
    /// saved copy replaces `self.file`.
    fn transact(&mut self, edit: impl FnOnce(&mut File) -> bool) -> Result<bool, String> {
        let mut file = self.file.clone();
        if !edit(&mut file) {
            return Ok(false);
        }
        self.save(&file)?;
        self.file = file;
        Ok(true)
    }

    /// Writes a temporary file in the same folder, then renames it over the target, so a
    /// failed write never leaves a truncated settings file.
    fn save(&self, file: &File) -> Result<(), String> {
        if let Some(e) = &self.load_error {
            return Err(e.clone());
        }
        let text = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        let saved = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &self.path));
        if saved.is_err() {
            // A read-only target lets the write succeed and the rename fail; leave no stray copy.
            let _ = std::fs::remove_file(&tmp);
        }
        saved.map_err(|e| format!("Could not save {FILE_NAME}: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Target;

    /// A fresh folder under the system temp directory, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("periscope-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join(FILE_NAME)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn program(name: &str, exe: &str) -> Program {
        Program {
            name: name.into(),
            target: Target::Exe(exe.into()),
        }
    }

    const SIZE: WindowSize = WindowSize {
        width: 500,
        height: 700,
    };

    /// A folder in the temporary file's place makes every later save fail.
    fn block_saves(dir: &TempDir) {
        std::fs::create_dir(dir.file().with_extension("json.tmp")).unwrap();
    }

    /// Replaces the whole list through `update`.
    fn set(settings: &mut Settings, programs: Vec<Program>) -> Result<bool, String> {
        settings.update(|list| {
            *list = programs;
            true
        })
    }

    #[test]
    fn round_trip_keeps_programs() {
        let dir = TempDir::new("round-trip");
        let mut settings = Settings::open(dir.file());
        let programs = vec![
            Program {
                name: "Bazarr".into(),
                target: Target::Service("Bazarr".into()),
            },
            program("Radarr", "radarr.console.exe"),
        ];
        assert_eq!(set(&mut settings, programs), Ok(true));

        let text = std::fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains(r#""service": "Bazarr""#), "{text}");
        assert!(text.contains(r#""exe": "radarr.console.exe""#), "{text}");
        assert!(!text.contains("window"), "{text}");

        let reopened = Settings::open(dir.file());
        assert_eq!(reopened.programs(), settings.programs());
        assert!(reopened.load_error().is_none());
    }

    #[test]
    fn saving_replaces_an_existing_file() {
        let dir = TempDir::new("replace");
        let mut settings = Settings::open(dir.file());
        assert_eq!(
            set(&mut settings, vec![program("Old", "old.exe")]),
            Ok(true)
        );
        assert_eq!(
            set(&mut settings, vec![program("New", "new.exe")]),
            Ok(true)
        );

        let reopened = Settings::open(dir.file());
        assert_eq!(reopened.programs(), [program("New", "new.exe")]);
    }

    #[test]
    fn failed_save_keeps_the_previous_list() {
        let dir = TempDir::new("failed-save");
        let mut settings = Settings::open(dir.file());
        assert_eq!(
            set(&mut settings, vec![program("Kept", "kept.exe")]),
            Ok(true)
        );
        block_saves(&dir);

        let result = settings.update(|list| {
            list.push(program("Added", "added.exe"));
            true
        });
        assert!(result.is_err());
        assert_eq!(settings.programs(), [program("Kept", "kept.exe")]);
    }

    #[test]
    fn moved_order_survives_reopen() {
        let dir = TempDir::new("move");
        let mut settings = Settings::open(dir.file());
        let (a, b) = (program("A", "a.exe"), program("B", "b.exe"));
        assert_eq!(set(&mut settings, vec![a.clone(), b.clone()]), Ok(true));
        assert_eq!(
            settings.update(|list| crate::model::move_one(list, 0, false)),
            Ok(true)
        );

        let reopened = Settings::open(dir.file());
        assert_eq!(reopened.programs(), [b, a]);
    }

    #[test]
    fn missing_file_is_empty_list() {
        let dir = TempDir::new("missing");
        let settings = Settings::open(dir.file());
        assert!(settings.programs().is_empty());
        assert!(settings.load_error().is_none());
    }

    #[test]
    fn unparsable_file_is_never_overwritten() {
        let dir = TempDir::new("broken");
        std::fs::write(dir.file(), "{ not json").unwrap();
        let mut settings = Settings::open(dir.file());
        assert!(settings.load_error().is_some());

        assert!(settings.set_window_size(SIZE).is_err());
        assert_eq!(settings.window(), None);
        assert!(set(&mut settings, vec![program("X", "x.exe")]).is_err());
        assert!(settings.programs().is_empty());
        assert_eq!(std::fs::read_to_string(dir.file()).unwrap(), "{ not json");
    }

    #[test]
    fn file_without_size_loads_its_programs() {
        let dir = TempDir::new("no-size");
        let text = r#"{ "programs": [{ "name": "A", "exe": "a.exe" }] }"#;
        std::fs::write(dir.file(), text).unwrap();

        let settings = Settings::open(dir.file());
        assert_eq!(settings.load_error(), None);
        assert_eq!(settings.programs(), [program("A", "a.exe")]);
        assert_eq!(settings.window(), None);
    }

    #[test]
    fn size_and_program_saves_keep_each_other() {
        let dir = TempDir::new("size-and-programs");
        let mut settings = Settings::open(dir.file());
        assert_eq!(set(&mut settings, vec![program("A", "a.exe")]), Ok(true));
        assert_eq!(settings.set_window_size(SIZE), Ok(()));
        let reopened = Settings::open(dir.file());
        assert_eq!(reopened.programs(), [program("A", "a.exe")]);
        assert_eq!(reopened.window(), Some(SIZE));

        assert_eq!(set(&mut settings, vec![program("B", "b.exe")]), Ok(true));
        let reopened = Settings::open(dir.file());
        assert_eq!(reopened.programs(), [program("B", "b.exe")]);
        assert_eq!(reopened.window(), Some(SIZE));
    }

    #[test]
    fn failed_size_save_keeps_the_previous_size() {
        let dir = TempDir::new("failed-size");
        let mut settings = Settings::open(dir.file());
        assert_eq!(set(&mut settings, vec![program("A", "a.exe")]), Ok(true));
        assert_eq!(settings.set_window_size(SIZE), Ok(()));
        block_saves(&dir);

        let bigger = WindowSize {
            width: 800,
            height: 900,
        };
        assert!(settings.set_window_size(bigger).is_err());
        assert_eq!(settings.window(), Some(SIZE));
        assert_eq!(settings.programs(), [program("A", "a.exe")]);
        let reopened = Settings::open(dir.file());
        assert_eq!(reopened.window(), Some(SIZE));
        assert_eq!(reopened.programs(), [program("A", "a.exe")]);
    }

    #[test]
    // Clearing the read-only flag again lets TempDir remove the folder.
    #[allow(clippy::permissions_set_readonly_false)]
    fn failed_save_leaves_no_temporary_file() {
        let dir = TempDir::new("read-only");
        let mut settings = Settings::open(dir.file());
        assert_eq!(set(&mut settings, vec![program("A", "a.exe")]), Ok(true));
        let mut permissions = std::fs::metadata(dir.file()).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(dir.file(), permissions.clone()).unwrap();
        let before = std::fs::read(dir.file()).unwrap();

        let result = settings.set_window_size(SIZE);
        let leftover = dir.file().with_extension("json.tmp").exists();
        permissions.set_readonly(false);
        std::fs::set_permissions(dir.file(), permissions).unwrap();

        assert!(result.is_err());
        assert!(!leftover);
        assert_eq!(std::fs::read(dir.file()).unwrap(), before);
    }

    #[test]
    fn unchanged_size_is_not_saved_again() {
        let dir = TempDir::new("same-size");
        let mut settings = Settings::open(dir.file());
        assert_eq!(settings.set_window_size(SIZE), Ok(()));
        block_saves(&dir);

        assert_eq!(settings.set_window_size(SIZE), Ok(()));
    }
}
