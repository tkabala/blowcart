//! Library sync (spec §5.1): a pure `plan` from RomM + state + filesystem to a
//! list of actions, and `apply` to carry them out.

pub(crate) mod apply;
mod plan;

pub use apply::{RealFs, Summary, apply, skip_warning};
pub use plan::{
    Action, FileKind, Fs, RemoteGame, SkipReason, plan, removal_guard, resolve, safe_name,
};
