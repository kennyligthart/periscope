//! Reads processes, services and listening TCP ports through Win32, and keeps Periscope to one
//! instance. All unsafe code lives here. Every read works without administrator rights and
//! sees processes of all sessions.

use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA,
    ERROR_NO_MORE_FILES, GetLastError, HANDLE, HWND, NO_ERROR, WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, ENUM_SERVICE_STATUS_PROCESSW, EnumServicesStatusExW, OpenSCManagerW,
    SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_RUNNING,
    SERVICE_STATE_ALL, SERVICE_STATUS_PROCESS, SERVICE_WIN32,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, SetForegroundWindow,
};
use windows::core::{HSTRING, PCWSTR, Result};

use crate::model::{Listener, Proc, Snapshot, Svc};

/// Lets the running instance wait for later launches of the same exe.
pub struct Wakeup(HANDLE);

// SAFETY: an event handle may be waited on from any thread.
unsafe impl Send for Wakeup {}

impl Wakeup {
    /// Blocks until another launch asks this instance to show its window. False when the
    /// wait itself fails.
    pub fn wait(&self) -> bool {
        // SAFETY: the event handle is never closed, so it stays valid.
        unsafe { WaitForSingleObject(self.0, INFINITE) == WAIT_OBJECT_0 }
    }
}

/// Creates the named auto-reset event that marks the running instance and returns it. When
/// another instance already owns the name, signals it to show its window and returns None.
pub fn claim_instance(name: &str) -> Result<Option<Wakeup>> {
    let name = HSTRING::from(name);
    // SAFETY: plain FFI call; `name` outlives it. The first instance keeps the handle open
    // for its whole life; the system closes it at exit.
    let event = unsafe { CreateEventW(None, false, false, &name)? };
    // SAFETY: reads the error CreateEventW left on this thread.
    if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
        return Ok(Some(Wakeup(event)));
    }
    // This launch came from the user, so it may hand the foreground to the running instance,
    // which then brings its window to the front. Any process may take the grant, but this
    // one exits right away; naming the running instance would need its PID passed over IPC.
    // SAFETY: plain FFI calls on the handle opened above, which is closed once.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let signalled = SetEvent(event);
        let _ = CloseHandle(event);
        signalled.map(|()| None)
    }
}

/// Asks Windows to activate the window `hwnd`. Windows may refuse when this process has no
/// right to take the foreground; the window is then shown without focus.
pub fn bring_to_front(hwnd: isize) {
    // SAFETY: plain FFI call; an invalid handle only makes the call fail.
    let _ = unsafe { SetForegroundWindow(HWND(hwnd as *mut c_void)) };
}

/// A failed listener read only costs the ports (status still updates, Open hides). A failed
/// process or service read fails the whole snapshot.
pub fn snapshot() -> Result<Snapshot> {
    Ok(Snapshot {
        processes: processes()?,
        services: services()?,
        listeners: listeners().unwrap_or_default(),
    })
}

fn processes() -> Result<Vec<Proc>> {
    // SAFETY: plain FFI call; the returned handle is closed below.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)? };
    let result = walk_processes(snap);
    // SAFETY: `snap` came from CreateToolhelp32Snapshot and is closed once. A close failure
    // only leaks the handle, so it is ignored.
    let _ = unsafe { CloseHandle(snap) };
    result
}

fn walk_processes(snap: HANDLE) -> Result<Vec<Proc>> {
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut out = Vec::new();
    // SAFETY: `snap` is a valid snapshot handle and `entry` a PROCESSENTRY32W with dwSize set.
    let mut step = unsafe { Process32FirstW(snap, &mut entry) };
    loop {
        match step {
            Ok(()) => out.push(Proc {
                pid: entry.th32ProcessID,
                ppid: entry.th32ParentProcessID,
                image: from_wide(&entry.szExeFile),
            }),
            Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(out),
            Err(e) => return Err(e),
        }
        // SAFETY: same handle and entry as above.
        step = unsafe { Process32NextW(snap, &mut entry) };
    }
}

fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn services() -> Result<Vec<Svc>> {
    // SAFETY: plain FFI call with null machine and database names (local, active database).
    let scm =
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE)? };
    let result = enum_services(scm);
    // SAFETY: `scm` came from OpenSCManagerW and is closed once; a close failure only leaks it.
    let _ = unsafe { CloseServiceHandle(scm) };
    result
}

