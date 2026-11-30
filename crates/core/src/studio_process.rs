//! One Roblox Studio process, found through its bridge's connection: open it hidden, show or hide
//! its windows (with those of the playtest Studios it starts), and end it. On Windows a hidden
//! Studio is muted too, unless the mute_hidden setting is off. macOS hiding is in
//! studio_process_macos.rs.

use std::io;
use std::path::Path;

/// How long a Studio opened hidden has its new windows hidden: its splash and startup dialogs.
const STARTUP: std::time::Duration = std::time::Duration::from_secs(45);

#[cfg(target_os = "macos")]
#[path = "studio_process_macos.rs"]
mod platform;

#[cfg(windows)]
mod platform {
    use std::collections::HashMap;
    use std::io;
    use std::sync::{Mutex, MutexGuard};
    use std::time::Instant;

    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
        JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectAssociateCompletionPortInformation, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows::Win32::System::Threading::{
        GetProcessId, INFINITE, OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::{
        CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_SHOW, EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE,
        GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
        IsWindowVisible, MSG, MsgWaitForMultipleObjects, OBJID_WINDOW, PM_REMOVE, PeekMessageW, QS_ALLINPUT, SW_HIDE,
        SW_SHOW, SetForegroundWindow, ShowWindow, ShowWindowAsync, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
        WS_CAPTION, WS_CHILD, WS_EX_TOOLWINDOW,
    };
    use windows::core::{BOOL, HSTRING, w};

    /// The windows `hide` hid, by process, so `show` brings back the same ones.
    static HIDDEN: Mutex<Option<HashMap<u32, Vec<isize>>>> = Mutex::new(None);
    /// Processes opened hidden that are still starting, each with when its hiding ends. `show` takes
    /// one out to end its hiding, and windows are only hidden under this lock, so a show is never undone.
    static STARTING: Mutex<Starting> = Mutex::new(Starting { processes: Vec::new(), hooked: false });
    /// Hidden Studios in a job of ours, by process, with the Studios they started since: a
    /// multiplayer playtest's server and clients.
    static FAMILIES: Mutex<Option<HashMap<u32, Family>>> = Mutex::new(None);

    struct Family {
        job: isize,
        members: Vec<u32>,
        /// Hidden by us and not shown since, so its sound is off.
        hidden: bool,
        /// Members shown on their own while it is hidden, which are heard.
        heard: Vec<u32>,
        /// The jobs (key, handle) of members watched on their own before this Studio claimed them.
        /// Windows keeps a process in its first job, so those jobs report here until they empty; a
        /// job reports only while a handle to it is open.
        adopted: Vec<(u32, isize)>,
    }

    struct Starting {
        processes: Vec<(u32, Instant)>,
        /// The `hide_as_shown` thread runs; it ends once no process is starting.
        hooked: bool,
    }

    // Job notifications, from winnt.h.
    const ACTIVE_PROCESS_ZERO: u32 = 4;
    const NEW_PROCESS: u32 = 6;
    const EXIT_PROCESS: u32 = 7;
    const ABNORMAL_EXIT_PROCESS: u32 = 8;

    fn families() -> MutexGuard<'static, Option<HashMap<u32, Family>>> {
        FAMILIES.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn starting() -> MutexGuard<'static, Starting> {
        STARTING.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The Studios this one started that are still running.
    fn members(pid: u32) -> Vec<u32> {
        families().as_ref().and_then(|families| families.get(&pid)).map(|f| f.members.clone()).unwrap_or_default()
    }

    /// The Studio a playtest process belongs to: the hidden Studio that started it, else itself.
    pub fn root(pid: u32) -> u32 {
        let families = families();
        let found = families.iter().flatten().find(|(_, family)| family.members.contains(&pid));
        found.map_or(pid, |(root, _)| *root)
    }

    /// Whether a process should make no sound: a Studio we hid, or a playtest Studio it started,
    /// until it is shown. A playtest Studio shown on its own is heard.
    pub fn muted(pid: u32) -> bool {
        families().iter().flatten().any(|(root, family)| {
            family.hidden && (*root == pid || family.members.contains(&pid) && !family.heard.contains(&pid))
        })
    }

    /// Mark a Studio we watch, or a playtest Studio of one, as hidden or shown, and mute or unmute
    /// it to match.
    fn set_family_hidden(pid: u32, hidden: bool) {
        if let Some(families) = families().as_mut() {
            if let Some(family) = families.get_mut(&pid) {
                family.hidden = hidden;
                family.heard.clear();
            } else if let Some(family) = families.values_mut().find(|family| family.members.contains(&pid)) {
                family.heard.retain(|member| *member != pid);
                if !hidden {
                    family.heard.push(pid);
                }
            }
        }
        crate::studio_sound::sync();
    }

    /// The completion port every job reports to, and the thread that waits on it, made on first use.
    fn port() -> Option<HANDLE> {
        static PORT: std::sync::OnceLock<Option<isize>> = std::sync::OnceLock::new();
        let port = PORT.get_or_init(|| {
            // SAFETY: a new port, not tied to a file; it lives as long as the app.
            let port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1) }.ok()?;
            let raw = port.0 as isize;
            std::thread::spawn(move || follow_jobs(HANDLE(raw as *mut _)));
            Some(raw)
        });
        port.map(|raw| HANDLE(raw as *mut _))
    }

    /// Put a hidden Studio, or one being hidden, in a job of ours, so the Studios it starts, such as
    /// a multiplayer playtest's server and clients, are reported as they start and hidden with it.
    /// Waits on Windows, so it costs nothing until then. Repeat calls do nothing.
    pub fn watch(pid: u32) {
        let mut families = families();
        let families = families.get_or_insert_default();
        if families.contains_key(&pid) || families.values().any(|family| family.members.contains(&pid)) {
            return;
        }
        let Some(port) = port() else { return };
        // A child that asks to leave the job may, so Studio's own process launches never fail.
        let basic =
            JOBOBJECT_BASIC_LIMIT_INFORMATION { LimitFlags: JOB_OBJECT_LIMIT_BREAKAWAY_OK, ..Default::default() };
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION { BasicLimitInformation: basic, ..Default::default() };
        let link = JOBOBJECT_ASSOCIATE_COMPLETION_PORT { CompletionKey: pid as usize as *mut _, CompletionPort: port };
        // SAFETY: plain Win32 calls with structs that outlive them; every handle is closed on failure.
        // No kill-on-close limit: the job ends with its processes, never the other way round.
        unsafe {
            let Ok(job) = CreateJobObjectW(None, windows::core::PCWSTR::null()) else { return };
            let set = |class, info: *const std::ffi::c_void, size: usize| {
                SetInformationJobObject(job, class, info, size as u32).is_ok()
            };
            let joined = set(JobObjectExtendedLimitInformation, &limits as *const _ as _, size_of_val(&limits))
                && set(JobObjectAssociateCompletionPortInformation, &link as *const _ as _, size_of_val(&link))
                && OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid).is_ok_and(|process| {
                    let assigned = AssignProcessToJobObject(job, process).is_ok();
                    let _ = CloseHandle(process);
                    assigned
                });
            if !joined {
                let _ = CloseHandle(job);
                return;
            }
            // A playtest already running, as after a restart of Rojo Manager or when a shown Studio is
            // hidden: its Studios join too, so they show and hide with it and report the clients they add.
            // One still loading has no window yet for a hide to find, so it is hidden as it starts.
            let (members, mut adopted) = (descendants(pid), Vec::new());
            for member in &members {
                if let Ok(process) = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, *member) {
                    let _ = AssignProcessToJobObject(job, process);
                    let _ = CloseHandle(process);
                }
                if hidden(*member).is_none() {
                    hide_while_starting(*member, Instant::now() + super::STARTUP);
                }
                // Watched on its own first, as when it reached a restarted Rojo Manager before
                // this Studio did: it belongs to this family alone now.
                if let Some(own) = families.remove(member) {
                    adopted.push((*member, own.job));
                    adopted.extend(own.adopted);
                }
            }
            families.insert(pid, Family { job: job.0 as isize, members, hidden: true, heard: Vec::new(), adopted });
        }
        crate::studio_sound::sync();
    }

    /// The running Studios a process started, at any depth.
    fn descendants(root: u32) -> Vec<u32> {
        let mut processes = Vec::new(); // (process, parent)
        // SAFETY: a snapshot of the process list, read with a correctly sized entry and closed below.
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return Vec::new() };
            let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
            while more {
                processes.push((entry.th32ProcessID, entry.th32ParentProcessID));
                more = Process32NextW(snapshot, &mut entry).is_ok();
            }
            let _ = CloseHandle(snapshot);
        }
        let mut found = vec![root];
        let mut next = 0;
        while let Some(&parent) = found.get(next) {
            let children: Vec<u32> = processes
                .iter()
                .filter(|(pid, of)| *of == parent && *pid != parent && !found.contains(pid))
                .map(|(pid, _)| *pid)
                .collect();
            found.extend(children);
            next += 1;
        }
        found.retain(|pid| *pid != root && super::is_studio(*pid));
        found
    }

    /// Wait for job notifications: a Studio started by a watched one is hidden while it starts, if
    /// that one is still hidden, and remembered until it exits.
    fn follow_jobs(port: HANDLE) {
        loop {
            let (mut message, mut key, mut overlapped) = (0u32, 0usize, std::ptr::null_mut::<OVERLAPPED>());
            // SAFETY: all three are valid out pointers. A job's "overlapped" is the process ID it is about.
            let waited = unsafe { GetQueuedCompletionStatus(port, &mut message, &mut key, &mut overlapped, INFINITE) };
            if waited.is_err() {
                return; // the port itself failed
            }
            let (key, pid) = (key as u32, overlapped as usize as u32);
            let owner = |(root, family): (&u32, &Family)| {
                (*root == key || family.adopted.iter().any(|(adopted, _)| *adopted == key)).then_some(*root)
            };
            let root = families().iter().flatten().find_map(owner).unwrap_or(key);
            match message {
                // An adopted job emptied; the family it reported to lives on.
                ACTIVE_PROCESS_ZERO if key != root => {
                    if let Some(family) = families().as_mut().and_then(|families| families.get_mut(&root)) {
                        for (_, job) in family.adopted.extract_if(.., |(adopted, _)| *adopted == key) {
                            // SAFETY: the job handle came from CreateJobObjectW and is closed once.
                            let _ = unsafe { CloseHandle(HANDLE(job as *mut _)) };
                        }
                    }
                }
                NEW_PROCESS if pid != root && super::is_studio(pid) => {
                    // A running Studio `watch` added is reported too; it is not starting. Hidden
                    // under the lock `show` takes first, so a playtest starting as it runs stays shown.
                    let mut families = families();
                    let Some(family) = families.as_mut().and_then(|families| families.get_mut(&root)) else {
                        continue;
                    };
                    if family.members.contains(&pid) {
                        continue;
                    }
                    family.members.push(pid);
                    if family.hidden && hidden(root) != Some(false) {
                        hide_while_starting(pid, Instant::now() + super::STARTUP);
                    }
                    drop(families);
                    crate::studio_sound::sync(); // in case its sound started before this
                }
                EXIT_PROCESS | ABNORMAL_EXIT_PROCESS if pid != root => {
                    if let Some(family) = families().as_mut().and_then(|families| families.get_mut(&root)) {
                        family.members.retain(|member| *member != pid);
                        family.heard.retain(|member| *member != pid);
                    }
                    forget_windows(pid);
                }
                // The family ends with its Studio, whose process number may be reused, even when a
                // process it started (such as an updater relaunching Studio) lives on.
                EXIT_PROCESS | ABNORMAL_EXIT_PROCESS | ACTIVE_PROCESS_ZERO => {
                    forget_windows(root);
                    if let Some(family) = families().as_mut().and_then(|families| families.remove(&root)) {
                        for job in family.adopted.iter().map(|(_, job)| *job).chain([family.job]) {
                            // SAFETY: each job handle came from CreateJobObjectW and is closed once.
                            let _ = unsafe { CloseHandle(HANDLE(job as *mut _)) };
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Drop the windows `hide` remembered for a process that exited.
    fn forget_windows(pid: u32) {
        HIDDEN.lock().unwrap_or_else(|p| p.into_inner()).as_mut().map(|hidden| hidden.remove(&pid));
    }

    fn owner(window: HWND) -> u32 {
        let mut pid = 0u32;
        // SAFETY: `pid` is a valid out pointer.
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        pid
    }

    /// Every top-level window of a process.
    fn windows_of(pid: u32) -> Vec<HWND> {
        unsafe extern "system" fn each(window: HWND, found: LPARAM) -> BOOL {
            // SAFETY: `found` is the Vec passed to EnumWindows below, alive for the whole call.
            unsafe { (*(found.0 as *mut Vec<HWND>)).push(window) };
            BOOL(1)
        }
        let mut windows: Vec<HWND> = Vec::new();
        // SAFETY: the callback only pushes to `windows`, which outlives the call.
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut windows as *mut Vec<HWND> as isize)) };
        windows.retain(|window| owner(*window) == pid);
        windows
    }

    fn visible(window: HWND) -> bool {
        // SAFETY: a plain query; a closed window reads as not visible.
        unsafe { IsWindowVisible(window) }.as_bool()
    }

    fn title(window: HWND) -> String {
        let mut text = [0u16; 2048];
        // SAFETY: `text` is a writable buffer of its own length.
        let length = unsafe { GetWindowTextW(window, &mut text) };
        String::from_utf16_lossy(&text[..length.max(0) as usize])
    }

    fn owned(window: HWND) -> bool {
        // SAFETY: a plain query.
        unsafe { GetWindow(window, GW_OWNER) }.is_ok_and(|owner| !owner.is_invalid())
    }

    /// Studio's main window: the unowned one titled "<place> - Roblox Studio".
    fn main_window(pid: u32) -> Option<HWND> {
        windows_of(pid).into_iter().find(|window| !owned(*window) && title(*window).ends_with(" - Roblox Studio"))
    }

    /// The hidden windows of a Studio that has no main window, as one stuck on a sign-in or error
    /// window while it started hidden: unowned, titled, with a title bar, and not tool windows.
    fn startup_windows(pid: u32) -> Vec<HWND> {
        let window_like = |window: &HWND| {
            // SAFETY: plain queries; a closed window reads as having no style.
            let (style, extended) =
                unsafe { (GetWindowLongW(*window, GWL_STYLE) as u32, GetWindowLongW(*window, GWL_EXSTYLE) as u32) };
            !visible(*window)
                && !owned(*window)
                && style & WS_CAPTION.0 == WS_CAPTION.0
                && extended & WS_EX_TOOLWINDOW.0 == 0
                && !title(*window).is_empty()
        };
        windows_of(pid).into_iter().filter(window_like).collect()
    }

    /// Open a file or link, without showing its window when `hidden`; answers the process it started,
    /// if it started one.
    pub fn launch(target: &str, hidden: bool) -> io::Result<Option<u32>> {
        let target = HSTRING::from(target);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("open"),
            lpFile: windows::core::PCWSTR(target.as_ptr()),
            nShow: if hidden { SW_HIDE.0 } else { SW_SHOW.0 },
            ..Default::default()
        };
        // SAFETY: `info` is fully set up and its strings outlive the call.
        unsafe { ShellExecuteExW(&mut info) }.map_err(io::Error::other)?;
        if info.hProcess.is_invalid() {
            return Ok(None);
        }
        // SAFETY: the handle came from ShellExecuteExW and is closed here.
        let pid = unsafe { GetProcessId(info.hProcess) };
        let _ = unsafe { CloseHandle(info.hProcess) };
        Ok((pid != 0).then_some(pid))
    }

    /// Whether Studio's main window is hidden; None while it has none.
    pub fn hidden(pid: u32) -> Option<bool> {
        main_window(pid).map(|window| !visible(window))
    }

    /// Hide the process's visible windows. With `remember`, `show` brings the same ones back, and the
    /// windows are hidden when this returns; without, a starting Studio is not waited for, as it is
    /// busy then, so all its windows are asked at once.
    pub fn hide(pid: u32, remember: bool) {
        let shown: Vec<HWND> = windows_of(pid).into_iter().filter(|window| visible(*window)).collect();
        for window in &shown {
            // SAFETY: plain calls; a window closed meanwhile is ignored.
            let _ = unsafe {
                match remember {
                    true => ShowWindow(*window, SW_HIDE),
                    false => ShowWindowAsync(*window, SW_HIDE),
                }
            };
        }
        if remember && !shown.is_empty() {
            let mut hidden = HIDDEN.lock().unwrap_or_else(|p| p.into_inner());
            hidden.get_or_insert_default().entry(pid).or_default().extend(shown.iter().map(|w| w.0 as isize));
        }
    }

    /// Hide a Studio and the playtest Studios it started, so `show` brings them all back.
    pub fn hide_family(pid: u32) {
        watch(pid);
        for member in members(pid) {
            // Still loading: its window does not exist yet for the hide to find.
            if hidden(member).is_none() {
                hide_while_starting(member, Instant::now() + super::STARTUP);
            }
            hide(member, true);
        }
        hide(pid, true);
        set_family_hidden(pid, true);
    }

    /// The hidden dialogs of a process that still wait for an answer. Studio's dialogs are modal, so
    /// one that is open has a disabled owner; the closed ones Studio keeps hidden have an enabled one.
    fn waiting_dialogs(pid: u32) -> Vec<HWND> {
        // SAFETY: plain queries; a window closed meanwhile reads as unowned or disabled.
        let enabled = |window: HWND| unsafe { IsWindowEnabled(window) }.as_bool();
        let waiting = |window: &HWND| {
            let owned_by = unsafe { GetWindow(*window, GW_OWNER) }.ok().filter(|o| !o.is_invalid());
            !visible(*window) && enabled(*window) && owned_by.is_some_and(|o| !enabled(o) && owner(o) == pid)
        };
        windows_of(pid).into_iter().filter(waiting).collect()
    }

    /// Show Studio's main window and the windows `hide` hid, with those of the playtest Studios it
    /// started, and any dialog of theirs that waits for an answer, and bring it to the front. A
    /// Studio with no main window yet shows the windows it started with instead.
    pub fn show(pid: u32) {
        // First, so a playtest that starts meanwhile is not hidden.
        set_family_hidden(pid, false);
        let mut front = None;
        for member in members(pid).into_iter().chain([pid]) {
            starting().processes.retain(|(starting, _)| *starting != member);
            let remembered = HIDDEN.lock().unwrap_or_else(|p| p.into_inner()).as_mut().and_then(|h| h.remove(&member));
            let remembered = remembered.unwrap_or_default().into_iter().map(|window| HWND(window as *mut _));
            let main = main_window(member);
            let started = if main.is_none() { startup_windows(member) } else { Vec::new() };
            // Hidden while Studio started, which is not remembered, or opened by a hidden window.
            let dialogs = waiting_dialogs(member);
            front = dialogs.last().copied().or(main).or(started.last().copied());
            for window in remembered.chain(main).chain(started).chain(dialogs) {
                // SAFETY: plain calls; a window that is gone or belongs to another process now is skipped.
                if unsafe { IsWindow(Some(window)) }.as_bool() && owner(window) == member {
                    let _ = unsafe { ShowWindow(window, SW_SHOW) };
                }
            }
        }
        if let Some(front) = front {
            // SAFETY: a plain call; Windows may refuse, which only leaves the window behind others.
            let _ = unsafe { SetForegroundWindow(front) };
        }
    }

    /// Whether the user is in one of this process's windows. A hidden window can stay the
    /// foreground one, such as a dialog of a Studio opened hidden, and nobody is in that.
    pub fn foreground(pid: u32) -> bool {
        // SAFETY: a plain query.
        let window = unsafe { GetForegroundWindow() };
        !window.is_invalid() && visible(window) && owner(window) == pid
    }

    /// Hide the windows a Studio opened hidden shows while it starts, the moment they show: until
    /// `until`, or until it is shown. One that exits just expires. A call while the process is being
    /// hidden does nothing.
    pub fn hide_while_starting(pid: u32, until: Instant) {
        let mut starting = starting();
        if starting.processes.iter().any(|(other, _)| *other == pid) {
            return; // already being hidden
        }
        starting.processes.push((pid, until));
        if !std::mem::replace(&mut starting.hooked, true) {
            std::thread::spawn(hide_as_shown);
        }
        // The windows it already shows. Not remembered: Studio hides most of these itself, and a
        // later show would bring those back as stray windows.
        hide(pid, false);
    }

    /// Runs while any process is starting, so it costs nothing at rest: hooks the showing of every
    /// window on the desktop, and unhooks once the last starting process expires or is shown.
    fn hide_as_shown() {
        // SAFETY: an out-of-context hook; its callback runs on this thread while it pumps messages below.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_SHOW,
                None,
                Some(on_show),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        // Windows shown after `hide_while_starting` looked but before the hook was in place.
        let starting_now = starting();
        for (pid, _) in &starting_now.processes {
            hide(*pid, false);
        }
        drop(starting_now);
        loop {
            let wait = {
                let mut starting = starting();
                let now = Instant::now();
                starting.processes.retain(|(_, until)| *until > now);
                let Some(wait) = starting.processes.iter().map(|(_, until)| *until - now).min() else {
                    starting.hooked = false;
                    break;
                };
                wait
            };
            let mut message = MSG::default();
            // SAFETY: waits on no handles, only for this thread's messages, which deliver the hook's
            // events; `message` is a valid out pointer.
            unsafe {
                MsgWaitForMultipleObjects(None, false, wait.as_millis() as u32 + 1, QS_ALLINPUT);
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
            }
        }
        // SAFETY: the hook made above, removed once.
        let _ = unsafe { UnhookWinEvent(hook) };
    }

    /// The hook's callback. It runs for every window shown on the desktop while hooked, so it is cheap
    /// for windows not ours: a top-level window of a starting process is hidden at once.
    unsafe extern "system" fn on_show(_: HWINEVENTHOOK, _: u32, window: HWND, object: i32, child: i32, _: u32, _: u32) {
        if object != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 {
            return;
        }
        // SAFETY: a plain query; a closed window reads as having no style.
        if unsafe { GetWindowLongW(window, GWL_STYLE) } as u32 & WS_CHILD.0 != 0 {
            return;
        }
        let pid = owner(window);
        let starting = starting();
        if starting.processes.iter().any(|(starting, until)| *starting == pid && *until > Instant::now()) {
            // SAFETY: a plain call; a window closed meanwhile is ignored.
            let _ = unsafe { ShowWindowAsync(window, SW_HIDE) };
        }
    }
}

/// Open `target`, a place file or a roblox-studio: link, in Studio. With `hidden`, Studio shows no
/// window (and is muted, on Windows), and its splash and startup dialogs are hidden too. The answer
/// is the process it started, when it is known.
pub fn open(target: &str, hidden: bool) -> io::Result<Option<u32>> {
    let pid = platform::launch(target, hidden)?;
    #[cfg(windows)]
    if let Some(pid) = pid.filter(|_| hidden) {
        platform::hide_while_starting(pid, std::time::Instant::now() + STARTUP);
        platform::watch(pid);
    }
    Ok(pid)
}

#[cfg(windows)]
pub(crate) use platform::muted;

/// Whether a hidden Studio can be muted here.
pub const CAN_MUTE: bool = cfg!(windows);

/// Whether `pid` is a running Roblox Studio.
pub fn is_studio(pid: u32) -> bool {
    crate::localnet::process_name(pid).is_some_and(|name| name.to_lowercase().starts_with("robloxstudio"))
}

/// Whether this Studio is hidden; None while it has no window to tell by yet.
pub fn hidden(pid: u32) -> Option<bool> {
    platform::hidden(pid)
}

/// Keep the playtest Studios a hidden Studio starts hidden too, such as after Rojo Manager restarts.
/// Repeat calls do nothing.
pub fn watch(pid: u32) {
    platform::watch(pid)
}

/// The Studio whose settings apply to this process: for a multiplayer playtest's server or client,
/// the hidden Studio that started it; otherwise the process itself.
pub fn root(pid: u32) -> u32 {
    platform::root(pid)
}

/// Hide or show this Studio's windows, with the playtest Studios it started, and mute or unmute
/// them where that is supported.
pub fn set_hidden(pid: u32, hide: bool) {
    if hide { platform::hide_family(pid) } else { platform::show(pid) }
}

/// Whether the user is working in this Studio right now.
pub fn foreground(pid: u32) -> bool {
    platform::foreground(pid)
}

/// End this Studio. It is not asked first: a place Rojo synced always has changes, so Studio would
/// only stop to ask about saving. Unsaved changes are lost; Studio's auto-recovery files stay.
pub fn close(pid: u32) -> io::Result<()> {
    crate::localnet::kill_process(pid)
}

/// The folders Studio writes auto-recovery files to.
fn recovery_folders() -> Vec<std::path::PathBuf> {
    let home = std::env::home_dir().unwrap_or_default();
    if cfg!(target_os = "macos") {
        let support = home.join("Library").join("Application Support").join("Roblox");
        return vec![
            support.join("RobloxStudio").join("AutoSaves"),
            home.join("Documents").join("ROBLOX").join("AutoSaves"),
        ];
    }
    let local = std::env::var_os("LOCALAPPDATA").map_or_else(|| home.join("AppData").join("Local"), Into::into);
    vec![
        local.join("Roblox").join("RobloxStudio").join("AutoSaves"),
        home.join("Documents").join("ROBLOX").join("AutoSaves"),
    ]
}

/// Whether `file` is one of Studio's auto-recovery copies of the place named `stem`:
/// "<stem>_AutoRecovery_<n>.rbxl", in any case.
fn is_recovery_of(file: &str, stem: &str) -> bool {
    let (file, stem) = (file.to_lowercase(), stem.to_lowercase());
    let number = file.strip_prefix(&stem).and_then(|rest| rest.strip_prefix("_autorecovery_")?.strip_suffix(".rbxl"));
    number.is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

/// Delete Studio's auto-recovery copies of a place file that is being deleted, which a Studio closed
/// by force leaves behind. A local place's name is unique, so only its own copies match.
pub fn remove_recovery(place: &Path) {
    let Some(stem) = place.file_stem().map(|stem| stem.to_string_lossy().into_owned()) else { return };
    for folder in recovery_folders() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if is_recovery_of(&entry.file_name().to_string_lossy(), &stem) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_places_own_recovery_files_match() {
        assert!(is_recovery_of("MyGame-1a2b3c4d_AutoRecovery_0.rbxl", "MyGame-1a2b3c4d"));
        assert!(is_recovery_of("mygame-1a2b3c4d_autorecovery_12.RBXL", "MyGame-1a2b3c4d"));
        assert!(!is_recovery_of("MyGame-1a2b3c4d_AutoRecovery_.rbxl", "MyGame-1a2b3c4d"));
        assert!(!is_recovery_of("MyGame-1a2b3c4d-2_AutoRecovery_0.rbxl", "MyGame-1a2b3c4d"));
        assert!(!is_recovery_of("MyGame-1a2b3c4d.rbxl", "MyGame-1a2b3c4d"));
    }
}
