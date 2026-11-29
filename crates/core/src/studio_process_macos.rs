//! Hiding Studio on macOS. Each Studio is an app process of its own, hidden the way Cmd+H hides an
//! app, so all its windows go, dialogs included, and come back together. A hidden Studio's
//! playtest Studios (the Studio processes it started) are hidden with it.
//!
//! A loop per hidden Studio keeps it hidden: Studio may bring itself forward while it starts, and
//! a playtest Studio opens visible. Each is hidden again for a while after it (re)starts; a Studio
//! that becomes visible after that was shown by the user, from the Dock, and is left visible.

use std::collections::HashMap;
use std::ffi::c_int;
use std::io;
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};

/// Studios hidden here and not shown since, each kept hidden by its own loop.
static HIDDEN: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// How long a Studio that was already running is hidden again after a hide.
const SETTLE: Duration = Duration::from_secs(5);

fn hidden_roots() -> MutexGuard<'static, Vec<u32>> {
    HIDDEN.lock().unwrap_or_else(|p| p.into_inner())
}

/// Run `f` on the app of a process; None when it is not an app (yet).
fn with_app<T>(pid: u32, f: impl FnOnce(&NSRunningApplication) -> T) -> Option<T> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid as libc::pid_t).map(|app| f(&app))
}

/// The running Studios.
fn studios() -> Vec<u32> {
    let pids = crate::localnet::process_ids().unwrap_or_default();
    pids.into_iter().map(|pid| pid as u32).filter(|pid| super::is_studio(*pid)).collect()
}

/// A process's command line arguments (sysctl KERN_PROCARGS2); empty when they cannot be read.
fn arguments(pid: u32) -> Vec<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as c_int];
    let mut size = 0usize;
    // SAFETY: a null buffer asks for the size.
    let asked = unsafe { libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) };
    if asked != 0 || size < 4 {
        return Vec::new();
    }
    let mut buffer = vec![0u8; size];
    // SAFETY: `buffer` holds `size` bytes.
    let read =
        unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buffer.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) };
    if read != 0 || size < 4 {
        return Vec::new();
    }
    // The argument count, the executable's path, padding, then the arguments, each ending in a NUL.
    let count = i32::from_ne_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]).max(0) as usize;
    let rest = &buffer[4..size];
    let start = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
    let rest = &rest[start..];
    let start = rest.iter().position(|b| *b != 0).unwrap_or(rest.len());
    let parts = rest[start..].split(|b| *b == 0).take(count);
    parts.map(|part| String::from_utf8_lossy(part).into_owned()).collect()
}

/// Whether `pid` is a playtest Studio of `root`: started by it, or naming it as the Studio it
/// edits for, as a multiplayer playtest's server and clients do.
fn belongs_to(pid: u32, root: u32) -> bool {
    let mut parent = Some(pid);
    for _ in 0..16 {
        parent = parent.and_then(crate::localnet::parent_process).filter(|p| *p > 1);
        match parent {
            Some(p) if p == root => return true,
            Some(_) => {}
            None => break,
        }
    }
    let arguments = arguments(pid);
    let edits = arguments.iter().position(|a| a.eq_ignore_ascii_case("-editpid")).and_then(|i| arguments.get(i + 1));
    edits.is_some_and(|edits| edits.parse() == Ok(root))
}

/// The playtest Studios of a Studio.
fn members(root: u32) -> Vec<u32> {
    studios().into_iter().filter(|pid| *pid != root && belongs_to(*pid, root)).collect()
}

/// Hide an app unless it already is; false when it is not an app (yet) or stayed visible.
fn hide(pid: u32) -> bool {
    with_app(pid, |app| app.isHidden() || app.hide()).unwrap_or(false)
}

/// Keep a hidden Studio and its playtest Studios hidden until it is shown or exits. Each is
/// hidden again until `settle` after it starts; a playtest starting resets the Studio's time too,
/// as starting one may bring it forward.
fn keep_hidden(root: u32, settle: Duration) {
    let mut until = Instant::now() + settle;
    let mut seen: HashMap<u32, Instant> = HashMap::new();
    while hidden_roots().contains(&root) && super::is_studio(root) {
        let now = Instant::now();
        for member in members(root) {
            let member_until = *seen.entry(member).or_insert_with(|| {
                until = until.max(now + super::STARTUP);
                now + super::STARTUP
            });
            if now < member_until {
                hide(member);
            }
        }
        match with_app(root, |app| app.isHidden()) {
            Some(false) if now >= until => {
                show(root); // the user showed it
                return;
            }
            Some(false) => {
                hide(root);
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    hidden_roots().retain(|hidden| *hidden != root);
}

/// Start keeping a Studio hidden, unless it already is.
fn keep(root: u32, settle: Duration) {
    {
        let mut roots = hidden_roots();
        if roots.contains(&root) {
            return;
        }
        roots.push(root);
    }
    hide(root);
    std::thread::spawn(move || keep_hidden(root, settle));
}

/// Open a file or link; with `hidden`, Studio is hidden as it starts. Answers the Studio process
/// it started when hidden, found as the Studio that was not running before, as Studio may hand a
/// place to a new process of its own.
pub fn launch(target: &str, hidden: bool) -> io::Result<Option<u32>> {
    if !hidden {
        return crate::shell::open(target).map(|()| None);
    }
    let before = studios();
    // `-j` launches the app hidden; `-g` leaves the app in front where it is.
    let status = Command::new("open").args(["-j", "-g", target]).status()?;
    if !status.success() {
        return Err(io::Error::other(format!("open exited with {status}")));
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Some(pid) = studios().into_iter().find(|pid| !before.contains(pid)) {
            keep(pid, super::STARTUP);
            return Ok(Some(pid));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(None)
}

/// Whether this Studio is hidden; None when it is not an app (yet).
pub fn hidden(pid: u32) -> Option<bool> {
    with_app(pid, |app| app.isHidden())
}

/// Hide a Studio and its playtest Studios, and keep them hidden until `show`.
pub fn hide_family(pid: u32) {
    for member in members(pid) {
        hide(member);
    }
    keep(pid, SETTLE);
}

/// Keep a Studio that is already hidden that way, as after a restart of Rojo Manager.
pub fn watch(pid: u32) {
    if root(pid) == pid {
        keep(pid, Duration::ZERO);
    }
}

/// The Studio a playtest process belongs to: the hidden Studio it was started for, else itself.
pub fn root(pid: u32) -> u32 {
    let roots = hidden_roots().clone();
    roots.into_iter().find(|root| *root != pid && belongs_to(pid, *root)).unwrap_or(pid)
}

/// Show a Studio and its playtest Studios, and bring it to the front.
pub fn show(pid: u32) {
    hidden_roots().retain(|hidden| *hidden != pid);
    for member in members(pid) {
        with_app(member, |app| app.unhide());
    }
    with_app(pid, |app| app.unhide() && app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows));
}

/// Whether the user is in this Studio: the active app, and not hidden.
pub fn foreground(pid: u32) -> bool {
    with_app(pid, |app| app.isActive() && !app.isHidden()).unwrap_or(false)
}
