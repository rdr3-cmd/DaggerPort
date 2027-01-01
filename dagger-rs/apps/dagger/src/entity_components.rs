//! Null-dereference guards for two entity/ped component queries that omit null checks:
//! - `title+0x69AF23`: component inactive check (`test byte ptr [rax+20h], 1; sete al`)
//! - `title+0x44F41A4`: ped writhing check (`mov al, [rax+0E5Dh]; and al, 40h; shr al, 6`)
//!
//! When the looked-up component is null, returns inactive (`1`) and not-writhing (`0`)
//! cleanly instead of crashing near address 0. `DAGGER_ENTITY_PART_GUARD=0` disables.

use crate::title_code::{self, Site};

const INACTIVE: Site = Site { at: 0x69_AF23, bytes: &[0xF6, 0x40, 0x20, 0x01, 0x0F, 0x94, 0xC0] };
const WRITHING: Site =
    Site { at: 0x44F_41A4, bytes: &[0x8A, 0x80, 0x5D, 0x0E, 0x00, 0x00, 0x24, 0x40, 0xC0, 0xE8, 0x06] };
const SITES: [(&Site, u8); 2] = [(&INACTIVE, 4), (&WRITHING, 6)];

fn stub(site: &Site, read: u8) -> Vec<u8> {
    let mut code = vec![0x48, 0x85, 0xC0, 0x74, read]; // test rax, rax; jz +read
    code.extend(site.bytes);
    code.push(0xC3); // ret
    code
}

/// # Safety
/// `base` is a mapped retail 1.0.2.1 image, called once before title execution starts.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: caller contract.
    unsafe { title_code::compare(base, &SITES.map(|(site, _)| site)) }?;
    for (site, read) in SITES {
        // SAFETY: exact instruction spans verified above; stub preserves all registers except rax/flags.
        unsafe { dagger_loader::call_stub(base + site.at, site.bytes, &stub(site, read)) }
            .map_err(|e| format!("title+{:#x}: {e}", site.at))?;
    }
    Ok(())
}

pub fn install(blake3_hex: &str, base: usize) {
    title_code::guard(
        blake3_hex,
        "DAGGER_ENTITY_PART_GUARD",
        "entity parts",
        "missing entity component queries can crash near null",
        // SAFETY: mapped image before title threads start.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_skip_only_the_memory_load_on_null() {
        for (site, read) in SITES {
            let code = stub(site, read);
            assert!(code.len() <= 48);
            assert_eq!(&code[5..5 + site.bytes.len()], site.bytes);
            assert_eq!(code.last(), Some(&0xC3));
        }
        assert_eq!(INACTIVE.bytes[4..], [0x0F, 0x94, 0xC0]);
        assert_eq!(WRITHING.bytes[6..], [0x24, 0x40, 0xC0, 0xE8, 0x06]);
    }
}
