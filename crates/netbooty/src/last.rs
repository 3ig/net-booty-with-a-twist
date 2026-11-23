//! The target NetBooty last started (`NetBootyLast`), for the boot server's
//! "last booted" choice.

use alloc::string::String;

use netbooty_cfg::VAR_LAST;
use netbooty_cfg::config::{NAME_LEN, name_bytes, name_from_bytes};
use uefi::CString16;
use uefi::runtime;

use crate::bootvars::{netbooty_vendor, nv_bs_rt};

pub fn get() -> Option<String> {
    let name = CString16::try_from(VAR_LAST).unwrap();
    let mut buf = [0u8; NAME_LEN];
    let (data, _) = runtime::get_variable(&name, &netbooty_vendor(), &mut buf).ok()?;
    name_from_bytes(data).filter(|n| !n.is_empty()).map(String::from)
}

/// Remember `target`; written only when it changes, to spare NVRAM.
pub fn set(target: &str) {
    let Some(bytes) = name_bytes(target) else { return };
    let name = CString16::try_from(VAR_LAST).unwrap();
    let mut buf = [0u8; NAME_LEN];
    if runtime::get_variable(&name, &netbooty_vendor(), &mut buf).is_ok_and(|(d, _)| d[..] == bytes[..]) {
        return;
    }
    if let Err(e) = runtime::set_variable(&name, &netbooty_vendor(), nv_bs_rt(), &bytes) {
        log::warn!("could not record the last booted target: {:?}", e.status());
    }
}
