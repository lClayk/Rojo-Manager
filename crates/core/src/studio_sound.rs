//! The sound of hidden Studios: their audio sessions, on every speaker, are muted while
//! `studio_process::muted` says so and the mute_hidden setting is on, and unmuted after. Only sessions muted here are unmuted, so a
//! running Studio the user muted in Windows' volume mixer stays muted.
//!
//! Windows saves each mute as it is set and starts every new Studio session with the last one set
//! on any Studio. So while that was a hidden Studio's mute, a marker file says so, and a new Studio
//! that should be heard is unmuted as it starts, even after Rojo Manager restarts.
//!
//! One thread holds the audio objects and waits for `sync` calls; Windows reports new audio
//! sessions, such as a playtest client's, to the callback below. It starts when a Studio is first
//! hidden.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IAudioSessionControl, IAudioSessionControl2, IAudioSessionManager2, IAudioSessionNotification,
    IAudioSessionNotification_Impl, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{Interface, Ref, Result, implement};

/// The processes whose sessions are muted here.
static MUTED: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// Studio sessions Windows reported as new. Its list of sessions may never include them, so they
/// are kept here until their process exits.
static CREATED: Mutex<Vec<Created>> = Mutex::new(Vec::new());

struct Created(IAudioSessionControl);
// SAFETY: audio objects are free-threaded among multithreaded-apartment threads, which are the only
// ones that use them: the audio thread and Windows' callback threads.
unsafe impl Send for Created {}
/// The mute_hidden setting.
static ENABLED: AtomicBool = AtomicBool::new(true);

/// Mute the sessions of hidden Studios and unmute those shown since. Returns at once.
pub fn sync() {
    static WORK: OnceLock<Sender<()>> = OnceLock::new();
    let work = WORK.get_or_init(|| {
        let (send, receive) = channel();
        std::thread::spawn(move || {
            // SAFETY: COM is set up once for this thread, which keeps every audio object it makes.
            let Ok(managers) = (unsafe { start() }) else { return };
            for () in receive {
                apply(&managers);
            }
        });
        send
    });
    let _ = work.send(());
}

/// Apply the mute_hidden setting, as Rojo Manager starts and when it changes. At the start, while
/// a hidden Studio's mute would carry over to new Studios, they are watched for.
pub fn set_enabled(on: bool) {
    if ENABLED.swap(on, Ordering::Relaxed) != on || marker().exists() {
        sync();
    }
}

/// Whether this process should make no sound.
fn quiet(pid: u32) -> bool {
    ENABLED.load(Ordering::Relaxed) && crate::studio_process::muted(pid)
}

/// The marker file that is there while the last Studio mute set was a hidden Studio's.
fn marker() -> PathBuf {
    crate::config::data_dir().join("studio-muted")
}

/// Record the last mute set on a Studio session.
fn set_last(mute: bool) {
    let _ = match mute {
        true => std::fs::write(marker(), ""),
        false => std::fs::remove_file(marker()),
    };
}

/// The session managers of the speakers active now, each reporting new sessions.
unsafe fn start() -> Result<Vec<IAudioSessionManager2>> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let devices = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)?
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let created: IAudioSessionNotification = Creations.into();
        let mut managers = Vec::new();
        for index in 0..devices.GetCount()? {
            let Ok(manager) = devices.Item(index)?.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                continue;
            };
            // Windows reports new sessions only to a manager whose sessions were listed once.
            let _ = manager.GetSessionEnumerator();
            let _ = manager.RegisterSessionNotification(&created);
            managers.push(manager);
        }
        Ok(managers)
    }
}

/// A session's process; Err for one shared by several processes, which is left alone.
fn process(session: &IAudioSessionControl) -> Result<u32> {
    // SAFETY: plain COM calls on a live session.
    unsafe { session.cast::<IAudioSessionControl2>()?.GetProcessId() }
}

/// Mute or unmute a session, unless it already is; answers whether it changed.
fn set_mute(session: &IAudioSessionControl, mute: bool) -> bool {
    // SAFETY: plain COM calls on a live session.
    unsafe {
        let Ok(volume) = session.cast::<ISimpleAudioVolume>() else { return false };
        volume.GetMute().is_ok_and(|now| now.as_bool() != mute) && volume.SetMute(mute, std::ptr::null()).is_ok()
    }
}

/// Mute or unmute one session to match its process, with MUTED held; answers the mute it set, if
/// it changed one. A `new` session starts with the last mute set on any Studio.
fn settle(session: &IAudioSessionControl, pid: u32, quiet: bool, muted: &mut Vec<u32>, new: bool) -> Option<bool> {
    if quiet {
        let changed = set_mute(session, true);
        // One muted already is ours only when that came from a hidden Studio's mute.
        if (changed || marker().exists()) && !muted.contains(&pid) {
            muted.push(pid);
        }
        return changed.then_some(true);
    }
    let inherited = new && marker().exists() && crate::studio_process::is_studio(pid);
    ((muted.contains(&pid) || inherited) && set_mute(session, false)).then_some(false)
}

/// Mute or unmute every session to match its process.
fn apply(managers: &[IAudioSessionManager2]) {
    let mut muted = MUTED.lock().unwrap_or_else(|p| p.into_inner());
    let mut created = CREATED.lock().unwrap_or_else(|p| p.into_inner());
    created.retain(|session| process(&session.0).is_ok_and(crate::studio_process::is_studio));
    let created = created.iter().map(|session| session.0.clone());
    let (mut kept, mut last) = (Vec::new(), None);
    for session in managers.iter().flat_map(sessions).chain(created) {
        let Ok(pid) = process(&session) else { continue };
        // Judged once, so a Studio shown meanwhile stays ours for the sync that show queues.
        let quiet = quiet(pid);
        if quiet {
            kept.push(pid);
        }
        last = settle(&session, pid, quiet, &mut muted, false).or(last);
    }
    // Unmuted now, or exited with their sessions.
    muted.retain(|pid| kept.contains(pid));
    if let Some(mute) = last {
        set_last(mute);
    }
}

/// A manager's sessions, live or not yet playing.
fn sessions(manager: &IAudioSessionManager2) -> Vec<IAudioSessionControl> {
    // SAFETY: plain COM calls on a live manager.
    unsafe {
        let Ok(sessions) = manager.GetSessionEnumerator() else { return Vec::new() };
        let count = sessions.GetCount().unwrap_or(0);
        (0..count).filter_map(|index| sessions.GetSession(index).ok()).collect()
    }
}

/// Told by Windows of each new audio session, on a thread of its own.
#[implement(IAudioSessionNotification)]
struct Creations;

impl IAudioSessionNotification_Impl for Creations_Impl {
    fn OnSessionCreated(&self, session: Ref<IAudioSessionControl>) -> Result<()> {
        // Settled here, as Windows' list of sessions may not have this one yet. MUTED is held
        // across the marker update, so a mute and its marker are never seen apart.
        let mut muted = MUTED.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = session.as_ref() else { return Ok(()) };
        let Ok(pid) = process(session) else { return Ok(()) };
        if crate::studio_process::is_studio(pid) {
            let mut created = CREATED.lock().unwrap_or_else(|p| p.into_inner());
            created.retain(|session| process(&session.0).is_ok_and(crate::studio_process::is_studio));
            created.push(Created(session.clone()));
        }
        if let Some(mute) = settle(session, pid, quiet(pid), &mut muted, true) {
            set_last(mute);
        }
        Ok(())
    }
}
