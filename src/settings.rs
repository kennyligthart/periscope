//! The list of added programs, kept in `periscope.json` next to the executable.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::Program;

const FILE_NAME: &str = "periscope.json";

#[derive(Default, Serialize, Deserialize)]
struct File {
    programs: Vec<Program>,
}

pub struct Settings {
    path: PathBuf,
    pub programs: Vec<Program>,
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
                programs: file.programs,
                load_error: None,
            },
            Err(e) => Settings {
                load_error: Some(format!(
                    "Could not read {FILE_NAME}: {e}. Changes are not saved. Fix or delete the file, then restart Periscope."
                )),
                path,
                programs: Vec::new(),
            },
        }
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// Applies `edit` to the program list and saves when it reports a change. A failed save
    /// puts the previous list back, so the window never shows a change that is not on disk.
    pub fn update(&mut self, edit: impl FnOnce(&mut Vec<Program>) -> bool) -> Result<bool, String> {
        let before = self.programs.clone();
        if !edit(&mut self.programs) {
            return Ok(false);
        }
        if let Err(e) = self.save() {
            self.programs = before;
            return Err(e);
        }
        Ok(true)
    }

    /// Writes a temporary file in the same folder, then renames it over the target, so a
    /// failed write never leaves a truncated settings file.
    fn save(&self) -> Result<(), String> {
        if let Some(e) = &self.load_error {
            return Err(e.clone());
        }
        let file = File {
            programs: self.programs.clone(),
        };
        let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text)
            .and_then(|()| std::fs::rename(&tmp, &self.path))
            .map_err(|e| format!("Could not save {FILE_NAME}: {e}"))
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

        let reopened = Settings::open(dir.file());
        assert_eq!(reopened.programs, settings.programs);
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
        assert_eq!(reopened.programs, vec![program("New", "new.exe")]);
    }

    #[test]
    fn failed_save_keeps_the_previous_list() {
        let dir = TempDir::new("failed-save");
        let mut settings = Settings::open(dir.file());
        settings.programs = vec![program("Kept", "kept.exe")];
        // A folder in the file's place makes the save fail.
        std::fs::create_dir(dir.file()).unwrap();

        let result = settings.update(|list| {
            list.push(program("Added", "added.exe"));
            true
        });
        assert!(result.is_err());
        assert_eq!(settings.programs, vec![program("Kept", "kept.exe")]);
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
        assert_eq!(reopened.programs, vec![b, a]);
    }

    #[test]
    fn missing_file_is_empty_list() {
        let dir = TempDir::new("missing");
        let settings = Settings::open(dir.file());
        assert!(settings.programs.is_empty());
        assert!(settings.load_error().is_none());
    }

    #[test]
    fn unparsable_file_is_never_overwritten() {
        let dir = TempDir::new("broken");
        std::fs::write(dir.file(), "{ not json").unwrap();
        let mut settings = Settings::open(dir.file());
        assert!(settings.load_error().is_some());

        assert!(set(&mut settings, vec![program("X", "x.exe")]).is_err());
        assert!(settings.programs.is_empty());
        assert_eq!(std::fs::read_to_string(dir.file()).unwrap(), "{ not json");
    }
}
