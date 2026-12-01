// Release builds are a GUI app with no console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod model;
mod settings;
mod win;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, Model, ModelRc, PlatformError, VecModel};

use model::{Candidate, Program, Snapshot, Target};
use settings::{Settings, WindowSize};

slint::include_modules!();

const REFRESH: Duration = Duration::from_secs(3);

/// Everything the UI shows, derived again on each change. Shared with the refresh thread's
/// posted closures, which run on the UI thread like every callback.
struct State {
    settings: Settings,
    snapshot: Snapshot,
    filter: String,
    /// The Add page rows as last shown, so a clicked index maps to the right candidate.
    shown: Vec<Candidate>,
    /// Why the settings file could not be read or saved; empty when all is well.
    settings_error: String,
    /// Why the last process or service read failed; empty once a read succeeds.
    inventory_error: String,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn main() -> Result<(), PlatformError> {
    let exe = std::env::current_exe().map_err(|e| PlatformError::Other(e.to_string()))?;
    // Canonical, so a launch through a junction or short name still finds the running instance.
    // Some network shares refuse to resolve; the plain exe path still names the right folder.
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let path = settings::path_beside(&exe);
    let claim = win::claim_instance(&instance_name(&path));
    let Some(wakeup) = claim.map_err(|e| PlatformError::Other(e.to_string()))? else {
        return Ok(()); // the running instance shows its window instead
    };

    let settings = Settings::open(path);
    let saved_size = settings.window();
    let mut state = State {
        settings_error: settings.load_error().unwrap_or_default().to_string(),
        settings,
        snapshot: Snapshot::default(),
        filter: String::new(),
        shown: Vec::new(),
        inventory_error: String::new(),
    };
    apply_snapshot(&mut state, read_snapshot());
    let state: Shared = Arc::new(Mutex::new(state));

    let ui = AppWindow::new()?;
    // Set before show(), so the window opens at this size instead of its preferred size.
    if let Some(size) = saved_size {
        let size = slint::LogicalSize::new(size.width as f32, size.height as f32);
        ui.window().set_size(size);
    }
    let tray = Tray::new()?;
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.set_programs(ModelRc::new(VecModel::<ProgramRow>::default()));
    ui.set_candidates(ModelRc::new(VecModel::<CandidateRow>::default()));
    wire_window(&ui, &state);
    wire_tray(&tray, &ui, &state);
    render(&ui, &mut lock(&state));
    start_refresh(ui.as_weak(), state.clone());
    restore_on_launch(wakeup, ui.as_weak());

    ui.show()?;
    // Closing the window only hides it; the visible tray icon keeps the loop running until Exit.
    slint::run_event_loop_until_quit()
}

/// One instance per settings file, so only one process ever writes it: copies in one folder
/// share it whatever their exe names, and copies in other folders run side by side. Paths are
/// case-insensitive on Windows.
fn instance_name(settings_path: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    settings_path
        .to_string_lossy()
        .to_lowercase()
        .hash(&mut hasher);
    format!("Local\\Periscope-{:016x}", hasher.finish())
}

fn wire_window(ui: &AppWindow, state: &Shared) {
    on_change(ui, state, AppWindow::on_add_candidate, |st, i: i32| {
        let candidate = usize::try_from(i)
            .ok()
            .and_then(|i| st.shown.get(i))
            .cloned();
        if let Some(c) = candidate {
            edit_programs(st, |programs| model::add(programs, &c));
        }
    });
    on_change(ui, state, AppWindow::on_remove_program, |st, i: i32| {
        if let Ok(i) = usize::try_from(i) {
            edit_programs(st, |programs| model::remove(programs, i));
        }
    });
    let on_move = |ui: &AppWindow, f: Box<dyn Fn((i32, bool))>| {
        ui.on_move_program(move |i, up| f((i, up)));
    };
    on_change(ui, state, on_move, |st, (i, up): (i32, bool)| {
        if let Ok(i) = usize::try_from(i) {
            edit_programs(st, |programs| model::move_one(programs, i, up));
        }
    });
    on_change(
        ui,
        state,
        AppWindow::on_filter_changed,
        |st, text: slint::SharedString| st.filter = text.into(),
    );

    let (weak, shared) = (ui.as_weak(), state.clone());
    ui.on_rename_program(move |i, name| {
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        let mut st = lock(&shared);
        let renamed = usize::try_from(i)
            .is_ok_and(|i| edit_programs(&mut st, |programs| model::rename(programs, i, &name)));
        render(&ui, &mut st);
        renamed
    });

    ui.on_open_url(|url| {
        // A failure to start the browser leaves nothing to undo, so it is ignored.
        let _ = open::that_detached(url.as_str());
    });

    let (weak, shared) = (ui.as_weak(), state.clone());
    ui.on_hide_to_tray(move || {
        if let Some(ui) = weak.upgrade() {
            remember_size(&ui, &shared);
            let _ = ui.hide();
        }
    });

    let (weak, shared) = (ui.as_weak(), state.clone());
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() {
            remember_size(&ui, &shared);
        }
        slint::CloseRequestResponse::HideWindow
    });
}

