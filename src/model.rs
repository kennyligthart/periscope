//! Pure logic: turns a system snapshot into picker entries and program status.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use serde::{Deserialize, Serialize};

pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub image: String,
}

pub struct Svc {
    pub name: String,
    pub display: String,
    pub pid: u32,
    /// The service has a process of its own (SERVICE_WIN32_OWN_PROCESS), so its PID identifies it.
    pub own_process: bool,
    pub running: bool,
}

pub struct Listener {
    pub pid: u32,
    /// Bound address and port.
    pub addr: SocketAddr,
}

#[derive(Default)]
pub struct Snapshot {
    pub processes: Vec<Proc>,
    pub services: Vec<Svc>,
    pub listeners: Vec<Listener>,
}

/// What an added program watches. Serialized as `"service": "<key>"` or `"exe": "<image>"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// Windows service key name.
    Service(String),
    /// Lowercased image name, such as `radarr.console.exe`.
    Exe(String),
}

impl Target {
    /// Service keys and image names are case-insensitive on Windows.
    pub fn same(&self, other: &Target) -> bool {
        match (self, other) {
            (Target::Service(a), Target::Service(b)) | (Target::Exe(a), Target::Exe(b)) => {
                a.to_lowercase() == b.to_lowercase()
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Program {
    /// The label the user sees; defaults to the picker name and can be renamed.
    pub name: String,
    #[serde(flatten)]
    pub target: Target,
}

/// One entry in the Add page.
#[derive(Clone)]
pub struct Candidate {
    pub name: String,
    pub target: Target,
    /// Image of the matched process (for a service, its service process).
    pub image: String,
    pub port: Option<u16>,
}

pub struct Status {
    pub running: bool,
    /// The listener to open, picked like the Add page's port.
    pub listener: Option<SocketAddr>,
}

/// Parent to children index over a process list.
struct Tree<'a> {
    children: HashMap<u32, Vec<u32>>,
    images: HashMap<u32, &'a str>,
}

impl<'a> Tree<'a> {
    fn new(processes: &'a [Proc]) -> Self {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        // PID 0 (the idle process) is listed as the parent of System but never starts anything.
        for p in processes.iter().filter(|p| p.ppid != 0) {
            children.entry(p.ppid).or_default().push(p.pid);
        }
        let images = processes
            .iter()
            .map(|p| (p.pid, p.image.as_str()))
            .collect();
        Tree { children, images }
    }

    /// All processes below `roots`, without the roots. The visited set stops the walk on
    /// cycles, which stale parent PIDs (reused by newer processes) can create.
    fn descendants(&self, roots: &[u32]) -> HashSet<u32> {
        let mut seen: HashSet<u32> = roots.iter().copied().collect();
        let mut stack = roots.to_vec();
        let mut found = HashSet::new();
        while let Some(pid) = stack.pop() {
            for &child in self.children.get(&pid).into_iter().flatten() {
                if seen.insert(child) {
                    found.insert(child);
                    stack.push(child);
                }
            }
        }
        found
    }

    fn image(&self, pid: u32) -> String {
        self.images
            .get(&pid)
            .copied()
            .unwrap_or_default()
            .to_string()
    }
}

fn lowest_listener(listeners: &[Listener], pids: &HashSet<u32>) -> Option<SocketAddr> {
    listeners
        .iter()
        .filter(|l| pids.contains(&l.pid))
        .map(|l| l.addr)
        .min_by_key(SocketAddr::port)
}

/// Lowest port the matched processes listen on themselves, else the lowest among their
/// descendants (Bazarr's port belongs to a python grandchild of the service process).
/// Descendants in `skip` do not count.
fn listener_for(
    snap: &Snapshot,
    tree: &Tree,
    roots: &[u32],
    skip: &HashSet<u32>,
) -> Option<SocketAddr> {
    let own: HashSet<u32> = roots.iter().copied().collect();
    lowest_listener(&snap.listeners, &own).or_else(|| {
        let mut below = tree.descendants(roots);
        below.retain(|pid| !skip.contains(pid));
        lowest_listener(&snap.listeners, &below)
    })
}

/// The web address for a listener. An IPv6 wildcard or loopback bind answers on [::1] whether
/// or not the socket also takes IPv4; an IPv4 wildcard answers on 127.0.0.1; any other address,
/// including another 127.x address, answers only on itself.
pub fn url(addr: SocketAddr) -> String {
    let host: IpAddr = match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() || ip.is_loopback() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    format!("http://{}", SocketAddr::new(host, addr.port()))
}

/// Running own-process services, which the Add page lists by service name.
fn running_services(snap: &Snapshot) -> impl Iterator<Item = &Svc> {
    snap.services
        .iter()
        .filter(|s| s.running && s.own_process && s.pid != 0)
}

/// PIDs that belong to a listed service: its process and all descendants. Picker entries and
/// status for an exe name both leave these out, so a python.exe row never shows Bazarr.
fn service_pids(snap: &Snapshot, tree: &Tree) -> HashSet<u32> {
    let mut covered = HashSet::new();
    for svc in running_services(snap) {
        covered.insert(svc.pid);
        covered.extend(tree.descendants(&[svc.pid]));
    }
    covered
}

/// Processes outside service trees, grouped by lowercased image name. Exe entries on the Add
/// page and saved exe rows both match through this, and their ports skip `covered` too, so
/// neither shows a service's process or port (services.exe never shows Bazarr's 6767).
fn by_image<'a>(
    snap: &'a Snapshot,
    covered: &HashSet<u32>,
) -> BTreeMap<String, (&'a str, Vec<u32>)> {
    let mut groups: BTreeMap<String, (&str, Vec<u32>)> = BTreeMap::new();
    for p in snap.processes.iter().filter(|p| !covered.contains(&p.pid)) {
        let entry = groups
            .entry(p.image.to_lowercase())
            .or_insert((&p.image, Vec::new()));
        entry.1.push(p.pid);
    }
    groups
}

fn strip_exe(image: &str) -> &str {
    let cut = image.len().saturating_sub(4);
    match image.get(cut..) {
        Some(ext) if cut > 0 && ext.eq_ignore_ascii_case(".exe") => &image[..cut],
        _ => image,
    }
}

/// Picker entries for everything running: one per running own-process service (covering its
/// process tree) and one per distinct image name among the remaining processes. Alphabetical.
pub fn candidates(snap: &Snapshot) -> Vec<Candidate> {
    let tree = Tree::new(&snap.processes);
    let mut out: Vec<Candidate> = running_services(snap)
        .map(|svc| Candidate {
            name: svc.display.clone(),
            target: Target::Service(svc.name.clone()),
            image: tree.image(svc.pid),
            port: port(listener_for(snap, &tree, &[svc.pid], &HashSet::new())),
        })
        .collect();

    let covered = service_pids(snap, &tree);
    for (key, (image, pids)) in by_image(snap, &covered) {
        out.push(Candidate {
            name: strip_exe(image).to_string(),
            target: Target::Exe(key),
            image: image.to_string(),
            port: port(listener_for(snap, &tree, &pids, &covered)),
        });
    }

    out.sort_by_key(|c| c.name.to_lowercase());
    out
}

fn port(listener: Option<SocketAddr>) -> Option<u16> {
    listener.map(|a| a.port())
}

/// Whether `target` is running now, and the listener to open for it. An exe name matches the
/// same processes as its Add page entry.
pub fn status(snap: &Snapshot, target: &Target) -> Status {
    let tree = Tree::new(&snap.processes);
    let (roots, skip): (Vec<u32>, HashSet<u32>) = match target {
        Target::Service(key) => {
            let svc = snap
                .services
                .iter()
                .find(|s| s.running && s.name.eq_ignore_ascii_case(key));
            (svc.map(|s| vec![s.pid]).unwrap_or_default(), HashSet::new())
        }
        Target::Exe(image) => {
            let covered = service_pids(snap, &tree);
            let pids = by_image(snap, &covered)
                .remove(&image.to_lowercase())
                .map(|(_, pids)| pids)
                .unwrap_or_default();
            (pids, covered)
        }
    };
    Status {
        running: !roots.is_empty(),
        listener: listener_for(snap, &tree, &roots, &skip),
    }
}

/// Case-insensitive search over name, image and port.
pub fn matches(candidate: &Candidate, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty()
        || candidate.name.to_lowercase().contains(&q)
        || candidate.image.to_lowercase().contains(&q)
        || candidate.port.is_some_and(|p| p.to_string().contains(&q))
}

pub fn is_added(programs: &[Program], target: &Target) -> bool {
    programs.iter().any(|p| p.target.same(target))
}

/// Adds the candidate under its picker name. Returns false when it is already in the list.
pub fn add(programs: &mut Vec<Program>, candidate: &Candidate) -> bool {
    if is_added(programs, &candidate.target) {
        return false;
    }
    programs.push(Program {
        name: candidate.name.clone(),
        target: candidate.target.clone(),
    });
    true
}

/// Renames the program at `index`. Returns false for an empty name or a missing index.
pub fn rename(programs: &mut [Program], index: usize, name: &str) -> bool {
    let name = name.trim();
    match programs.get_mut(index) {
        Some(p) if !name.is_empty() => {
            p.name = name.to_string();
            true
        }
        _ => false,
    }
}

/// Removes the program at `index`. Returns false for a missing index.
pub fn remove(programs: &mut Vec<Program>, index: usize) -> bool {
    if index < programs.len() {
        programs.remove(index);
        true
    } else {
        false
    }
}

/// Swaps the program at `index` with its neighbor above (`up`) or below. Returns false when
/// there is no neighbor in that direction or the index is missing.
pub fn move_one(programs: &mut [Program], index: usize, up: bool) -> bool {
    let other = if up {
        index.checked_sub(1)
    } else {
        index.checked_add(1)
    };
    match other {
        Some(other) if index < programs.len() && other < programs.len() => {
            programs.swap(index, other);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, ppid: u32, image: &str) -> Proc {
        Proc {
            pid,
            ppid,
            image: image.to_string(),
        }
    }

    fn svc(name: &str, display: &str, pid: u32, own_process: bool, running: bool) -> Svc {
        Svc {
            name: name.into(),
            display: display.into(),
            pid,
            own_process,
            running,
        }
    }

    fn listen(pid: u32, port: u16) -> Listener {
        listen_on(pid, &format!("127.0.0.1:{port}"))
    }

    fn listen_on(pid: u32, addr: &str) -> Listener {
        Listener {
            pid,
            addr: addr.parse().unwrap(),
        }
    }

    fn running_on(snap: &Snapshot, target: &Target) -> (bool, Option<u16>) {
        let s = status(snap, target);
        (s.running, port(s.listener))
    }

    /// Mirrors the measured layout on the user's PC.
    fn pc() -> Snapshot {
        Snapshot {
            processes: vec![
                proc(4, 0, "System"),
                proc(700, 4, "services.exe"),
                proc(1200, 700, "svchost.exe"),
                // Bazarr: nssm service > python > python, plus conhost under nssm.
                proc(2000, 700, "nssm.exe"),
                proc(2001, 2000, "python.exe"),
                proc(2002, 2001, "python.exe"),
                proc(2003, 2000, "conhost.exe"),
                // SABnzbd service.
                proc(3000, 700, "SABnzbd.exe"),
                // Task Scheduler children.
                proc(4000, 1200, "Plex Media Server.exe"),
                proc(4001, 4000, "Plex Tuner Service.exe"),
                proc(5000, 1200, "Radarr.Console.exe"),
                proc(6000, 1200, "Sonarr.Console.exe"),
            ],
            services: vec![
                svc("Bazarr", "Bazarr", 2000, true, true),
                svc("SABnzbd", "SABnzbd Binary Newsreader", 3000, true, true),
                // Task Scheduler is a shared svchost service (type 0x30 masks to 0x20).
                svc("Schedule", "Task Scheduler", 1200, false, true),
                svc("Stopped", "Stopped Service", 0, true, false),
            ],
            listeners: vec![
                listen(2002, 6767),
                listen(3000, 8080),
                listen(4000, 32401),
                listen_on(4000, "[::]:32400"),
                // A child with a lower port must not win over Plex's own.
                listen(4001, 32300),
                listen(5000, 7878),
                listen(6000, 8989),
            ],
        }
    }

    fn find<'a>(list: &'a [Candidate], name: &str) -> Option<&'a Candidate> {
        list.iter().find(|c| c.name == name)
    }

    #[test]
    fn bazarr_service_tree_is_one_entry_with_grandchild_port() {
        let list = candidates(&pc());
        let bazarr = find(&list, "Bazarr").expect("Bazarr entry");
        assert_eq!(bazarr.target, Target::Service("Bazarr".into()));
        assert_eq!(bazarr.port, Some(6767));
        assert!(find(&list, "python").is_none());
        assert!(find(&list, "conhost").is_none());
        assert!(find(&list, "nssm").is_none());
    }

    #[test]
    fn task_scheduler_children_show_their_image_names() {
        let list = candidates(&pc());
        assert!(find(&list, "Task Scheduler").is_none());
        let radarr = find(&list, "Radarr.Console").expect("Radarr entry");
        assert_eq!(radarr.target, Target::Exe("radarr.console.exe".into()));
        assert_eq!(radarr.port, Some(7878));
        assert_eq!(
            find(&list, "Sonarr.Console").and_then(|c| c.port),
            Some(8989)
        );
    }

    #[test]
    fn sabnzbd_uses_service_display_name_and_port() {
        let list = candidates(&pc());
        let sab = find(&list, "SABnzbd Binary Newsreader").expect("SABnzbd entry");
        assert_eq!(sab.target, Target::Service("SABnzbd".into()));
        assert_eq!(sab.port, Some(8080));
        assert!(find(&list, "SABnzbd").is_none());
    }

    #[test]
    fn plex_picks_its_own_lowest_port() {
        let list = candidates(&pc());
        let plex = find(&list, "Plex Media Server").expect("Plex entry");
        assert_eq!(plex.port, Some(32400));
    }

    #[test]
    fn duplicate_images_collapse_case_insensitively() {
        let mut snap = pc();
        snap.processes.push(proc(9000, 1, "Notepad.exe"));
        snap.processes.push(proc(9001, 1, "notepad.EXE"));
        let list = candidates(&snap);
        let notepads: Vec<_> = list
            .iter()
            .filter(|c| c.target == Target::Exe("notepad.exe".into()))
            .collect();
        assert_eq!(notepads.len(), 1);
    }

    #[test]
    fn candidates_are_alphabetical() {
        let names: Vec<String> = candidates(&pc())
            .into_iter()
            .map(|c| c.name.to_lowercase())
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    #[test]
    fn service_status_follows_running_state() {
        let mut snap = pc();
        let bazarr = Target::Service("bazarr".into());
        assert_eq!(running_on(&snap, &bazarr), (true, Some(6767)));

        snap.services[0].running = false; // stopped or paused both report not running
        assert_eq!(running_on(&snap, &bazarr), (false, None));

        assert!(!status(&snap, &Target::Service("Missing".into())).running);
    }

    #[test]
    fn exe_status_is_case_insensitive() {
        let mut snap = pc();
        let radarr = Target::Exe("Radarr.Console.EXE".into());
        assert_eq!(running_on(&snap, &radarr), (true, Some(7878)));

        snap.processes.retain(|p| p.pid != 5000);
        assert_eq!(running_on(&snap, &radarr), (false, None));
    }

    #[test]
    fn exe_status_leaves_out_service_processes_like_the_picker() {
        let mut snap = pc();
        let python = Target::Exe("python.exe".into());
        // Only Bazarr's python processes run: no python entry, and a saved python row is down.
        assert!(find(&candidates(&snap), "python").is_none());
        assert_eq!(running_on(&snap, &python), (false, None));

        snap.processes.push(proc(9000, 1, "python.exe"));
        assert_eq!(find(&candidates(&snap), "python").unwrap().port, None);
        assert_eq!(running_on(&snap, &python), (true, None));
    }

    #[test]
    fn exe_entries_do_not_take_ports_from_service_trees() {
        let snap = pc();
        let services = Target::Exe("services.exe".into());
        // Bazarr's 6767 and SABnzbd's 8080 sit below services.exe; Radarr's 7878 is the lowest
        // port outside the service trees.
        let picked = find(&candidates(&snap), "services").and_then(|c| c.port);
        assert_eq!(picked, Some(7878));
        assert_eq!(running_on(&snap, &services), (true, Some(7878)));
    }

    #[test]
    fn open_url_uses_a_host_the_listener_answers_on() {
        let url_of = |addr: &str| url(addr.parse().unwrap());
        assert_eq!(url_of("0.0.0.0:8080"), "http://127.0.0.1:8080");
        assert_eq!(url_of("127.0.0.1:6767"), "http://127.0.0.1:6767");
        assert_eq!(url_of("127.0.0.2:80"), "http://127.0.0.2:80");
        assert_eq!(url_of("[::]:32400"), "http://[::1]:32400");
        assert_eq!(url_of("[::1]:9000"), "http://[::1]:9000");
        assert_eq!(url_of("192.168.1.5:8096"), "http://192.168.1.5:8096");
        assert_eq!(url_of("[fe80::1]:8096"), "http://[fe80::1]:8096");
    }

    #[test]
    fn status_opens_the_listener_the_port_came_from() {
        let snap = pc();
        let plex = status(&snap, &Target::Exe("plex media server.exe".into()));
        assert_eq!(
            plex.listener.map(url).as_deref(),
            Some("http://[::1]:32400")
        );

        let mut snap = pc();
        snap.listeners = vec![listen_on(5000, "192.168.1.5:7878")];
        let radarr = status(&snap, &Target::Exe("radarr.console.exe".into()));
        assert_eq!(
            radarr.listener.map(url).as_deref(),
            Some("http://192.168.1.5:7878")
        );
    }

    #[test]
    fn filter_matches_name_image_and_port() {
        let list = candidates(&pc());
        let bazarr = find(&list, "Bazarr").unwrap();
        assert!(matches(bazarr, "BAZ"));
        assert!(matches(bazarr, "nssm"));
        assert!(matches(bazarr, "676"));
        assert!(matches(bazarr, ""));
        assert!(!matches(bazarr, "radarr"));
    }

    #[test]
    fn idle_process_does_not_inherit_system_ports() {
        let mut snap = pc();
        snap.processes.push(proc(0, 0, "[System Process]"));
        snap.listeners.push(listen(4, 139));
        let list = candidates(&snap);
        assert_eq!(find(&list, "[System Process]").map(|c| c.port), Some(None));
        assert_eq!(find(&list, "System").and_then(|c| c.port), Some(139));
    }

    #[test]
    fn descendant_walk_stops_on_parent_cycle() {
        let snap = Snapshot {
            processes: vec![
                proc(10, 11, "a.exe"),
                proc(11, 10, "b.exe"),
                proc(12, 12, "c.exe"),
            ],
            services: vec![svc("A", "A service", 10, true, true)],
            listeners: vec![listen(11, 1234)],
        };
        // Run on a thread so a walk that never ends fails the assertion instead of hanging.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(candidates(&snap)));
        let list = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert!(list.is_ok(), "descendant walk did not terminate");
        let list = list.unwrap();
        assert_eq!(find(&list, "A service").and_then(|c| c.port), Some(1234));
        assert!(find(&list, "c").is_some());
    }

    #[test]
    fn rename_and_remove_edit_the_list() {
        let list = candidates(&pc());
        let mut programs = Vec::new();
        assert!(add(&mut programs, find(&list, "Bazarr").unwrap()));
        assert!(add(&mut programs, find(&list, "Radarr.Console").unwrap()));
        assert!(!add(&mut programs, find(&list, "Bazarr").unwrap()));
        assert!(is_added(&programs, &Target::Service("BAZARR".into())));

        assert!(rename(&mut programs, 1, "  Radarr "));
        assert_eq!(programs[1].name, "Radarr");
        assert!(!rename(&mut programs, 1, "   "));
        assert_eq!(programs[1].name, "Radarr");

        assert!(remove(&mut programs, 0));
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0].name, "Radarr");
        assert!(!remove(&mut programs, 5));
    }

    #[test]
    fn move_one_swaps_with_the_neighbor() {
        let program = |name: &str| Program {
            name: name.to_uppercase(),
            target: Target::Exe(format!("{name}.exe")),
        };
        let mut programs = vec![program("a"), program("b"), program("c")];

        assert!(move_one(&mut programs, 0, false));
        assert_eq!(programs, vec![program("b"), program("a"), program("c")]);
        assert!(move_one(&mut programs, 2, true));
        assert_eq!(programs, vec![program("b"), program("c"), program("a")]);

        let before = programs.clone();
        for (index, up) in [(0, true), (2, false), (9, true), (9, false)] {
            assert!(!move_one(&mut programs, index, up), "{index} {up}");
            assert_eq!(programs, before);
        }
        let mut one = vec![program("a")];
        assert!(!move_one(&mut one, 0, true));
        assert!(!move_one(&mut one, 0, false));
        assert_eq!(one, vec![program("a")]);
    }
}
