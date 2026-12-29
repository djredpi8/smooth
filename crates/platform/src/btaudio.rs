//! Connecting headphones and speakers that are paired already.
//!
//! Windows has no call for "connect this Bluetooth device". For sound there is a request the audio driver answers, the
//! same one the Windows settings send: each output or microphone of the device leads to its driver, which is told to
//! connect or to let go.
use crate::util::take;
use windows::core::*;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_ContainerId;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantToGUID;
use windows::Win32::System::Com::*;

/// An output or a microphone that reaches the computer over Bluetooth.
#[derive(Clone, Debug, PartialEq)]
pub struct End {
    /// The same for everything that is one device.
    container: Option<GUID>,
    /// Its driver.
    filter: String,
    active: bool,
}
impl End {
    /// Whether it belongs to the device with this container and address.
    fn of(&self, container: Option<GUID>, address: &str) -> bool {
        let digits: String = address.chars().filter(char::is_ascii_hexdigit).collect::<String>().to_lowercase();
        container.is_some() && self.container == container || digits.len() == 12 && self.filter.to_lowercase().contains(&digits)
    }
}

/// Whether sound goes through a device; `None` when it is not one for sound, or not one that can be asked.
pub fn active(ends: &[End], container: Option<GUID>, address: &str) -> Option<bool> {
    ends.iter().filter(|e| e.of(container, address)).map(|e| e.active).reduce(|a, b| a || b)
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

pub fn ends() -> Vec<End> {
    let all = || -> Result<Vec<End>> {
        unsafe {
            // Those that were switched off in Windows are left out: connecting would not bring them back.
            let c = enumerator()?.EnumAudioEndpoints(eAll, DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0))?;
            Ok((0..c.GetCount()?).filter_map(|i| end(&c.Item(i).ok()?).ok().flatten()).collect())
        }
    };
    all().unwrap_or_default()
}
fn end(d: &IMMDevice) -> Result<Option<End>> {
    unsafe {
        let topology: IDeviceTopology = d.Activate(CLSCTX_ALL, None)?;
        let filter = take(topology.GetConnector(0)?.GetDeviceIdConnectedTo()?);
        if !bluetooth(&filter) {
            return Ok(None);
        }
        let container = d.OpenPropertyStore(STGM_READ).and_then(|p| p.GetValue(&PKEY_Device_ContainerId)).and_then(|v| PropVariantToGUID(&v)).ok();
        Ok(Some(End { container, filter, active: d.GetState()? == DEVICE_STATE_ACTIVE }))
    }
}
/// Only the drivers of Windows for Bluetooth sound know the request.
fn bluetooth(filter: &str) -> bool {
    let f = filter.to_lowercase();
    f.contains(r"\\?\bthenum#") || f.contains(r"\\?\bthhfenum#")
}

/// Connect a device or let it go. Can take several seconds. `false`: nobody took the request.
pub fn set(container: Option<GUID>, address: &str, on: bool) -> bool {
    let mut filters: Vec<String> = ends().into_iter().filter(|e| e.of(container, address)).map(|e| e.filter).collect();
    filters.sort();
    filters.dedup();
    // Every one of them has to hear it: music and calls have a driver each.
    filters.iter().filter(|f| ask(f, on).is_ok()).count() > 0
}
fn ask(filter: &str, on: bool) -> Result<()> {
    unsafe {
        let control: IKsControl = enumerator()?.GetDevice(&HSTRING::from(filter))?.Activate(CLSCTX_ALL, None)?;
        let what = if on { KSPROPERTY_ONESHOT_RECONNECT } else { KSPROPERTY_ONESHOT_DISCONNECT };
        let request = KSIDENTIFIER { Anonymous: KSIDENTIFIER_0 { Anonymous: KSIDENTIFIER_0_0 { Set: KSPROPSETID_BtAudio, Id: what.0 as u32, Flags: KSPROPERTY_TYPE_GET } } };
        let mut n = 0;
        control.KsProperty(&request, size_of::<KSIDENTIFIER>() as u32, std::ptr::null_mut(), 0, &mut n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_finds_its_own_sound() {
        let (a, b) = (GUID::from_u128(1), GUID::from_u128(2));
        let music = r"{2}.\\?\bthenum#{0000110b-0000-1000-8000-00805f9b34fb}_vid&1#7&1&0&A1B2C3D4E5F6_c00000000#{x}\sink";
        let ends = [
            End { container: Some(a), filter: "calls".into(), active: false },
            End { container: Some(a), filter: "music".into(), active: true },
            End { container: None, filter: music.into(), active: false },
        ];
        assert_eq!(active(&ends, Some(a), ""), Some(true));
        assert_eq!(active(&ends, Some(b), "a1:b2:c3:d4:e5:f6"), Some(false));
        assert_eq!(active(&ends, Some(b), "00:b2:c3:d4:e5:f6"), None);
        // Not knowing the device must not mean all of them.
        assert_eq!(active(&ends, None, ""), None);
        assert!(bluetooth(music) && !bluetooth(r"{2}.\\?\hdaudio#func_01#{x}\espeakertopo"));
    }
}
