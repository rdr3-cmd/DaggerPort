//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

pub mod firstperson;
mod host;
pub mod modules;
pub mod mouselook;
pub mod native_actions;
pub mod population;
mod registry;
pub mod rainrange;
pub mod runtime;
pub mod settings;
pub mod vehicle;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use dagger_gpu::bvh;
pub use dagger_gpu::cardmem;
pub use dagger_gpu::cardzones;
pub use dagger_gpu::dlss;
pub use dagger_gpu::dlssfg;
pub use dagger_gpu::rr;
pub use dagger_gpu::ffx;
pub use dagger_gpu::fsr;
pub use dagger_gpu::xess;
pub use dagger_gpu::xefg;
pub use dagger_gpu::sharpen;
pub use dagger_gpu::console;
pub use dagger_gpu::copyback;
pub use dagger_gpu::descriptor::translate_as_host;
pub use dagger_gpu::reflex;
pub use dagger_gpu::nvprofile;
pub use modules::xmem::alias_pool_pages;
pub use dagger_gpu::title_wc_heap;
pub use dagger_gpu::wcdemand;
pub use dagger_gpu::descriptor::view_slot_freed;
pub use dagger_gpu::descriptor::view_slot_freeing;
pub use dagger_gpu::heapfeed;
pub use dagger_gpu::mips;
pub use dagger_gpu::slotfree;
#[cfg(feature = "diagnostics")]
pub use dagger_gpu::tableslots;
pub use dagger_gpu::rootsize;
pub use dagger_gpu::pager;
pub use dagger_gpu::pieces;
pub use dagger_gpu::streamed;
pub use dagger_gpu::tablefill;
pub use dagger_gpu::texevents;
pub use dagger_gpu::fence::wait_on_address;
pub use dagger_gpu::list::thin_drain;
pub use dagger_gpu::wcheap;

use dagger_loader::{ImportResolver, Provenance, Resolution};
use dagger_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}
