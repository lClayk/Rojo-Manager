//! Hiding Studio on macOS. Each Studio is an app process of its own, hidden the way Cmd+H hides an
//! app, so all its windows go, dialogs included, and come back together. A hidden Studio's
//! playtest Studios (the server and clients of its multiplayer playtests) are hidden with it.
//!
//! A loop per hidden Studio keeps it hidden: Studio may bring itself forward while it starts, and
//! a playtest Studio opens visible. Each is hidden again for a while after it (re)starts; a Studio
//! that becomes visible after that was shown by the user, from the Dock, and is left visible. A
//! Studio that a hidden one starts while starting, which may be where its place opens, is hidden
//! too, as a hidden Studio of its own.

use std::collections::{HashMap, HashSet};
use std::ffi::c_int;
use std::io;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};

/// Studios hidden here and not shown since, each with the number of the loop keeping it hidden.
/// A loop only hides while its entry is here, checked under this lock, so a show is never undone.
static HIDDEN: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());

/// How long a Studio that was already running is hidden again after a hide.
const SETTLE: Duration = Duration::from_secs(5);

fn hidden_roots() -> MutexGuard<'static, Vec<(u32, u64)>> {
    HIDDEN.lock().unwrap_or_else(|p| p.into_inner())
}

/// Run `f` on the app of a process; None when it is not an app (yet). In a pool of its own, as
/// the threads that call this are not AppKit's and would otherwise never free what it returns.
fn with_app<T>(pid: u32, f: impl FnOnce(&NSRunningApplication) -> T) -> Option<T> {
    objc2::rc::autoreleasepool(|_| {
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid as libc::pid_t).map(|app| f(&app))
    })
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

/// Whether `pid` is started, at any depth, by `root`.
fn descends(pid: u32, root: u32) -> bool {
    let mut parent = Some(pid);
    for _ in 0..16 {
        parent = parent.and_then(crate::localnet::parent_process).filter(|p| *p > 1);
        match parent {
            Some(p) if p == root => return true,
            Some(_) => {}
            None => break,
        }
    }
    false
}

/// Whether `pid` is a playtest Studio of `root`: one naming it as the Studio it edits for, as a
/// multiplayer playtest's server and clients do, or else one it started for a playtest task. A
/// Studio opened from another's start page is its child too, but edits a place of its own.
fn belongs_to(pid: u32, root: u32) -> bool {
    let arguments = arguments(pid);
    if let Some(edits) = value(&arguments, "-editpid") {
        return edits.parse() == Ok(root);
    }
    value(&arguments, "-task").is_some_and(|task| task.starts_with("Start")) && descends(pid, root)
}

/// The value after a command line flag, in any case.
fn value<'a>(arguments: &'a [String], name: &str) -> Option<&'a String> {
    let at = arguments.iter().position(|a| a.eq_ignore_ascii_case(name))?;
    arguments.get(at + 1)
}

/// Whether a Studio runs a playtest's server or client rather than an editor.
fn is_playtest(pid: u32) -> bool {
    let arguments = arguments(pid);
    value(&arguments, "-editpid").is_some() || value(&arguments, "-task").is_some_and(|task| task.starts_with("Start"))
}

/// The playtest Studios of a Studio, among `studios`.
fn members_in(studios: &[u32], root: u32) -> Vec<u32> {
    studios.iter().copied().filter(|pid| *pid != root && belongs_to(*pid, root)).collect()
}

/// The playtest Studios of a Studio.
fn members(root: u32) -> Vec<u32> {
    members_in(&studios(), root)
}

/// Hide an app unless it already is.
fn hide(pid: u32) {
    with_app(pid, |app| app.isHidden() || app.hide());
}

