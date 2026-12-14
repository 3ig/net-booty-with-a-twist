//! Keeping the boot app first in the firmware's BootOrder.
//!
//! OS updates (Windows Update, a bootloader reinstall) like to put their own
//! entry first, after which the boot app no longer runs. The agent undoes
//! that at start and before a restart or power off. It moves one entry to
//! the front and touches nothing else.

use anyhow::{Context, Result, bail};
use netbooty_cfg::loadopt::LoadOption;

pub const ENTRY_LABEL: &str = "NetBooty";
const ENTRY_DIR: &str = "\\efi\\netbooty\\";

/// The firmware's global variables (`BootOrder`, `Boot####`), as raw data
/// without the attribute word.
pub trait Vars {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>>;
    fn set(&self, name: &str, data: &[u8]) -> Result<()>;
}

fn order(v: &dyn Vars) -> Result<Vec<u16>> {
    let raw = v.get("BootOrder")?.unwrap_or_default();
    Ok(raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect())
}

fn is_boot_app(v: &dyn Vars, n: u16) -> bool {
    let Ok(Some(raw)) = v.get(&format!("Boot{n:04X}")) else { return false };
    LoadOption::parse(&raw).is_some_and(|o| {
        o.description == ENTRY_LABEL
            || o.loader_path.to_ascii_lowercase().replace('/', "\\").starts_with(ENTRY_DIR)
    })
}

/// Move the boot app's entry to the front of BootOrder. Returns its number
/// if the order had to be changed, `None` if it was first already.
pub fn keep_first(v: &dyn Vars) -> Result<Option<u16>> {
    let order = order(v)?;
    if order.is_empty() {
        bail!("the firmware has no BootOrder");
    }
    // Entries outside BootOrder too: firmware sometimes drops one from it.
    let n = order
        .iter()
        .copied()
        .chain(0..=0xFF)
        .find(|&n| is_boot_app(v, n))
        .context("no NetBooty boot entry found (is the boot app installed?)")?;
    if order[0] == n {
        return Ok(None);
    }
    let new: Vec<u8> =
        std::iter::once(n).chain(order.into_iter().filter(|&x| x != n)).flat_map(u16::to_le_bytes).collect();
    v.set("BootOrder", &new)?;
    Ok(Some(n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use netbooty_cfg::loadopt::build::{end_node, file_node, load_option};
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Mem(RefCell<HashMap<String, Vec<u8>>>);
    impl Vars for Mem {
        fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
            Ok(self.0.borrow().get(name).cloned())
        }
        fn set(&self, name: &str, data: &[u8]) -> Result<()> {
            self.0.borrow_mut().insert(name.into(), data.to_vec());
            Ok(())
        }
    }

    fn entry(v: &Mem, n: u16, desc: &str, path: &str) {
        let mut dp = file_node(path);
        dp.extend_from_slice(&end_node());
        v.set(&format!("Boot{n:04X}"), &load_option(1, desc, &dp, &[])).unwrap();
    }

    fn set_order(v: &Mem, o: &[u16]) {
        v.set("BootOrder", &o.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).unwrap();
    }

    #[test]
    fn moves_the_boot_app_first_and_keeps_the_rest() {
        let v = Mem::default();
        entry(&v, 0, "Windows Boot Manager", "\\EFI\\Microsoft\\Boot\\bootmgfw.efi");
        entry(&v, 1, "Limine", "\\EFI\\LIMINE\\LIMINE_X64.EFI");
        entry(&v, 7, "NetBooty", "\\EFI\\netbooty\\netbooty.efi");
        set_order(&v, &[0, 1, 2, 7]);
        assert_eq!(keep_first(&v).unwrap(), Some(7));
        assert_eq!(order(&v).unwrap(), [7, 0, 1, 2]);
        // Already first: nothing is written.
        assert_eq!(keep_first(&v).unwrap(), None);
        // Dropped from the order altogether, and found by its path.
        entry(&v, 7, "Something", "\\EFI\\NETBOOTY\\shimx64.efi");
        set_order(&v, &[0, 1]);
        assert_eq!(keep_first(&v).unwrap(), Some(7));
        assert_eq!(order(&v).unwrap(), [7, 0, 1]);
    }

    #[test]
    fn refuses_without_a_boot_app_entry() {
        let v = Mem::default();
        entry(&v, 0, "Windows Boot Manager", "\\EFI\\Microsoft\\Boot\\bootmgfw.efi");
        set_order(&v, &[0]);
        assert!(keep_first(&v).is_err());
        assert_eq!(order(&v).unwrap(), [0]);
        assert!(keep_first(&Mem::default()).is_err());
    }
}
