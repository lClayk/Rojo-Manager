//! The sound of hidden Studios: their audio sessions, on every speaker, are muted while
//! `studio_process::muted` says so and the mute_hidden setting is on, and unmuted after. Only sessions muted here are unmuted, so a
//! running Studio the user muted in Windows' volume mixer stays muted.
//!
//! Windows saves each mute as it is set and starts every new Studio session with the last one set
//! on any Studio. So while that was a hidden Studio's mute, a marker file says so, and a new Studio
//! that should be heard is unmuted as it starts, even after Rojo Manager restarts.
//!
//! One thread holds the audio objects and waits for work: a `sync` call, or Windows reporting a new
//! audio session, such as a playtest client's. It starts when a Studio is first hidden.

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
        let created: IAudioSessionNotification = Created.into();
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

/// Mute or unmute every session to match its process.
fn apply(managers: &[IAudioSessionManager2]) {
    let mut muted = MUTED.lock().unwrap_or_else(|p| p.into_inner());
    let (mut still, mut last) = (Vec::new(), None);
    for session in managers.iter().flat_map(sessions) {
        let Ok(pid) = process(&session) else { continue };
        let mute = quiet(pid);
        if (mute || muted.contains(&pid)) && set_mute(&session, mute) {
            last = Some(mute);
        }
        if mute && !still.contains(&pid) {
            still.push(pid);
        }
    }
    // Processes that exited took their sessions with them.
    *muted = still;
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
struct Created;

impl IAudioSessionNotification_Impl for Created_Impl {
    fn OnSessionCreated(&self, session: Ref<IAudioSessionControl>) -> Result<()> {
        // A Studio that should be heard, started with a hidden Studio's mute.
        if let Some(session) = session.as_ref()
            && let Ok(pid) = process(session)
            && marker().exists()
            && crate::studio_process::is_studio(pid)
            && !quiet(pid)
            && set_mute(session, false)
        {
            set_last(false);
        }
        // A hidden Studio's new session is muted on the audio thread.
        sync();
        Ok(())
    }
}