fn enum_services(scm: SC_HANDLE) -> Result<Vec<Svc>> {
    // u64 storage keeps the buffer aligned for ENUM_SERVICE_STATUS_PROCESSW.
    let mut storage: Vec<u64> = Vec::new();
    let mut needed = 0u32;
    let mut count = 0u32;
    loop {
        // SAFETY: the byte view covers exactly the u64 storage, which outlives it.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(storage.as_mut_ptr().cast::<u8>(), storage.len() * 8)
        };
        // SAFETY: valid SCM handle; out pointers are live locals; the buffer is `bytes`.
        let result = unsafe {
            EnumServicesStatusExW(
                scm,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                Some(bytes),
                &mut needed,
                &mut count,
                None,
                PCWSTR::null(),
            )
        };
        match result {
            Ok(()) => break,
            // Services can appear between calls, so grow and retry until the list fits.
            Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => {
                storage.resize(storage.len() + (needed as usize).div_ceil(8), 0);
            }
            Err(e) => return Err(e),
        }
    }
    // SAFETY: on success the buffer starts with `count` ENUM_SERVICE_STATUS_PROCESSW entries
    // whose string pointers point into the same buffer, which is alive for this whole block.
    let entries = unsafe {
        std::slice::from_raw_parts(
            storage.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>(),
            count as usize,
        )
    };
    let services = entries
        .iter()
        .map(|e| {
            // SAFETY: see above; both names are null-terminated strings inside `storage`.
            let (name, display) =
                unsafe { (e.lpServiceName.to_string(), e.lpDisplayName.to_string()) };
            to_svc(
                name.unwrap_or_default(),
                display.unwrap_or_default(),
                &e.ServiceStatusProcess,
            )
        })
        .collect();
    Ok(services)
}

fn to_svc(name: String, display: String, status: &SERVICE_STATUS_PROCESS) -> Svc {
    Svc {
        name,
        display,
        pid: status.dwProcessId,
        // SERVICE_WIN32_OWN_PROCESS (0x10) without SERVICE_WIN32_SHARE_PROCESS (0x20).
        own_process: status.dwServiceType.0 & 0x30 == 0x10,
        // Paused and pending states count as not running.
        running: status.dwCurrentState == SERVICE_RUNNING,
    }
}

fn listeners() -> Result<Vec<Listener>> {
    let mut out = Vec::new();
    let v4 = tcp_table(AF_INET.0.into())?;
    // SAFETY: GetExtendedTcpTable filled the buffer with a MIB_TCPTABLE_OWNER_PID.
    for row in unsafe { rows::<MIB_TCPTABLE_OWNER_PID, MIB_TCPROW_OWNER_PID>(&v4) } {
        let ip = v4_addr(row.dwLocalAddr);
        out.push(listener(row.dwOwningPid, ip, row.dwLocalPort));
    }
    let v6 = tcp_table(AF_INET6.0.into())?;
    // SAFETY: GetExtendedTcpTable filled the buffer with a MIB_TCP6TABLE_OWNER_PID.
    for row in unsafe { rows::<MIB_TCP6TABLE_OWNER_PID, MIB_TCP6ROW_OWNER_PID>(&v6) } {
        let ip = Ipv6Addr::from(row.ucLocalAddr).into();
        out.push(listener(row.dwOwningPid, ip, row.dwLocalPort));
    }
    Ok(out)
}

/// The address is stored in network byte order, so its bytes in memory are the octets.
fn v4_addr(raw: u32) -> IpAddr {
    Ipv4Addr::from(raw.to_ne_bytes()).into()
}

/// The port sits in the low 16 bits in network byte order.
fn listener(pid: u32, ip: IpAddr, raw_port: u32) -> Listener {
    Listener {
        pid,
        addr: SocketAddr::new(ip, u16::from_be(raw_port as u16)),
    }
}