/// Saves the window's size for the next start. A maximized window keeps the last saved size.
/// A failed save is ignored: it must not get in the way of hiding or exiting.
fn remember_size(ui: &AppWindow, state: &Shared) {
    let window = ui.window();
    if window.is_maximized() {
        return;
    }
    let size = window.size().to_logical(window.scale_factor());
    let size = WindowSize {
        width: size.width.round() as u32,
        height: size.height.round() as u32,
    };
    let _ = lock(state).settings.set_window_size(size);
}

/// Registers a callback that edits the state and redraws.
fn on_change<A: 'static>(
    ui: &AppWindow,
    state: &Shared,
    register: impl FnOnce(&AppWindow, Box<dyn Fn(A)>),
    edit: impl Fn(&mut State, A) + 'static,
) {
    let (weak, shared) = (ui.as_weak(), state.clone());
    register(
        ui,
        Box::new(move |arg| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = lock(&shared);
            edit(&mut st, arg);
            render(&ui, &mut st);
        }),
    );
}

/// Changes and saves the program list. Returns true only when the change is saved; a failed
/// save leaves the list as it was and shows why.
fn edit_programs(st: &mut State, edit: impl FnOnce(&mut Vec<Program>) -> bool) -> bool {
    match st.settings.update(edit) {
        Ok(changed) => {
            if changed {
                st.settings_error.clear();
            }
            changed
        }
        Err(e) => {
            st.settings_error = e;
            false
        }
    }
}

fn wire_tray(tray: &Tray, ui: &AppWindow, state: &Shared) {
    let weak = ui.as_weak();
    tray.on_open_window(move || {
        if let Some(ui) = weak.upgrade() {
            restore(&ui, None);
        }
    });
    let weak = ui.as_weak();
    tray.on_about(move || {
        if let Some(ui) = weak.upgrade() {
            restore(&ui, Some(Page::About));
        }
    });
    let (weak, shared) = (ui.as_weak(), state.clone());
    tray.on_exit(move || {
        if let Some(ui) = weak.upgrade() {
            remember_size(&ui, &shared);
        }
        let _ = slint::quit_event_loop();
    });
}

fn restore(ui: &AppWindow, page: Option<Page>) {
    if let Some(page) = page {
        ui.set_page(page);
    }
    ui.window().set_minimized(false);
    let _ = ui.show();
    // show() makes the window visible but does not activate it when it is already open behind
    // other windows or the request comes from a second launch.
    if let Ok(handle) = ui.window().window_handle().window_handle()
        && let RawWindowHandle::Win32(win32) = handle.as_raw()
    {
        win::bring_to_front(win32.hwnd.get());
    }
}

/// Shows the window whenever the exe is launched again while this instance runs.
fn restore_on_launch(wakeup: win::Wakeup, weak: slint::Weak<AppWindow>) {
    std::thread::spawn(move || {
        while wakeup.wait() {
            let posted = weak.upgrade_in_event_loop(|ui| restore(&ui, None));
            if posted.is_err() {
                break; // event loop has ended
            }
        }
    });
}