/// Keep a hidden Studio and its playtest Studios hidden until it is shown, hidden again (which
/// starts a new loop), or exits. Each is hidden again until `settle` after it starts; a playtest
/// starting extends the Studio's time too, as starting one may bring it forward. During those
/// times it hides ten times a second, so a window that comes forward is gone again quickly, and
/// looks for new Studios twice a second; otherwise it looks once a second, for new playtests.
fn keep_hidden(this: (u32, u64), settle: Duration) {
    let root = this.0;
    let mut until = Instant::now() + settle;
    let running = studios();
    // When each playtest Studio stops being hidden again. One already running, as when a Studio
    // is hidden mid-playtest or a restarted Rojo Manager takes over, is not starting.
    let mut seen: HashMap<u32, Instant> = members_in(&running, root).into_iter().map(|m| (m, until)).collect();
    // The Studios looked at for being one this Studio started while starting.
    let mut known: HashSet<u32> = running.into_iter().collect();
    let mut scan = Instant::now();
    while super::is_studio(root) {
        let now = Instant::now();
        let mut started = Vec::new();
        // Listing the Studios reads every process, so it runs less often than hiding.
        if now >= scan {
            scan = now + Duration::from_millis(500);
            let studios = studios();
            let members = members_in(&studios, root);
            seen.retain(|member, _| members.contains(member));
            started = studios
                .into_iter()
                .filter(|pid| known.insert(*pid) && now < until)
                .filter(|pid| !members.contains(pid) && !is_playtest(*pid) && descends(*pid, root))
                .collect();
            for member in members {
                seen.entry(member).or_insert_with(|| {
                    until = until.max(now + super::STARTUP);
                    now + super::STARTUP
                });
            }
        }
        let roots = hidden_roots();
        if !roots.contains(&this) {
            return; // shown, or a newer hide keeps it
        }
        for (member, _) in seen.iter().filter(|(_, member_until)| now < **member_until) {
            hide(*member);
        }
        match with_app(root, |app| app.isHidden()) {
            Some(false) if now >= until => {
                // The user showed it from the Dock, which shows only that app.
                drop(roots);
                hidden_roots().retain(|entry| *entry != this);
                unhide_members(root);
                return;
            }
            Some(false) => hide(root),
            _ => {}
        }
        drop(roots);
        for pid in started {
            keep(pid, super::STARTUP, false);
        }
        std::thread::sleep(Duration::from_millis(if now < until { 100 } else { 1000 }));
    }
    hidden_roots().retain(|entry| *entry != this);
}

/// Start keeping a Studio hidden, as a new loop; with `again` false, only unless one already does.
fn keep(root: u32, settle: Duration, again: bool) {
    static LOOPS: AtomicU64 = AtomicU64::new(0);
    let this = (root, LOOPS.fetch_add(1, Ordering::Relaxed));
    {
        let mut roots = hidden_roots();
        if !again && roots.iter().any(|(hidden, _)| *hidden == root) {
            return;
        }
        roots.retain(|(hidden, _)| *hidden != root);
        roots.push(this);
        hide(root);
    }
    std::thread::spawn(move || keep_hidden(this, settle));
}

/// Open a file or link; with `hidden`, Studio is hidden as it starts. Answers the Studio process
/// it started when hidden, found as the Studio that was not running before, as Studio may hand a
/// place to a new process of its own.
pub fn launch(target: &str, hidden: bool) -> io::Result<Option<u32>> {
    if !hidden {
        return crate::shell::open(target).map(|()| None);
    }
    // One at a time, so two launches never take the same new Studio for their own.
    static LAUNCHING: Mutex<()> = Mutex::new(());
    let _launching = LAUNCHING.lock().unwrap_or_else(|p| p.into_inner());
    let before = studios();
    // `-n` starts a Studio of its own, as Studio does for each place, so `-j` launches it hidden
    // even while another Studio runs; `-g` leaves the app in front where it is.
    let status = Command::new("open").args(["-n", "-j", "-g", target]).status()?;
    if !status.success() {
        return Err(io::Error::other(format!("open exited with {status}")));
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        // Not a playtest another Studio starts meanwhile.
        if let Some(pid) = studios().into_iter().find(|pid| !before.contains(pid) && !is_playtest(*pid)) {
            keep(pid, super::STARTUP, true);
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
    keep(pid, SETTLE, true);
}

/// Keep a Studio that is already hidden that way, as after a restart of Rojo Manager.
pub fn watch(pid: u32) {
    if root(pid) == pid {
        keep(pid, Duration::ZERO, false);
    }
}

/// The Studio a playtest process belongs to: the hidden Studio it was started for, else itself.
pub fn root(pid: u32) -> u32 {
    let roots: Vec<u32> = hidden_roots().iter().map(|(root, _)| *root).collect();
    if roots.contains(&pid) {
        return pid;
    }
    roots.into_iter().find(|root| belongs_to(pid, *root)).unwrap_or(pid)
}

fn unhide_members(root: u32) {
    for member in members(root) {
        with_app(member, |app| app.unhide());
    }
}

/// Show a Studio and its playtest Studios, and bring it to the front.
pub fn show(pid: u32) {
    hidden_roots().retain(|(hidden, _)| *hidden != pid);
    unhide_members(pid);
    with_app(pid, |app| {
        app.unhide();
        // Rojo Manager is not the active app, so it asks to take over from the one that is.
        #[allow(deprecated)]
        let options = NSApplicationActivationOptions::ActivateAllWindows
            | NSApplicationActivationOptions::ActivateIgnoringOtherApps;
        app.activateWithOptions(options)
    });
}

/// Whether the user is in this Studio: the active app, and not hidden.
pub fn foreground(pid: u32) -> bool {
    with_app(pid, |app| app.isActive() && !app.isHidden()).unwrap_or(false)
}
