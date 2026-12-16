use super::icon::Apartment;
use crate::Result;
use windows::{
    Win32::{
        Media::Audio::*,
        System::Com::{CLSCTX_ALL, CoCreateInstance},
    },
    core::Interface,
};

pub(super) fn active(pids: &[usize]) -> Result<bool> {
    let _apartment = Apartment::enter()?;
    // SAFETY: this thread is initialized for COM. Interfaces stay in this apartment,
    // and all indices are bounded by the corresponding enumerator's GetCount.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let outputs = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for index in 0..outputs.GetCount()? {
            let manager: IAudioSessionManager2 = outputs.Item(index)?.Activate(CLSCTX_ALL, None)?;
            let sessions = manager.GetSessionEnumerator()?;
            for i in 0..sessions.GetCount()? {
                let session = sessions.GetSession(i)?;
                if session.GetState()? != AudioSessionStateActive {
                    continue;
                }
                let control: IAudioSessionControl2 = session.cast()?;
                let mut pid = 0;
                // Preserve AUDCLNT_S_NO_SINGLE_PROCESS, which the generated Result erases.
                let status = (control.vtable().GetProcessId)(control.as_raw(), &mut pid);
                status.ok()?;
                if status.0 != 0 || pids.contains(&(pid as usize)) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