fn read_snapshot() -> Result<Snapshot, String> {
    win::snapshot().map_err(|e| e.to_string())
}

/// Uses a fresh snapshot, or keeps the last one and says why the read failed.
fn apply_snapshot(st: &mut State, result: Result<Snapshot, String>) {
    match result {
        Ok(snapshot) => {
            st.snapshot = snapshot;
            st.inventory_error.clear();
        }
        Err(e) => {
            st.inventory_error =
                format!("Could not read the running programs: {e}. Showing the last known state.");
        }
    }
}

/// Takes a snapshot every few seconds off the UI thread and hands it to the UI thread.
fn start_refresh(weak: slint::Weak<AppWindow>, state: Shared) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(REFRESH);
            let result = read_snapshot();
            let state = state.clone();
            let posted = weak.upgrade_in_event_loop(move |ui| {
                let mut st = lock(&state);
                apply_snapshot(&mut st, result);
                render(&ui, &mut st);
            });
            if posted.is_err() {
                break; // event loop has ended
            }
        }
    });
}

fn render(ui: &AppWindow, st: &mut State) {
    let rows = st
        .settings
        .programs()
        .iter()
        .map(|p| {
            let status = model::status(&st.snapshot, &p.target);
            let (service, key) = match &p.target {
                Target::Service(k) => (true, k),
                Target::Exe(k) => (false, k),
            };
            ProgramRow {
                name: p.name.as_str().into(),
                service,
                key: key.as_str().into(),
                running: status.running,
                port: status.listener.map_or(0, |a| a.port().into()),
                url: status.listener.map(model::url).unwrap_or_default().into(),
            }
        })
        .collect();
    sync(&ui.get_programs(), rows, |r: &ProgramRow| {
        (r.service, r.key.to_lowercase())
    });

    st.shown = model::candidates(&st.snapshot)
        .into_iter()
        .filter(|c| model::matches(c, &st.filter))
        .collect();
    let candidates = st
        .shown
        .iter()
        .map(|c| CandidateRow {
            name: c.name.as_str().into(),
            service: matches!(c.target, Target::Service(_)),
            image: c.image.as_str().into(),
            port: c.port.map_or(0, i32::from),
            added: model::is_added(st.settings.programs(), &c.target),
        })
        .collect();
    // Service display names are unique, and so are image names without .exe.
    sync(&ui.get_candidates(), candidates, |r: &CandidateRow| {
        (r.service, r.name.to_lowercase())
    });

    let errors: Vec<&str> = [st.settings_error.as_str(), st.inventory_error.as_str()]
        .into_iter()
        .filter(|e| !e.is_empty())
        .collect();
    ui.set_error(errors.join("\n").into());
}

/// One edit of a list model, from `steps`.
#[derive(Debug, PartialEq)]
enum Step {
    /// Remove the row at this index.
    Remove(usize),
    /// Insert the new row with this index at the same index.
    Insert(usize),
    /// The row at this index stays; give it the data of the new row with this index.
    Keep(usize),
}

/// Edits that turn rows keyed `old` into rows keyed `new`. When the rows found in both keep
/// their order, as on a refresh, none of them is removed or reinserted, so the list keeps those
/// rows' widgets: an open rename editor, the focused button and the scroll position survive.
/// A reorder can reinsert surviving rows, including some that keep their position. Removals of old rows run from the end, so each index is
/// still valid when its step runs.
fn steps<K: PartialEq>(old: &[K], new: &[K]) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut current = Vec::with_capacity(old.len());
    for (i, key) in old.iter().enumerate().rev() {
        if new.contains(key) {
            current.push(key);
        } else {
            steps.push(Step::Remove(i));
        }
    }
    current.reverse();
    for (i, key) in new.iter().enumerate() {
        if current.get(i) == Some(&key) {
            steps.push(Step::Keep(i));
        } else {
            current.insert(i, key);
            steps.push(Step::Insert(i));
        }
    }
    // Only left over when surviving rows changed order.
    steps.extend((new.len()..current.len()).rev().map(Step::Remove));
    steps
}