/// Listening TCP sockets with owner PIDs for one address family, as raw table bytes.
fn tcp_table(family: u32) -> Result<Vec<u64>> {
    let mut storage: Vec<u64> = Vec::new();
    let mut size = 0u32;
    loop {
        let ptr = (!storage.is_empty()).then(|| storage.as_mut_ptr().cast());
        // SAFETY: `ptr` is null or points to `size` writable bytes owned by `storage`.
        let code = unsafe {
            GetExtendedTcpTable(
                ptr,
                &mut size,
                false,
                family,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        match WIN32_ERROR(code) {
            NO_ERROR => return Ok(storage),
            ERROR_INSUFFICIENT_BUFFER => storage.resize((size as usize).div_ceil(8), 0),
            other => return Err(other.into()),
        }
    }
}

/// Views the rows of a MIB_TCP(6)TABLE_OWNER_PID: a u32 entry count followed by the rows.
///
/// # Safety
/// `storage` must hold a table of type `T` whose rows have type `R`, as filled by
/// GetExtendedTcpTable, and `T` must start with the u32 count and end with the row array.
unsafe fn rows<T, R>(storage: &[u64]) -> &[R] {
    if storage.is_empty() {
        return &[];
    }
    let table = storage.as_ptr().cast::<T>();
    // SAFETY: guaranteed by the caller; the row array starts where `size_of::<T>()` minus one
    // row ends, and the count is the table's first field.
    unsafe {
        let count = *table.cast::<u32>() as usize;
        let first = table
            .cast::<u8>()
            .add(size_of::<T>() - size_of::<R>())
            .cast::<R>();
        std::slice::from_raw_parts(first, count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Services::{
        ENUM_SERVICE_TYPE, SERVICE_PAUSED, SERVICE_STATUS_CURRENT_STATE, SERVICE_STOPPED,
    };

    fn status(service_type: u32, state: SERVICE_STATUS_CURRENT_STATE) -> SERVICE_STATUS_PROCESS {
        SERVICE_STATUS_PROCESS {
            dwServiceType: ENUM_SERVICE_TYPE(service_type),
            dwCurrentState: state,
            dwProcessId: 42,
            ..Default::default()
        }
    }

    #[test]
    fn only_the_running_state_counts_as_running() {
        assert!(to_svc("A".into(), "A".into(), &status(0x10, SERVICE_RUNNING)).running);
        assert!(!to_svc("A".into(), "A".into(), &status(0x10, SERVICE_STOPPED)).running);
        assert!(!to_svc("A".into(), "A".into(), &status(0x10, SERVICE_PAUSED)).running);
    }

    #[test]
    fn shared_service_hosts_are_not_own_process() {
        assert!(to_svc("A".into(), "A".into(), &status(0x10, SERVICE_RUNNING)).own_process);
        assert!(!to_svc("A".into(), "A".into(), &status(0x20, SERVICE_RUNNING)).own_process);
        // Task Scheduler on the user's PC reports 0x30.
        assert!(!to_svc("A".into(), "A".into(), &status(0x30, SERVICE_RUNNING)).own_process);
    }

    #[test]
    fn port_is_converted_from_network_byte_order() {
        // 6767 = 0x1A6F, stored as bytes 1A 6F in the low word.
        let ip = Ipv4Addr::LOCALHOST.into();
        assert_eq!(listener(1, ip, 0x6F1A).addr.port(), 6767);
    }

    #[test]
    fn ipv4_address_keeps_its_octet_order() {
        let raw = u32::from_ne_bytes([192, 168, 1, 5]);
        assert_eq!(v4_addr(raw), IpAddr::from([192, 168, 1, 5]));
    }

    #[test]
    fn snapshot_reads_this_process() {
        let snap = snapshot();
        assert!(snap.is_ok(), "snapshot failed: {:?}", snap.err());
        let snap = snap.unwrap();
        let me = std::process::id();
        assert!(snap.processes.iter().any(|p| p.pid == me));
        assert!(!snap.services.is_empty());
    }

    #[test]
    fn second_claim_wakes_the_first_instance() {
        let name = format!("Local\\Periscope-test-{}", std::process::id());
        let first = claim_instance(&name)
            .unwrap()
            .expect("first claim owns the name");
        assert!(claim_instance(&name).unwrap().is_none());

        // Wait on a thread so a missing signal fails the assertion instead of hanging.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(first.wait()));
        let woke = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(woke, Ok(true), "the first instance was not signalled");
    }
}