/// Updates the model to `rows` one row at a time, matching rows by `key`.
fn sync<T, K>(model: &ModelRc<T>, rows: Vec<T>, key: impl Fn(&T) -> K)
where
    T: Clone + PartialEq + 'static,
    K: PartialEq,
{
    let Some(vec) = model.as_any().downcast_ref::<VecModel<T>>() else {
        return;
    };
    let old: Vec<K> = vec.iter().map(|row| key(&row)).collect();
    let new: Vec<K> = rows.iter().map(&key).collect();
    for step in steps(&old, &new) {
        match step {
            Step::Remove(i) => {
                vec.remove(i);
            }
            Step::Insert(i) => vec.insert(i, rows[i].clone()),
            Step::Keep(i) if vec.row_data(i).as_ref() != Some(&rows[i]) => {
                vec.set_row_data(i, rows[i].clone());
            }
            Step::Keep(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        State {
            settings: Settings::open(std::env::temp_dir().join("periscope-unused.json")),
            snapshot: Snapshot::default(),
            filter: String::new(),
            shown: Vec::new(),
            settings_error: String::new(),
            inventory_error: String::new(),
        }
    }

    fn one_process(image: &str) -> Snapshot {
        Snapshot {
            processes: vec![model::Proc {
                pid: 1,
                ppid: 0,
                image: image.into(),
            }],
            ..Snapshot::default()
        }
    }

    fn shown_image(st: &State) -> Option<&str> {
        st.snapshot.processes.first().map(|p| p.image.as_str())
    }

    #[test]
    fn failed_read_keeps_the_last_snapshot_until_a_read_succeeds() {
        let mut st = state();
        apply_snapshot(&mut st, Ok(one_process("a.exe")));
        apply_snapshot(&mut st, Err("Access is denied.".into()));
        assert_eq!(shown_image(&st), Some("a.exe"));
        assert!(st.inventory_error.contains("Access is denied."));

        apply_snapshot(&mut st, Ok(one_process("b.exe")));
        assert_eq!(shown_image(&st), Some("b.exe"));
        assert!(st.inventory_error.is_empty());
    }

    /// Runs `steps` on a plain list the way `sync` runs them on a model.
    fn apply(old: &[&str], new: &[&str]) -> Vec<String> {
        let mut list: Vec<String> = old.iter().map(|s| s.to_string()).collect();
        for step in steps(old, new) {
            match step {
                Step::Remove(i) => drop(list.remove(i)),
                Step::Insert(i) => list.insert(i, new[i].to_string()),
                Step::Keep(i) => list[i] = new[i].to_string(),
            }
        }
        list
    }

    #[test]
    fn refresh_keeps_surviving_rows_in_place() {
        // "b" exits and "d" starts: a, c and e are never removed or inserted.
        let steps = steps(&["a", "b", "c", "e"], &["a", "c", "d", "e"]);
        let expected = [
            Step::Remove(1),
            Step::Keep(0),
            Step::Keep(1),
            Step::Insert(2),
            Step::Keep(3),
        ];
        assert_eq!(steps, expected);
    }

    #[test]
    fn refresh_steps_produce_the_new_rows() {
        let cases: [(&[&str], &[&str]); 6] = [
            (&[], &["a", "b"]),
            (&["a", "b"], &[]),
            (&["a", "b", "c"], &["x", "b", "y"]),
            (&["b", "a"], &["a", "b"]),
            (&["a", "c"], &["a", "b", "c", "d"]),
            (&["a", "b", "c", "d"], &["a", "c", "b", "d"]),
        ];
        for (old, new) in cases {
            assert_eq!(apply(old, new), new, "from {old:?}");
        }
    }

    fn instance_of(exe: &str) -> String {
        instance_name(&settings::path_beside(Path::new(exe)))
    }

    #[test]
    fn instance_name_depends_on_the_folder_only() {
        let name = instance_of(r"C:\Tools\Periscope\periscope.exe");
        assert_eq!(name, instance_of(r"c:\tools\periscope\Periscope (2).EXE"));
        assert_ne!(name, instance_of(r"D:\Other\Periscope\periscope.exe"));
        assert!(name.starts_with("Local\\Periscope-"));
    }
}
